//! Tracked folders.
//!
//! Point a tracker at a site folder and it keeps *checkpoints*: the exact
//! content of every tracked text/config file at a moment, with a
//! description. Between checkpoints it reports what was added, modified or
//! deleted (by the editor or anything else), can restore single files or a
//! whole checkpoint, and can tell which checkpoint introduced each line.
//!
//! Only an allowlist of text extensions is tracked, and build/log/upload
//! folders are skipped, so a deployed IIS site with thousands of DLLs stays
//! cheap to scan. Everything is stored offline, deduplicated by SHA-256:
//!
//! `<store>/<sha256(root)[..16]>/manifest.json` and `…/blobs/<sha256>`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum TrackError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("tracking data is corrupt: {0}")]
    Corrupt(#[from] serde_json::Error),
    #[error("{0} is not a folder")]
    NotAFolder(PathBuf),
    #[error("checkpoint {0} not found")]
    NoCheckpoint(u64),
    #[error("{0} is not tracked")]
    NotTracked(String),
    #[error("{0}")]
    Save(#[from] np_core::FileError),
    #[error("{0}")]
    Stored(#[from] np_core::vault::StoredError),
}

/// How long a change waits for another window's change to the same folder.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

pub type Result<T> = std::result::Result<T, TrackError>;

/// What to track. Extensions are an allowlist; folders are skipped by name
/// at any depth.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub extensions: Vec<String>,
    pub exclude_dirs: Vec<String>,
    pub max_bytes: u64,
}

impl Default for Rules {
    fn default() -> Self {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect();
        Self {
            extensions: s(&[
                "json",
                "xml",
                "config",
                "yaml",
                "yml",
                "txt",
                "ini",
                "conf",
                "cfg",
                "env",
                "toml",
                "properties",
                "md",
                "csv",
                "ps1",
                "psm1",
                "bat",
                "cmd",
                "sh",
                "sql",
                "pubxml",
            ]),
            exclude_dirs: s(&[
                "bin",
                "obj",
                "logs",
                "log",
                "temp",
                "tmp",
                "uploads",
                "upload",
                "node_modules",
                "packages",
                "App_Data",
                ".git",
                ".vs",
                ".idea",
            ]),
            max_bytes: 2 * 1024 * 1024,
        }
    }
}

impl Rules {
    fn tracks_file(&self, name: &str) -> bool {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return false;
        };
        self.extensions
            .iter()
            .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(ext))
    }

    fn skips_dir(&self, name: &str) -> bool {
        self.exclude_dirs
            .iter()
            .any(|d| d.trim_matches('/').eq_ignore_ascii_case(name))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: u64,
    /// Milliseconds since the Unix epoch.
    pub time_ms: i64,
    pub description: String,
    /// Taken by the app (e.g. before a restore) rather than by the user.
    #[serde(default)]
    pub automatic: bool,
    /// Relative path (forward slashes) → content SHA-256.
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    root: String,
    rules: Rules,
    next_id: u64,
    checkpoints: Vec<Checkpoint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

impl ChangeKind {
    pub fn letter(self) -> &'static str {
        match self {
            ChangeKind::Added => "A",
            ChangeKind::Modified => "M",
            ChangeKind::Deleted => "D",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreAction {
    /// The file exists and differs: it will be overwritten.
    Overwrite,
    /// The file was deleted since: it will be recreated.
    Recreate,
    /// Already identical.
    Unchanged,
    /// Added after the checkpoint: left alone (restores never delete).
    KeepAdded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreItem {
    pub path: String,
    pub action: RestoreAction,
}

/// Cached stat + hash per file, so rescans only read files that changed.
pub type ScanCache = HashMap<String, (Option<SystemTime>, u64, String)>;

/// Current tracked files under `root`: relative path → SHA-256. Reads only
/// files whose size or modification time changed since `cache`.
pub fn scan(
    root: &Path,
    rules: &Rules,
    cache: &ScanCache,
) -> (BTreeMap<String, String>, ScanCache) {
    let mut out = BTreeMap::new();
    let mut new_cache = ScanCache::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if ft.is_dir() {
                if !rules.skips_dir(&name) {
                    stack.push(path);
                }
                continue;
            }
            if !ft.is_file() || !rules.tracks_file(&name) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() > rules.max_bytes {
                continue;
            }
            let rel = rel_path(root, &path);
            let mtime = meta.modified().ok();
            let sha = match cache.get(&rel) {
                Some((m, len, sha)) if *m == mtime && *len == meta.len() => sha.clone(),
                _ => {
                    let Ok(bytes) = fs::read(&path) else { continue };
                    if looks_binary(&bytes) {
                        continue;
                    }
                    sha256(&bytes)
                }
            };
            new_cache.insert(rel.clone(), (mtime, meta.len(), sha.clone()));
            out.insert(rel, sha);
        }
    }
    (out, new_cache)
}

/// Tracked-looking files under `root` (relative paths, sorted), without
/// reading them. For listing a folder in the sidebar.
pub fn list_files(root: &Path, rules: &Rules, limit: usize) -> Vec<String> {
    // Also cap directory entries visited, so a huge tree (a drive root, a
    // network share, a big wwwroot) can't take long.
    const MAX_VISITS: usize = 50_000;
    let mut visits = 0usize;
    let mut out = Vec::new();
    // Breadth first, in name order: a list cut at `limit` keeps the top
    // levels and the first folders by name (not whichever came up first).
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        for entry in entries {
            visits += 1;
            if visits > MAX_VISITS {
                queue.clear();
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_dir() && !ft.is_symlink() {
                if !rules.skips_dir(&name) {
                    queue.push_back(entry.path());
                }
            } else if ft.is_file() && rules.tracks_file(&name) {
                out.push(rel_path(root, &entry.path()));
                if out.len() >= limit {
                    queue.clear();
                    break;
                }
            }
        }
    }
    out.sort_by(|a, b| {
        // Top-level files first, then by folder.
        let da = a.matches('/').count();
        let db = b.matches('/').count();
        da.cmp(&db).then(a.to_lowercase().cmp(&b.to_lowercase()))
    });
    out
}

/// Differences going from `old` to `new` (path → sha maps), sorted by path.
pub fn diff_maps(
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) -> Vec<FileChange> {
    let mut out = Vec::new();
    for (path, sha) in new {
        match old.get(path) {
            None => out.push(FileChange {
                path: path.clone(),
                kind: ChangeKind::Added,
            }),
            Some(o) if o != sha => out.push(FileChange {
                path: path.clone(),
                kind: ChangeKind::Modified,
            }),
            _ => {}
        }
    }
    for path in old.keys() {
        if !new.contains_key(path) {
            out.push(FileChange {
                path: path.clone(),
                kind: ChangeKind::Deleted,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

pub struct Tracker {
    dir: PathBuf,
    root: PathBuf,
    manifest: Manifest,
    cache: ScanCache,
    /// Files the last checkpoint could not read (locked mid-deployment);
    /// their previous version was carried forward.
    skipped: Vec<String>,
    /// Seals stored versions (see `np_core::vault`).
    vault: std::sync::Arc<np_core::vault::Vault>,
}

/// Count trackable files under `root`, stopping at `limit`. Cheap: no
/// reading or hashing. Used to confirm before tracking a huge folder.
pub fn count(root: &Path, rules: &Rules, limit: usize) -> usize {
    let mut n = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_dir() && !ft.is_symlink() {
                if !rules.skips_dir(&name) {
                    stack.push(entry.path());
                }
            } else if ft.is_file() && rules.tracks_file(&name) {
                n += 1;
                if n >= limit {
                    return n;
                }
            }
        }
    }
    n
}

impl Tracker {
    /// The per-user store, e.g. `~/Library/Application Support/NotePadPro/workspaces`.
    pub fn default_store() -> Option<PathBuf> {
        Some(np_core::app_dir(np_core::AppDir::Data)?.join("workspaces"))
    }

    fn dir_for(store: &Path, root: &Path) -> PathBuf {
        let key = root.display().to_string();
        let key = if cfg!(windows) {
            key.to_lowercase()
        } else {
            key
        };
        store.join(&sha256(key.as_bytes())[..16])
    }

    /// Open the tracker for `root` if the folder is tracked, keeping
    /// versions as they are (tests).
    pub fn open(store: &Path, root: &Path) -> Result<Option<Self>> {
        Self::open_with(store, root, std::sync::Arc::new(np_core::vault::Vault::plain()))
    }

    /// Open the tracker for `root`, sealing new versions with `vault`.
    pub fn open_with(store: &Path, root: &Path, vault: std::sync::Arc<np_core::vault::Vault>) -> Result<Option<Self>> {
        let dir = Self::dir_for(store, root);
        match fs::read(dir.join("manifest.json")) {
            Ok(bytes) => Ok(Some(Self {
                dir,
                root: root.to_path_buf(),
                manifest: serde_json::from_slice(&bytes)?,
                cache: ScanCache::new(),
                skipped: Vec::new(),
                vault,
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Start tracking `root` with an initial checkpoint of its files,
    /// keeping versions as they are (tests).
    pub fn init(store: &Path, root: &Path, rules: Rules, description: &str) -> Result<Self> {
        Self::init_with(store, root, rules, description, std::sync::Arc::new(np_core::vault::Vault::plain()))
    }

    /// Start tracking `root`, sealing versions with `vault`.
    pub fn init_with(
        store: &Path,
        root: &Path,
        rules: Rules,
        description: &str,
        vault: std::sync::Arc<np_core::vault::Vault>,
    ) -> Result<Self> {
        if !root.is_dir() {
            return Err(TrackError::NotAFolder(root.to_path_buf()));
        }
        if let Some(existing) = Self::open_with(store, root, vault.clone())? {
            return Ok(existing);
        }
        let dir = Self::dir_for(store, root);
        fs::create_dir_all(dir.join("blobs"))?;
        let mut t = Self {
            dir,
            root: root.to_path_buf(),
            manifest: Manifest {
                root: root.display().to_string(),
                rules,
                next_id: 1,
                checkpoints: Vec::new(),
            },
            cache: ScanCache::new(),
            skipped: Vec::new(),
            vault,
        };
        t.checkpoint(description, false)?;
        Ok(t)
    }

    /// Every tracked folder in the store.
    pub fn tracked_roots(store: &Path) -> Vec<PathBuf> {
        let Ok(rd) = fs::read_dir(store) else {
            return Vec::new();
        };
        rd.flatten()
            .filter_map(|e| fs::read(e.path().join("manifest.json")).ok())
            .filter_map(|b| serde_json::from_slice::<Manifest>(&b).ok())
            .map(|m| PathBuf::from(m.root))
            .collect()
    }

    /// Stop tracking: removes the stored checkpoints (the folder itself is
    /// untouched).
    pub fn forget(self) -> Result<()> {
        fs::remove_dir_all(&self.dir)?;
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn rules(&self) -> &Rules {
        &self.manifest.rules
    }

    pub fn set_rules(&mut self, rules: Rules) -> Result<()> {
        self.with_lock(|t| {
            t.manifest.rules = rules;
            t.cache.clear();
            t.save()
        })
    }

    /// Whether `path` (absolute) is inside this folder and matches the rules.
    pub fn tracks(&self, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return false;
        };
        let rules = &self.manifest.rules;
        let mut parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let Some(name) = parts.pop() else {
            return false;
        };
        rules.tracks_file(&name) && !parts.iter().any(|p| rules.skips_dir(p))
    }

    pub fn rel(&self, path: &Path) -> Option<String> {
        path.strip_prefix(&self.root)
            .ok()
            .map(|_| rel_path(&self.root, path))
    }

    /// Checkpoints, newest first.
    pub fn checkpoints(&self) -> Vec<&Checkpoint> {
        self.manifest.checkpoints.iter().rev().collect()
    }

    pub fn latest(&self) -> Option<&Checkpoint> {
        self.manifest.checkpoints.last()
    }

    /// What "changes" are measured against: the last checkpoint the user
    /// made. Automatic safety checkpoints (before a restore) never become
    /// the baseline, so reverting one file doesn't hide other changes.
    pub fn baseline(&self) -> Option<&Checkpoint> {
        self.manifest
            .checkpoints
            .iter()
            .rev()
            .find(|c| !c.automatic)
            .or(self.latest())
    }

    /// Files the last checkpoint could not read (carried forward instead).
    pub fn last_skipped(&self) -> &[String] {
        &self.skipped
    }

    /// SHA-256 of a file as it is on disk right now, ignoring the rules.
    fn disk_sha(&self, rel: &str) -> Option<String> {
        fs::read(self.root.join(rel)).ok().map(|b| sha256(&b))
    }

    pub fn checkpoint_by_id(&self, id: u64) -> Option<&Checkpoint> {
        self.manifest.checkpoints.iter().find(|c| c.id == id)
    }

    /// The scan cache, for running [`scan`] off the UI thread.
    pub fn cache(&self) -> &ScanCache {
        &self.cache
    }

    pub fn set_cache(&mut self, cache: ScanCache) {
        self.cache = cache;
    }

    /// Changes since the baseline checkpoint, given a fresh scan. A file
    /// that is missing from the scan but still exists on disk (the rules
    /// changed, it grew past the size limit, it was unreadable) is not
    /// reported as deleted.
    pub fn status_of(&self, current: &BTreeMap<String, String>) -> Vec<FileChange> {
        let empty = BTreeMap::new();
        let base = self.baseline().map(|c| &c.files).unwrap_or(&empty);
        diff_maps(base, current)
            .into_iter()
            .filter(|c| c.kind != ChangeKind::Deleted || !self.root.join(&c.path).exists())
            .collect()
    }

    /// Scan and report changes since the baseline checkpoint.
    pub fn status(&mut self) -> Vec<FileChange> {
        let (current, cache) = scan(&self.root, &self.manifest.rules, &self.cache);
        self.cache = cache;
        self.status_of(&current)
    }

    /// What checkpoint `id` changed compared with the one before it.
    pub fn changes_in(&self, id: u64) -> Vec<FileChange> {
        let cps = &self.manifest.checkpoints;
        let Some(ix) = cps.iter().position(|c| c.id == id) else {
            return Vec::new();
        };
        let empty = BTreeMap::new();
        let before = if ix == 0 { &empty } else { &cps[ix - 1].files };
        diff_maps(before, &cps[ix].files)
    }

    /// Record the current content of every tracked file.
    pub fn checkpoint(&mut self, description: &str, automatic: bool) -> Result<Checkpoint> {
        self.with_lock(|t| t.checkpoint_locked(description, automatic))
    }

    fn checkpoint_locked(&mut self, description: &str, automatic: bool) -> Result<Checkpoint> {
        let (current, cache) = scan(&self.root, &self.manifest.rules, &self.cache);
        self.cache = cache;
        let mut files = BTreeMap::new();
        self.skipped.clear();
        let previous = self.latest().map(|c| c.files.clone()).unwrap_or_default();
        let blob_dir = self.dir.join("blobs");
        for (rel, sha) in current {
            if (np_core::vault::Blobs { dir: &blob_dir, vault: &self.vault }).exists(&sha) {
                files.insert(rel, sha);
                continue;
            }
            // Re-read so the stored bytes and the recorded hash match even if
            // the file changed since the scan.
            let Ok(bytes) = fs::read(self.root.join(&rel)) else {
                // Locked or vanished mid-checkpoint: keep the last known
                // version rather than silently dropping the file.
                if let Some(old) = previous.get(&rel) {
                    files.insert(rel.clone(), old.clone());
                }
                self.skipped.push(rel);
                continue;
            };
            let sha = sha256(&bytes);
            self.blobs_write(&sha, &bytes)?;
            files.insert(rel, sha);
        }
        let cp = Checkpoint {
            id: self.manifest.next_id,
            time_ms: now_ms(),
            description: description.trim().to_string(),
            automatic,
            files,
        };
        self.manifest.next_id += 1;
        self.manifest.checkpoints.push(cp.clone());
        self.save()?;
        Ok(cp)
    }

    /// Stored bytes of a file version.
    pub fn read_blob(&self, sha: &str) -> Result<Vec<u8>> {
        let dir = self.dir.join("blobs");
        Ok(np_core::vault::Blobs { dir: &dir, vault: &self.vault }.read(sha)?)
    }

    fn blobs_write(&self, sha: &str, bytes: &[u8]) -> Result<()> {
        let dir = self.dir.join("blobs");
        Ok(np_core::vault::Blobs { dir: &dir, vault: &self.vault }.write(sha, bytes)?)
    }

    /// Seal versions stored before sealing, each checked against its name
    /// (the hash of its content) before and after. Returns how many.
    pub fn seal_existing(&mut self) -> Result<usize> {
        // No lock: each version is written whole under its own name.
        let dir = self.dir.join("blobs");
        Ok(np_core::vault::Blobs { dir: &dir, vault: &self.vault }.seal_plain(|name, bytes| sha256(bytes) == name)?)
    }

    /// The bytes of `rel` as of checkpoint `id`, if it existed then.
    pub fn read_at(&self, id: u64, rel: &str) -> Result<Option<Vec<u8>>> {
        let cp = self
            .checkpoint_by_id(id)
            .ok_or(TrackError::NoCheckpoint(id))?;
        match cp.files.get(rel) {
            Some(sha) => Ok(Some(self.read_blob(sha)?)),
            None => Ok(None),
        }
    }

    /// Checkpoints in which `rel` changed (oldest first): `(checkpoint, sha)`,
    /// with `None` when the file was deleted in that checkpoint.
    pub fn file_history(&self, rel: &str) -> Vec<(&Checkpoint, Option<&String>)> {
        let mut out = Vec::new();
        let mut prev: Option<&String> = None;
        for cp in &self.manifest.checkpoints {
            let now = cp.files.get(rel);
            if now != prev {
                out.push((cp, now));
            }
            prev = now;
        }
        out
    }

    /// What restoring checkpoint `id` (optionally only `paths`) would do.
    pub fn restore_plan(&mut self, id: u64, paths: Option<&[String]>) -> Result<Vec<RestoreItem>> {
        let cp = self
            .checkpoint_by_id(id)
            .ok_or(TrackError::NoCheckpoint(id))?
            .files
            .clone();
        let (current, cache) = scan(&self.root, &self.manifest.rules, &self.cache);
        self.cache = cache;
        let wanted = |p: &String| paths.is_none_or(|ps| ps.contains(p));
        let mut out = Vec::new();
        for (path, sha) in &cp {
            if !wanted(path) {
                continue;
            }
            // Files outside the current scan (rules changed, too big,
            // unreadable) are checked on disk, never assumed deleted.
            let now = current.get(path).cloned().or_else(|| self.disk_sha(path));
            let action = match now {
                None => RestoreAction::Recreate,
                Some(s) if &s == sha => RestoreAction::Unchanged,
                Some(_) => RestoreAction::Overwrite,
            };
            out.push(RestoreItem {
                path: path.clone(),
                action,
            });
        }
        for path in current.keys() {
            if !cp.contains_key(path) && wanted(path) {
                out.push(RestoreItem {
                    path: path.clone(),
                    action: RestoreAction::KeepAdded,
                });
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Restore files from checkpoint `id` (all, or only `paths`). Takes an
    /// automatic checkpoint first, so the restore itself can be undone.
    /// Files added after the checkpoint are never deleted. Returns how many
    /// files were written.
    pub fn restore(&mut self, id: u64, paths: Option<&[String]>) -> Result<usize> {
        self.with_lock(|t| t.restore_locked(id, paths))
    }

    fn restore_locked(&mut self, id: u64, paths: Option<&[String]>) -> Result<usize> {
        let plan = self.restore_plan(id, paths)?;
        let to_write: Vec<String> = plan
            .iter()
            .filter(|i| matches!(i.action, RestoreAction::Overwrite | RestoreAction::Recreate))
            .map(|i| i.path.clone())
            .collect();
        if to_write.is_empty() {
            return Ok(0);
        }
        let desc = self
            .checkpoint_by_id(id)
            .map(|c| c.description.clone())
            .unwrap_or_default();
        self.checkpoint_locked(&format!("Before restoring “{desc}”"), true)?;
        // The safety checkpoint follows the rules; make sure it also holds
        // every file about to be overwritten, tracked by the rules or not.
        for rel in &to_write {
            if let Ok(bytes) = fs::read(self.root.join(rel)) {
                let sha = sha256(&bytes);
                self.blobs_write(&sha, &bytes)?;
                if let Some(safety) = self.manifest.checkpoints.last_mut() {
                    safety.files.insert(rel.clone(), sha);
                }
            }
        }
        self.save()?;
        let files = self.checkpoint_by_id(id).unwrap().files.clone();
        for rel in &to_write {
            let bytes = self.read_blob(&files[rel])?;
            let target = self.root.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            // As a save: the file keeps its permissions (ACL) and dates.
            np_core::save_bytes(&target, &bytes)?;
        }
        self.cache.clear();
        Ok(to_write.len())
    }

    /// For each line of `current` (the file as it is now), the checkpoint
    /// that introduced it, or `None` when the line is newer than the latest
    /// checkpoint. Stored versions are read as UTF-8 with any BOM and CR
    /// removed; use [`Tracker::blame_with`] to decode other encodings.
    pub fn blame(&self, rel: &str, current: &str) -> Vec<Option<u64>> {
        self.blame_with(rel, current, |b| {
            let s = String::from_utf8_lossy(b);
            s.trim_start_matches('\u{feff}').replace("\r\n", "\n")
        })
    }

    /// [`Tracker::blame`] with a caller-supplied decoder for stored bytes, so
    /// they compare like the editor's text (encoding, BOM, line endings).
    pub fn blame_with(
        &self,
        rel: &str,
        current: &str,
        decode: impl Fn(&[u8]) -> String,
    ) -> Vec<Option<u64>> {
        let mut text = String::new();
        let mut owners: Vec<Option<u64>> = Vec::new();
        for (cp, sha) in self.file_history(rel) {
            let next = match sha {
                Some(sha) => self.read_blob(sha).map(|b| decode(&b)).unwrap_or_default(),
                None => String::new(),
            };
            owners = carry_owners(&text, &owners, &next, Some(cp.id));
            text = next;
        }
        let current = current.trim_start_matches('\u{feff}').replace("\r\n", "\n");
        carry_owners(&text, &owners, &current, None)
    }

    fn save(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        np_core::write_private(&self.dir.join("manifest.json"), &serde_json::to_vec_pretty(&self.manifest)?)?;
        Ok(())
    }

    /// Run `change` holding this folder's lock, on the checkpoints as they
    /// are on disk now (another window may have added some since this one
    /// read them), so no window's checkpoint is lost.
    fn with_lock<T>(&mut self, change: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let _lock = np_core::FolderLock::acquire(&self.dir, LOCK_WAIT)?;
        if let Ok(bytes) = fs::read(self.dir.join("manifest.json"))
            && let Ok(m) = serde_json::from_slice::<Manifest>(&bytes)
        {
            self.manifest = m;
        }
        change(self)
    }
}

/// Line owners for `new`, keeping owners of lines unchanged from `old` and
/// giving inserted or changed lines to `introduced_by`.
fn carry_owners(
    old: &str,
    old_owners: &[Option<u64>],
    new: &str,
    introduced_by: Option<u64>,
) -> Vec<Option<u64>> {
    let new_lines = new.lines().count().max(if new.is_empty() { 0 } else { 1 });
    let mut out = vec![introduced_by; new_lines];
    let diff = similar::TextDiff::from_lines(old, new);
    for op in diff.ops() {
        if let similar::DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = *op
        {
            for k in 0..len {
                if let (Some(slot), Some(owner)) =
                    (out.get_mut(new_index + k), old_owners.get(old_index + k))
                {
                    *slot = *owner;
                }
            }
        }
    }
    out
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false; // UTF-16 text
    }
    bytes.iter().take(8000).any(|b| *b == 0)
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _tmp: tempfile::TempDir,
        store: PathBuf,
        site: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let site = tmp.path().join("site");
        let w = |rel: &str, data: &[u8]| {
            let p = site.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        };
        w("appsettings.json", b"{\n  \"A\": 1\n}\n");
        w("web.config", b"<configuration />\n");
        w("config/serilog.yaml", b"level: info\n");
        w("notes.txt", b"hello\n");
        // Not tracked:
        w("Api.dll", b"MZ\0\0binary");
        w("bin/extra.json", b"{}");
        w("logs/stdout.log", b"boom");
        w("wwwroot/uploads/a.json", b"{}");
        w("App_Data/db.json", b"{}");
        w("fake.json", b"{\0binary in disguise}");
        Fixture {
            _tmp: tmp,
            store,
            site,
        }
    }

    fn write(site: &Path, rel: &str, data: &str) {
        // Different length guarantees the size check sees the change even on
        // file systems with coarse modification times.
        fs::write(site.join(rel), data).unwrap();
    }

    #[test]
    fn init_tracks_only_text_config() {
        let f = fixture();
        let t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let files: Vec<&String> = t.latest().unwrap().files.keys().collect();
        assert_eq!(
            files,
            [
                "appsettings.json",
                "config/serilog.yaml",
                "notes.txt",
                "web.config"
            ]
        );
        assert_eq!(Tracker::tracked_roots(&f.store), vec![f.site.clone()]);
        assert!(t.tracks(&f.site.join("x/settings.yml")));
        assert!(!t.tracks(&f.site.join("bin/settings.json")));
        assert!(!t.tracks(&f.site.join("Api.dll")));
        // Reopening finds it.
        assert!(Tracker::open(&f.store, &f.site).unwrap().is_some());
    }

    #[test]
    fn status_sees_added_modified_deleted() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        assert!(t.status().is_empty());
        write(&f.site, "appsettings.json", "{\n  \"A\": 22\n}\n");
        fs::remove_file(f.site.join("notes.txt")).unwrap();
        fs::write(f.site.join("auth.json"), "{}").unwrap();
        fs::write(f.site.join("logs/new.log"), "ignored").unwrap();
        let s = t.status();
        let got: Vec<(&str, ChangeKind)> = s.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            got,
            [
                ("appsettings.json", ChangeKind::Modified),
                ("auth.json", ChangeKind::Added),
                ("notes.txt", ChangeKind::Deleted)
            ]
        );
        let cp = t.checkpoint("v2", false).unwrap();
        assert!(t.status().is_empty());
        assert_eq!(t.changes_in(cp.id).len(), 3);
    }

    #[test]
    fn restore_file_and_checkpoint_never_delete() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let first = t.latest().unwrap().id;
        write(&f.site, "appsettings.json", "{\n  \"A\": 99999\n}\n");
        fs::remove_file(f.site.join("web.config")).unwrap();
        fs::write(f.site.join("added.json"), "{}").unwrap();

        let plan = t.restore_plan(first, None).unwrap();
        let action = |p: &str| plan.iter().find(|i| i.path == p).unwrap().action;
        assert_eq!(action("appsettings.json"), RestoreAction::Overwrite);
        assert_eq!(action("web.config"), RestoreAction::Recreate);
        assert_eq!(action("notes.txt"), RestoreAction::Unchanged);
        assert_eq!(action("added.json"), RestoreAction::KeepAdded);

        // Restore just one file.
        let n = t.restore(first, Some(&["web.config".to_string()])).unwrap();
        assert_eq!(n, 1);
        assert!(f.site.join("web.config").exists());
        assert!(
            fs::read_to_string(f.site.join("appsettings.json"))
                .unwrap()
                .contains("99999")
        );

        // Restore everything: an automatic checkpoint is taken first.
        let before = t.checkpoints().len();
        t.restore(first, None).unwrap();
        assert_eq!(
            fs::read_to_string(f.site.join("appsettings.json")).unwrap(),
            "{\n  \"A\": 1\n}\n"
        );
        assert!(f.site.join("added.json").exists(), "restores never delete");
        assert_eq!(t.checkpoints().len(), before + 1);
        assert!(t.checkpoints()[0].automatic);
        // The pre-restore state is recoverable.
        let auto = t.checkpoints()[0].id;
        let saved = t.read_at(auto, "appsettings.json").unwrap().unwrap();
        assert!(String::from_utf8(saved).unwrap().contains("99999"));
    }

    #[test]
    fn blame_attributes_lines_to_checkpoints() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let c1 = t.latest().unwrap().id;
        write(&f.site, "notes.txt", "hello\nworld\n");
        let c2 = t.checkpoint("add world", false).unwrap().id;
        write(&f.site, "notes.txt", "HELLO\nworld\n");
        let c3 = t.checkpoint("shout", false).unwrap().id;
        let blame = t.blame("notes.txt", "HELLO\nworld\nnew line\n");
        // A BOM and CRLF in the stored file do not count as changes.
        write(&f.site, "web.config", "\u{feff}<a>\r\n</a>\r\n");
        let c4 = t.checkpoint("bom", false).unwrap().id;
        assert_eq!(
            t.blame("web.config", "<a>\n</a>\n"),
            vec![Some(c4), Some(c4)]
        );
        assert_eq!(blame, vec![Some(c3), Some(c2), None]);
        assert_ne!(c1, c2);
        let history = t.file_history("notes.txt");
        assert_eq!(history.len(), 3);
    }

    #[test]
    fn reverting_one_file_keeps_other_changes_listed() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let base = t.latest().unwrap().id;
        write(&f.site, "appsettings.json", "{ \"A\": 2 }\n");
        write(&f.site, "notes.txt", "changed text\n");
        t.restore(base, Some(&["appsettings.json".to_string()]))
            .unwrap();
        // The automatic safety checkpoint is not the baseline.
        assert_eq!(t.baseline().unwrap().id, base);
        let s = t.status();
        assert_eq!(
            s,
            vec![FileChange {
                path: "notes.txt".into(),
                kind: ChangeKind::Modified
            }]
        );
    }

    #[test]
    fn restore_never_loses_files_outside_the_rules() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let base = t.latest().unwrap().id;
        // Stop tracking .txt, then edit notes.txt.
        let mut rules = t.rules().clone();
        rules.extensions.retain(|e| e != "txt");
        t.set_rules(rules).unwrap();
        write(&f.site, "notes.txt", "precious edit\n");
        // It is not reported as deleted just because the rules dropped it.
        assert!(t.status().is_empty(), "{:?}", t.status());
        // Restoring Initial overwrites it, but the edit is kept in the
        // automatic checkpoint.
        let plan = t.restore_plan(base, None).unwrap();
        let notes = plan.iter().find(|i| i.path == "notes.txt").unwrap();
        assert_eq!(notes.action, RestoreAction::Overwrite);
        t.restore(base, None).unwrap();
        let safety = t.checkpoints()[0];
        assert!(safety.automatic);
        let kept = t.read_at(safety.id, "notes.txt").unwrap().unwrap();
        assert_eq!(kept, b"precious edit\n");
    }

    #[test]
    fn whole_folder_deleted_can_be_restored() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let base = t.latest().unwrap().id;
        fs::remove_dir_all(&f.site).unwrap();
        let s = t.status();
        assert_eq!(s.len(), 4);
        assert!(s.iter().all(|c| c.kind == ChangeKind::Deleted));
        assert_eq!(t.restore(base, None).unwrap(), 4);
        assert_eq!(
            fs::read_to_string(f.site.join("config/serilog.yaml")).unwrap(),
            "level: info\n"
        );
        assert!(t.status().is_empty());
    }

    #[test]
    fn count_stops_at_limit() {
        let f = fixture();
        assert_eq!(count(&f.site, &Rules::default(), 100), 5); // incl. the disguised binary
        assert_eq!(count(&f.site, &Rules::default(), 2), 2);
    }

    #[test]
    fn rules_can_change() {
        let f = fixture();
        let mut t = Tracker::init(&f.store, &f.site, Rules::default(), "Initial").unwrap();
        let mut rules = t.rules().clone();
        rules.extensions.push("log".into());
        rules.exclude_dirs.retain(|d| d != "logs");
        t.set_rules(rules).unwrap();
        let s = t.status();
        assert_eq!(
            s,
            vec![FileChange {
                path: "logs/stdout.log".into(),
                kind: ChangeKind::Added
            }]
        );
        let reopened = Tracker::open(&f.store, &f.site).unwrap().unwrap();
        assert!(reopened.rules().extensions.contains(&"log".to_string()));
    }

    #[test]
    fn two_windows_never_lose_each_others_checkpoints() {
        let tmp = tempfile::tempdir().unwrap();
        let (store, site) = (tmp.path().join("ws"), tmp.path().join("site"));
        fs::create_dir_all(&site).unwrap();
        fs::write(site.join("appsettings.json"), "{}").unwrap();
        Tracker::init(&store, &site, Rules::default(), "start").unwrap();
        // Two windows, each with the folder open from before the other's checkpoints.
        let mut a = Tracker::open(&store, &site).unwrap().unwrap();
        let mut b = Tracker::open(&store, &site).unwrap().unwrap();
        for i in 0..3 {
            fs::write(site.join("appsettings.json"), format!("{{\"a\":{i}}}")).unwrap();
            a.checkpoint(&format!("a{i}"), false).unwrap();
            fs::write(site.join("appsettings.json"), format!("{{\"b\":{i}}}")).unwrap();
            b.checkpoint(&format!("b{i}"), false).unwrap();
        }
        let t = Tracker::open(&store, &site).unwrap().unwrap();
        let names: Vec<_> = t.checkpoints().iter().map(|c| c.description.clone()).collect();
        assert_eq!(names, ["b2", "a2", "b1", "a1", "b0", "a0", "start"], "newest first, none lost");
        let mut ids: Vec<u64> = t.checkpoints().iter().map(|c| c.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), 7, "ids stay unique");
    }

    #[test]
    fn checkpoints_are_sealed_and_restore_keeps_working() {
        #[cfg(windows)]
        let vault = std::sync::Arc::new(np_core::vault::Vault::Dpapi);
        #[cfg(not(windows))]
        let vault = std::sync::Arc::new(np_core::vault::Vault::Testing(0x3c));
        let tmp = tempfile::tempdir().unwrap();
        let (store, site) = (tmp.path().join("ws"), tmp.path().join("site"));
        fs::create_dir_all(&site).unwrap();
        fs::write(site.join("appsettings.json"), r#"{"Password":"Hunter2"}"#).unwrap();
        // Tracked before sealing: plain versions, sealed in place later.
        Tracker::init(&store, &site, Rules::default(), "start").unwrap();
        let mut t = Tracker::open_with(&store, &site, vault).unwrap().unwrap();
        assert_eq!(t.seal_existing().unwrap(), 1);
        for e in fs::read_dir(t.dir.join("blobs")).unwrap().flatten() {
            assert!(e.file_name().to_string_lossy().ends_with(".sealed"), "only sealed copies");
            let raw = fs::read(e.path()).unwrap();
            assert!(!raw.windows(7).any(|w| w == b"Hunter2"), "no secret on disk");
        }
        let first = t.checkpoints().last().unwrap().id;
        fs::write(site.join("appsettings.json"), r#"{"Password":"Changed"}"#).unwrap();
        t.checkpoint("changed", false).unwrap();
        assert_eq!(t.restore(first, None).unwrap(), 1);
        assert_eq!(fs::read_to_string(site.join("appsettings.json")).unwrap(), r#"{"Password":"Hunter2"}"#);
    }
}
