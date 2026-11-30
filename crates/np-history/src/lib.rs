//! Local, offline history of files across deployments.
//!
//! Every time a file is opened, saved, or replaced on disk by a deployment
//! while open, its exact bytes are stored (deduplicated by SHA-256) under the
//! app's data folder. Nothing leaves the machine.
//!
//! Layout: `<root>/<sha256(path)[..16]>/index.json` plus
//! `<root>/<sha256(path)[..16]>/blobs/<sha256(content)>`.
//!
//! Every change to a file's history holds that folder's lock from reading
//! the index to writing it back, so two Sightframe windows (on Windows each
//! opened file may start one) never lose each other's snapshots. Files are
//! written whole and renamed into place; an index that cannot be read is
//! set aside (kept) and a new one started, so one bad write never stops
//! the history of that file.
//!
//! Stored versions are sealed by the store's vault (see `np_core::vault`):
//! on Windows for the signed-in account, on macOS with a Keychain key.
//! Versions stored before sealing still read, and [`Store::seal_existing`]
//! seals them.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How long a change waits for another window's change to the same history.
const LOCK_WAIT: Duration = Duration::from_secs(2);

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Snapshots kept per file before the oldest unlabelled ones are pruned.
pub const MAX_SNAPSHOTS: usize = 300;

/// Files larger than this are not snapshotted automatically (big logs and
/// data dumps would fill the store); labelled manual snapshots still are.
pub const MAX_AUTO_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    #[error("history: {0}")]
    Io(#[from] std::io::Error),
    #[error("history index is corrupt: {0}")]
    Corrupt(#[from] serde_json::Error),
    #[error("no data folder on this system")]
    NoDataDir,
    #[error("snapshot {0} not found")]
    NotFound(u64),
    #[error("{0}")]
    Stored(#[from] np_core::vault::StoredError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    /// The file as it was when opened.
    Opened,
    /// Written from the editor.
    Saved,
    /// Someone else (a deployment, a script) changed it while it was open.
    ChangedOnDisk,
    /// Taken by hand, usually with a label like "before 2.4 deploy".
    Manual,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::Opened => "Opened",
            Reason::Saved => "Saved",
            Reason::ChangedOnDisk => "Changed on disk",
            Reason::Manual => "Snapshot",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: u64,
    /// Milliseconds since the Unix epoch.
    pub time_ms: i64,
    pub sha256: String,
    pub size: u64,
    pub reason: Reason,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    path: String,
    next_id: u64,
    snapshots: Vec<Snapshot>,
}

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    /// `None`: the user's vault, fetched on first use (not while the window
    /// is being built: the Keychain may ask).
    vault: Option<std::sync::Arc<np_core::vault::Vault>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("root", &self.root).finish()
    }
}

impl Store {
    /// The per-user store, e.g. `~/Library/Application Support/NotePadPro/history`
    /// or `%LOCALAPPDATA%\NotePadPro\history` (local: configs hold secrets, never
    /// roam), or `NotePadPro-data\history` next to the executable in portable mode.
    pub fn open_default() -> Result<Self, HistoryError> {
        let base = np_core::app_dir(np_core::AppDir::Data).ok_or(HistoryError::NoDataDir)?;
        Ok(Self { root: base.join("history"), vault: None })
    }

    /// A store at `root` that keeps versions as they are (tests).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), vault: Some(std::sync::Arc::new(np_core::vault::Vault::plain())) }
    }

    /// The same store, sealing new versions with `vault`.
    pub fn with_vault(mut self, vault: std::sync::Arc<np_core::vault::Vault>) -> Self {
        self.vault = Some(vault);
        self
    }

    pub fn vault(&self) -> std::sync::Arc<np_core::vault::Vault> {
        self.vault.clone().unwrap_or_else(np_core::vault::user)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir_for(&self, path: &Path) -> PathBuf {
        let key = normalize(path);
        let digest = hex(&Sha256::digest(key.as_bytes()));
        self.root.join(&digest[..16])
    }

    fn load_index(&self, dir: &Path) -> Result<Index, HistoryError> {
        match fs::read(dir.join("index.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Index::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save_index(&self, dir: &Path, index: &Index) -> Result<(), HistoryError> {
        np_core::write_private(&dir.join("index.json"), &serde_json::to_vec_pretty(index)?)?;
        Ok(())
    }

    /// The index to change (the lock is held): one that does not read is
    /// moved aside, kept, and history goes on from an empty one.
    fn load_index_for_change(&self, dir: &Path) -> Result<Index, HistoryError> {
        match self.load_index(dir) {
            Err(HistoryError::Corrupt(_)) => {
                let aside = dir.join(format!("index.json.unreadable-{}", now_ms()));
                fs::rename(dir.join("index.json"), aside)?;
                Ok(Index::default())
            }
            other => other,
        }
    }

    fn lock(dir: &Path) -> Result<np_core::FolderLock, HistoryError> {
        Ok(np_core::FolderLock::acquire(dir, LOCK_WAIT)?)
    }

    /// Record `bytes` as a version of `path`. Returns `None` when they equal
    /// the latest snapshot (unless `reason` is `Manual` with a label).
    pub fn snapshot(
        &self,
        path: &Path,
        bytes: &[u8],
        reason: Reason,
        label: Option<String>,
    ) -> Result<Option<Snapshot>, HistoryError> {
        if bytes.len() > MAX_AUTO_BYTES && reason != Reason::Manual {
            return Ok(None);
        }
        let dir = self.dir_for(path);
        fs::create_dir_all(dir.join("blobs"))?;
        let _lock = Self::lock(&dir)?;
        let mut index = self.load_index_for_change(&dir)?;
        index.path = path.display().to_string();

        let sha = hex(&Sha256::digest(bytes));
        let same_as_latest = index.snapshots.last().is_some_and(|s| s.sha256 == sha);
        if same_as_latest && !(reason == Reason::Manual && label.is_some()) {
            return Ok(None);
        }

        let (blobs, vault) = (dir.join("blobs"), self.vault());
        let blobs = np_core::vault::Blobs { dir: &blobs, vault: &vault };
        if !blobs.exists(&sha) {
            blobs.write(&sha, bytes)?;
        }

        index.next_id = index
            .next_id
            .max(index.snapshots.last().map_or(0, |s| s.id + 1));
        let snap = Snapshot {
            id: index.next_id,
            time_ms: now_ms(),
            sha256: sha,
            size: bytes.len() as u64,
            reason,
            label: label.filter(|l| !l.trim().is_empty()),
        };
        index.next_id += 1;
        index.snapshots.push(snap.clone());
        self.prune(&dir, &mut index)?;
        self.save_index(&dir, &index)?;
        Ok(Some(snap))
    }

    fn prune(&self, dir: &Path, index: &mut Index) -> Result<(), HistoryError> {
        while index.snapshots.len() > MAX_SNAPSHOTS {
            // Drop the oldest unlabelled snapshot; labelled ones are kept.
            let Some(pos) = index.snapshots.iter().position(|s| s.label.is_none()) else {
                break;
            };
            let removed = index.snapshots.remove(pos);
            if !index.snapshots.iter().any(|s| s.sha256 == removed.sha256) {
                remove_blob(dir, &removed.sha256);
            }
        }
        Ok(())
    }

    /// Snapshots of `path`, newest first.
    pub fn list(&self, path: &Path) -> Result<Vec<Snapshot>, HistoryError> {
        let mut snaps = self.load_index(&self.dir_for(path))?.snapshots;
        snaps.reverse();
        Ok(snaps)
    }

    pub fn read(&self, path: &Path, snapshot: &Snapshot) -> Result<Vec<u8>, HistoryError> {
        let (blobs, vault) = (self.dir_for(path).join("blobs"), self.vault());
        Ok(np_core::vault::Blobs { dir: &blobs, vault: &vault }.read(&snapshot.sha256)?)
    }

    /// Seal versions stored before sealing (or while it was unavailable).
    /// Each is checked against its name (the hash of its content) before
    /// and after, so a version is never replaced by something else. Returns
    /// how many were sealed.
    pub fn seal_existing(&self) -> Result<usize, HistoryError> {
        let vault = self.vault();
        let mut sealed = 0;
        let Ok(dirs) = fs::read_dir(&self.root) else { return Ok(0) };
        // No lock: each version is written whole under its own name, and a
        // snapshot of the same content finds one copy or the other.
        for dir in dirs.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            let blobs = dir.join("blobs");
            sealed += np_core::vault::Blobs { dir: &blobs, vault: &vault }
                .seal_plain(|name, bytes| hex(&Sha256::digest(bytes)) == name)?;
        }
        Ok(sealed)
    }

    pub fn set_label(
        &self,
        path: &Path,
        id: u64,
        label: Option<String>,
    ) -> Result<(), HistoryError> {
        let dir = self.dir_for(path);
        let _lock = Self::lock(&dir)?;
        let mut index = self.load_index_for_change(&dir)?;
        let snap = index
            .snapshots
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(HistoryError::NotFound(id))?;
        snap.label = label.filter(|l| !l.trim().is_empty());
        self.save_index(&dir, &index)
    }

    pub fn delete(&self, path: &Path, id: u64) -> Result<(), HistoryError> {
        let dir = self.dir_for(path);
        let _lock = Self::lock(&dir)?;
        let mut index = self.load_index_for_change(&dir)?;
        let pos = index
            .snapshots
            .iter()
            .position(|s| s.id == id)
            .ok_or(HistoryError::NotFound(id))?;
        let removed = index.snapshots.remove(pos);
        if !index.snapshots.iter().any(|s| s.sha256 == removed.sha256) {
            remove_blob(&dir, &removed.sha256);
        }
        self.save_index(&dir, &index)
    }
}

fn remove_blob(dir: &Path, sha: &str) {
    np_core::vault::Blobs { dir: &dir.join("blobs"), vault: &np_core::vault::Vault::plain() }.remove(sha);
}

fn normalize(path: &Path) -> String {
    let p = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = p.display().to_string();
    let s = s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s);
    // Windows paths are case-insensitive.
    if cfg!(windows) { s.to_lowercase() } else { s }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_dedupe_and_list_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::at(tmp.path().join("h"));
        let file = tmp.path().join("appsettings.json");
        fs::write(&file, "{}").unwrap();

        let a = store
            .snapshot(&file, b"{}", Reason::Opened, None)
            .unwrap()
            .unwrap();
        assert!(
            store
                .snapshot(&file, b"{}", Reason::Saved, None)
                .unwrap()
                .is_none()
        );
        let b = store
            .snapshot(&file, b"{\"a\":1}", Reason::ChangedOnDisk, None)
            .unwrap()
            .unwrap();
        // A labelled manual snapshot of identical content is still recorded.
        let c = store
            .snapshot(
                &file,
                b"{\"a\":1}",
                Reason::Manual,
                Some("v2.4 deploy".into()),
            )
            .unwrap()
            .unwrap();
        assert!(a.id < b.id && b.id < c.id);

        let list = store.list(&file).unwrap();
        assert_eq!(
            list.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![c.id, b.id, a.id]
        );
        assert_eq!(store.read(&file, &list[2]).unwrap(), b"{}");

        store
            .set_label(&file, a.id, Some("baseline".into()))
            .unwrap();
        assert_eq!(
            store.list(&file).unwrap()[2].label.as_deref(),
            Some("baseline")
        );

        store.delete(&file, b.id).unwrap();
        assert_eq!(store.list(&file).unwrap().len(), 2);
        // Blob still referenced by c, so it must survive.
        assert_eq!(
            store.read(&file, &store.list(&file).unwrap()[0]).unwrap(),
            b"{\"a\":1}"
        );
    }

    #[test]
    fn huge_files_are_not_auto_snapshotted() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::at(tmp.path().join("h"));
        let file = tmp.path().join("big.log");
        let big = vec![b'x'; MAX_AUTO_BYTES + 1];
        assert!(
            store
                .snapshot(&file, &big, Reason::Opened, None)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .snapshot(&file, &big, Reason::Manual, Some("keep".into()))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn different_paths_are_separate() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::at(tmp.path().join("h"));
        let a = tmp.path().join("prod").join("appsettings.json");
        let b = tmp.path().join("staging").join("appsettings.json");
        store.snapshot(&a, b"1", Reason::Opened, None).unwrap();
        store.snapshot(&b, b"2", Reason::Opened, None).unwrap();
        assert_eq!(store.list(&a).unwrap().len(), 1);
        assert_eq!(store.read(&b, &store.list(&b).unwrap()[0]).unwrap(), b"2");
    }

    #[test]
    fn two_windows_never_lose_each_others_snapshots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("h");
        let file = tmp.path().join("web.config");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let (root, file) = (root.clone(), file.clone());
                std::thread::spawn(move || {
                    // A store of its own, as another process would have.
                    let store = Store::at(root);
                    (0..15)
                        .filter_map(|i| store.snapshot(&file, format!("{t}-{i}").as_bytes(), Reason::Saved, None).err())
                        .map(|e| format!("window {t}: {e}"))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        // Every window finishes before anything is checked (and before the
        // folder is removed under the others).
        let failed: Vec<String> = threads.into_iter().flat_map(|t| t.join().unwrap()).collect();
        assert!(failed.is_empty(), "snapshots not stored: {failed:?}");
        let list = Store::at(&root).list(&file).unwrap();
        assert_eq!(list.len(), 60, "every snapshot is kept");
        let mut ids: Vec<u64> = list.iter().map(|s| s.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 60, "ids stay unique");
    }

    #[test]
    fn a_history_held_by_another_window_says_busy() {
        // The app keeps such a version and tries again (it tells this case
        // apart by the error kind), instead of losing it.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("h");
        let store = Store::at(&root);
        let file = tmp.path().join("web.config");
        store.snapshot(&file, b"1", Reason::Opened, None).unwrap();
        let other_window = np_core::FolderLock::acquire(&store.dir_for(&file), LOCK_WAIT).unwrap();
        match store.snapshot(&file, b"2", Reason::Saved, None) {
            Err(HistoryError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock),
            other => panic!("expected busy, got {other:?}"),
        }
        drop(other_window);
        store.snapshot(&file, b"2", Reason::Saved, None).unwrap();
        assert_eq!(store.list(&file).unwrap().len(), 2);
    }

    #[test]
    fn an_unreadable_index_is_set_aside_not_fatal() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::at(tmp.path().join("h"));
        let file = tmp.path().join("a.json");
        store.snapshot(&file, b"1", Reason::Opened, None).unwrap();
        let dir = store.dir_for(&file);
        fs::write(dir.join("index.json"), b"{ half writ").unwrap();
        assert!(store.list(&file).is_err(), "reading says so");
        let snap = store.snapshot(&file, b"2", Reason::Saved, None).unwrap().unwrap();
        assert_eq!(store.read(&file, &snap).unwrap(), b"2");
        let kept = fs::read_dir(&dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("index.json.unreadable-"));
        assert!(kept, "the bad index is kept for inspection");
    }

    fn sealing_vault() -> Option<std::sync::Arc<np_core::vault::Vault>> {
        #[cfg(windows)]
        return Some(std::sync::Arc::new(np_core::vault::Vault::Dpapi));
        #[allow(unreachable_code)]
        Some(std::sync::Arc::new(np_core::vault::Vault::Testing(0x3c)))
    }

    #[test]
    fn stored_versions_are_sealed_and_old_ones_are_sealed_in_place() {
        let Some(vault) = sealing_vault() else { return };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("h");
        let file = tmp.path().join("web.config");
        let secret = b"<add connectionString=\"Server=x;Password=Hunter2\" />";

        // Before sealing existed: a plain version.
        let old = Store::at(&root).snapshot(&file, b"Password=Old1", Reason::Opened, None).unwrap().unwrap();
        let store = Store::at(&root).with_vault(vault);
        assert_eq!(store.read(&file, &old).unwrap(), b"Password=Old1", "old versions still read");

        let new = store.snapshot(&file, secret, Reason::Saved, None).unwrap().unwrap();
        let dir = store.dir_for(&file).join("blobs");
        let raw = fs::read(dir.join(format!("{}.sealed", new.sha256))).unwrap();
        assert!(!dir.join(&new.sha256).exists(), "never under the plain name");
        assert!(!raw.windows(7).any(|w| w == b"Hunter2"), "the secret is not on disk");
        assert_eq!(store.read(&file, &new).unwrap(), secret);

        // A file that does not match its name is never touched.
        let odd = dir.join("0".repeat(64));
        fs::write(&odd, b"not what the name says").unwrap();
        assert_eq!(store.seal_existing().unwrap(), 1, "only the old version");
        assert_eq!(fs::read(&odd).unwrap(), b"not what the name says");
        let raw_old = fs::read(dir.join(format!("{}.sealed", old.sha256))).unwrap();
        assert!(np_core::vault::is_sealed(&raw_old) && !raw_old.windows(4).any(|w| w == b"Old1"));
        // A Sightframe from before sealing reads only the plain name: gone,
        // so it finds nothing rather than handing back sealed bytes.
        assert!(!dir.join(&old.sha256).exists(), "the plain copy is gone");
        assert_eq!(store.read(&file, &old).unwrap(), b"Password=Old1");
        assert_eq!(store.seal_existing().unwrap(), 0, "nothing twice");
    }
}
