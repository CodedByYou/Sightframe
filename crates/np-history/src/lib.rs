//! Local, offline history of files across deployments.
//!
//! Every time a file is opened, saved, or replaced on disk by a deployment
//! while open, its exact bytes are stored (deduplicated by SHA-256) under the
//! app's data folder. Nothing leaves the machine.
//!
//! Layout: `<root>/<sha256(path)[..16]>/index.json` plus
//! `<root>/<sha256(path)[..16]>/blobs/<sha256(content)>`.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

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

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// The per-user store, e.g. `~/Library/Application Support/NotePadPro/history`
    /// or `%LOCALAPPDATA%\NotePadPro\history` (local: configs hold secrets, never
    /// roam), or `NotePadPro-data\history` next to the executable in portable mode.
    pub fn open_default() -> Result<Self, HistoryError> {
        let base = np_core::app_dir(np_core::AppDir::Data).ok_or(HistoryError::NoDataDir)?;
        Ok(Self::at(base.join("history")))
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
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
        let tmp = dir.join("index.json.tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(index)?)?;
        f.sync_all()?;
        drop(f);
        fs::rename(tmp, dir.join("index.json"))?;
        Ok(())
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
        let mut index = self.load_index(&dir)?;
        index.path = path.display().to_string();

        let sha = hex(&Sha256::digest(bytes));
        let same_as_latest = index.snapshots.last().is_some_and(|s| s.sha256 == sha);
        if same_as_latest && !(reason == Reason::Manual && label.is_some()) {
            return Ok(None);
        }

        let blob = dir.join("blobs").join(&sha);
        if !blob.exists() {
            let tmp = dir.join("blobs").join(format!("{sha}.tmp"));
            fs::write(&tmp, bytes)?;
            fs::rename(&tmp, &blob)?;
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
                let _ = fs::remove_file(dir.join("blobs").join(&removed.sha256));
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
        Ok(fs::read(
            self.dir_for(path).join("blobs").join(&snapshot.sha256),
        )?)
    }

    pub fn set_label(
        &self,
        path: &Path,
        id: u64,
        label: Option<String>,
    ) -> Result<(), HistoryError> {
        let dir = self.dir_for(path);
        let mut index = self.load_index(&dir)?;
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
        let mut index = self.load_index(&dir)?;
        let pos = index
            .snapshots
            .iter()
            .position(|s| s.id == id)
            .ok_or(HistoryError::NotFound(id))?;
        let removed = index.snapshots.remove(pos);
        if !index.snapshots.iter().any(|s| s.sha256 == removed.sha256) {
            let _ = fs::remove_file(dir.join("blobs").join(&removed.sha256));
        }
        self.save_index(&dir, &index)
    }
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
}
