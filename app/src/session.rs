//! Hot exit: the open tabs come back after a quit, a crash, a force quit or
//! a restart, with their unsaved changes.
//!
//! The session is a list of pointers, one per tab (a file's path, an IIS
//! site's name, a service's name), plus a draft for each tab with unsaved
//! text: the whole text, never a difference from the file, so a draft stays
//! good whatever happened to the file since. With it is what the file was on
//! disk when the draft was taken (size and time), so a file changed by
//! another program meanwhile is noticed and the tab asks (the same banner as
//! a change while open).
//!
//! Files: `session.json` and `drafts/<key>.txt` in the app's local data
//! folder (`%LOCALAPPDATA%\NotePadPro\session`, `~/Library/Application
//! Support/NotePadPro/session`), private to the user. A draft is written
//! before the session that names it, and a draft no session names is deleted
//! after the session is written. One process owns the session (a lock on
//! `session.lock`, let go by the system when the process ends however it
//! ends); other windows started meanwhile neither restore nor save it.
//! Probe runs leave it alone unless `NOTEPADPRO_SESSION_DIR` gives a folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::input::{Position, Rope};
use gpui_kit::*;
use np_core::{LineEnding, TextEncoding};
use serde::{Deserialize, Serialize};

use crate::document::Document;
use crate::workspace::{TabItem, Workspace};

const VERSION: u32 = 1;
/// A draft is written once typing has paused this long…
const DRAFT_PAUSE: Duration = Duration::from_millis(1200);
/// …or, typing on, this long after the first change not yet written.
const DRAFT_MAX_AGE: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
pub struct Session {
    pub version: u32,
    /// Index into `tabs` of the tab in front.
    pub active: usize,
    pub tabs: Vec<Entry>,
    /// Drafts that could not be read when their tabs came back (sealed for
    /// a key not available then): kept, and opened once they can be.
    #[serde(default)]
    pub kept: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    File {
        path: PathBuf,
        /// Opened with "Edit in editor" (a file big enough for the viewer).
        #[serde(default)]
        in_editor: bool,
        #[serde(default)]
        line: u32,
        #[serde(default)]
        column: u32,
        #[serde(default)]
        draft: Option<Draft>,
    },
    Untitled {
        draft: Draft,
    },
    /// A big file or log in the viewer.
    Log {
        path: PathBuf,
        #[serde(default)]
        follow: bool,
    },
    Iis {
        #[serde(default)]
        pool: Option<String>,
        #[serde(default)]
        site: Option<String>,
    },
    IisSite {
        site: String,
    },
    Services {
        #[serde(default)]
        selected: Option<String>,
    },
    Search {
        #[serde(default)]
        folder: Option<PathBuf>,
        #[serde(default)]
        query: String,
    },
}

/// Unsaved text, kept in `drafts/<key>.txt`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Draft {
    pub key: String,
    pub encoding: String,
    pub line_ending: String,
    /// The file on disk when the draft was taken (size, modified time in
    /// ms since 1970); `None` for a file not on disk.
    #[serde(default)]
    pub base_len: Option<u64>,
    #[serde(default)]
    pub base_modified_ms: Option<u64>,
    /// The file changed on disk while the draft was unsaved and that is not
    /// settled yet: the banner asks again when the tab comes back.
    #[serde(default)]
    pub conflict: bool,
}

fn ms(t: SystemTime) -> Option<u64> {
    t.duration_since(SystemTime::UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

/// Whether the file at `path` is still the one the draft was taken from.
fn unchanged_since(path: &Path, d: &Draft) -> bool {
    let Some(stamp) = np_core::disk_stamp(path) else { return false };
    Some(stamp.len) == d.base_len && stamp.modified.and_then(ms) == d.base_modified_ms
}

fn encoding_named(label: &str) -> Option<TextEncoding> {
    TextEncoding::ALL.into_iter().find(|e| e.label() == label)
}

fn line_ending_named(label: &str) -> Option<LineEnding> {
    LineEnding::ALL.into_iter().find(|e| e.label() == label)
}

/// The session folder this process owns.
pub struct Store {
    dir: PathBuf,
    _lock: std::fs::File,
    /// Seals drafts (see `np_core::vault`).
    vault: std::sync::Arc<np_core::vault::Vault>,
}

impl Store {
    /// The session folder, if this process gets to own it.
    pub fn open() -> Option<Self> {
        let test_dir = std::env::var_os("NOTEPADPRO_SESSION_DIR").filter(|_| crate::workspace::probe_mode());
        let (dir, vault) = match test_dir {
            // A probe run's own session: sealed with a test key when one is given.
            Some(d) => {
                let vault = match std::env::var_os("NOTEPADPRO_VAULT_KEY_FILE") {
                    Some(k) => std::sync::Arc::new(np_core::vault::Vault::from_key_file(Path::new(&k))),
                    None => std::sync::Arc::new(np_core::vault::Vault::plain()),
                };
                (PathBuf::from(d), vault)
            }
            None if crate::workspace::probe_mode() => return None,
            None => (np_core::app_dir(np_core::AppDir::Data)?.join("session"), np_core::vault::user()),
        };
        Self::open_in(dir, vault)
    }

    /// The session in `dir`, if no other process owns it.
    pub fn open_in(dir: PathBuf, vault: std::sync::Arc<np_core::vault::Vault>) -> Option<Self> {
        make_private_dir(&dir.join("drafts")).ok()?;
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("session.lock")).ok()?;
        lock.try_lock().ok()?;
        Some(Self { dir, _lock: lock, vault })
    }

    fn file(&self) -> PathBuf {
        self.dir.join("session.json")
    }

    /// Where draft `key` is written: `<key>.sealed` when sealed, else
    /// `<key>.txt` (a sealed draft is never under the plain name).
    fn draft_file(&self, key: &str) -> PathBuf {
        let ext = if self.vault.seals() { np_core::vault::SEALED_EXT } else { "txt" };
        self.dir.join("drafts").join(format!("{key}.{ext}"))
    }

    fn marker(&self) -> PathBuf {
        self.dir.join("restoring")
    }

    /// The saved session; `Err` with a reason when it cannot be restored
    /// (unreadable, or the last restore never finished), in which case it
    /// and its drafts are moved aside, kept, into the returned folder.
    pub fn load(&self) -> Result<Option<Session>, (String, PathBuf)> {
        if self.marker().exists() {
            return Err(("Sightframe closed while reopening your tabs last time".into(), self.set_aside()));
        }
        let bytes = match std::fs::read(self.file()) {
            Ok(b) => b,
            Err(_) => return Ok(None),
        };
        match serde_json::from_slice::<Session>(&bytes) {
            Ok(s) if s.version <= VERSION => Ok(Some(s)),
            Ok(_) => Err(("the saved tabs are from a newer Sightframe".into(), self.set_aside())),
            Err(_) => Err(("the saved tabs could not be read".into(), self.set_aside())),
        }
    }

    /// Move `session.json` and the drafts into `skipped-<time>`.
    fn set_aside(&self) -> PathBuf {
        let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let to = self.dir.join(format!("skipped-{stamp}"));
        let _ = make_private_dir(&to);
        let _ = std::fs::rename(self.file(), to.join("session.json"));
        let _ = std::fs::rename(self.dir.join("drafts"), to.join("drafts"));
        let _ = make_private_dir(&self.dir.join("drafts"));
        let _ = std::fs::remove_file(self.marker());
        to
    }

    pub fn begin_restore(&self) {
        let _ = std::fs::write(self.marker(), b"");
    }

    pub fn end_restore(&self) {
        let _ = std::fs::remove_file(self.marker());
    }

    /// A draft's text: `Ok(None)` when there is none, `Err` when it is there
    /// but cannot be read here (sealed for another account, or damaged).
    pub fn read_draft(&self, key: &str) -> Result<Option<String>, String> {
        let drafts = self.dir.join("drafts");
        let file = [format!("{key}.{}", np_core::vault::SEALED_EXT), format!("{key}.txt")]
            .into_iter()
            .map(|n| drafts.join(n))
            .find(|f| f.exists());
        let Some(Ok(stored)) = file.map(std::fs::read) else { return Ok(None) };
        let plain = self.vault.open(&stored).map_err(|e| e.to_string())?;
        String::from_utf8(plain).map(Some).map_err(|_| "it is not text".into())
    }

    fn read_draft_at(&self, file: &Path) -> Option<String> {
        let stored = std::fs::read(file).ok()?;
        String::from_utf8(self.vault.open(&stored).ok()?).ok()
    }

    /// The drafts in a set-aside folder (see [`Store::load`]), readable.
    pub fn drafts_in(&self, aside: &Path) -> Vec<String> {
        let Ok(list) = std::fs::read_dir(aside.join("drafts")) else { return Vec::new() };
        let mut files: Vec<PathBuf> = list.flatten().map(|e| e.path()).collect();
        files.sort();
        files.iter().filter_map(|f| self.read_draft_at(f)).filter(|t| !t.is_empty()).collect()
    }

    /// Drafts first, then the session naming them, then the drafts no
    /// longer named. Runs off the main thread (or at quit).
    /// `keep`: drafts no tab names but that must stay (they could not be
    /// read, so they were not brought back).
    pub fn write(&self, drafts: &[(String, Rope)], session_json: &str, keep: &HashSet<String>) -> Result<(), String> {
        // Never a session that does not read back: it would name no draft,
        // and every draft would be deleted below.
        let session: Session = serde_json::from_str(session_json).map_err(|e| format!("the session is not valid: {e}"))?;
        for (key, text) in drafts {
            let sealed = self.vault.seal(text.to_string().as_bytes()).map_err(|e| e.to_string())?;
            np_core::write_private(&self.draft_file(key), &sealed).map_err(|e| e.to_string())?;
            // Sealing switched on or off since: no second copy under the other name.
            for ext in [np_core::vault::SEALED_EXT, "txt"] {
                let other = self.dir.join("drafts").join(format!("{key}.{ext}"));
                if other != self.draft_file(key) {
                    let _ = std::fs::remove_file(other);
                }
            }
        }
        np_core::write_private(&self.file(), session_json.as_bytes()).map_err(|e| e.to_string())?;
        let named: HashSet<String> =
            session.tabs.iter().filter_map(draft_key).map(str::to_owned).chain(session.kept.iter().cloned()).collect();
        if let Ok(list) = std::fs::read_dir(self.dir.join("drafts")) {
            for e in list.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let key = name.strip_suffix(".txt").or_else(|| name.strip_suffix(&format!(".{}", np_core::vault::SEALED_EXT)));
                if key.is_some_and(|k| !named.contains(k) && !keep.contains(k)) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok(())
    }
}

fn draft_key(e: &Entry) -> Option<&str> {
    match e {
        Entry::File { draft: Some(d), .. } | Entry::Untitled { draft: d } => Some(&d.key),
        _ => None,
    }
}

fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // The session folder itself too (created by the recursive build).
        if let Some(parent) = dir.parent() {
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// A new draft name, unique across runs.
fn new_key() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{t:x}-{}-{n}", std::process::id())
}

/// Windows: reopen Sightframe after an update restart or sign-out when
/// "Restart apps" is on (Settings > Accounts > Sign-in options). Not after a
/// crash or a hang: a crash on start would come round again.
pub fn register_restart() {
    #[cfg(windows)]
    // SAFETY: a plain call with no command line (the session holds the tabs).
    unsafe {
        use windows_sys::Win32::System::Recovery::{RESTART_NO_CRASH, RESTART_NO_HANG, RegisterApplicationRestart};
        let _ = RegisterApplicationRestart(std::ptr::null(), RESTART_NO_CRASH | RESTART_NO_HANG);
    }
}

/// Seal the history and tracked-folder versions stored before sealing, in
/// the background (each is checked against its hash before it is replaced).
/// Not in probe runs: they never change the user's data.
pub fn seal_stored_copies() {
    if crate::workspace::probe_mode() {
        return;
    }
    std::thread::spawn(|| {
        let vault = np_core::vault::user();
        if !vault.seals() {
            return;
        }
        if let Ok(h) = np_history::Store::open_default() {
            let _ = h.seal_existing();
        }
        if let Some(store) = np_track::Tracker::default_store() {
            for root in np_track::Tracker::tracked_roots(&store) {
                if let Ok(Some(mut t)) = np_track::Tracker::open_with(&store, &root, vault.clone()) {
                    let _ = t.seal_existing();
                }
            }
        }
    });
}

/// The session's state kept by the workspace.
#[derive(Default)]
pub struct State {
    pub store: Option<std::sync::Arc<Store>>,
    /// Draft name of each tab with unsaved text (by tab id).
    keys: HashMap<u64, String>,
    /// Tabs whose text changed since their draft was written: when it first
    /// and last changed.
    stale: HashMap<u64, (Instant, Instant)>,
    /// The last session written, to skip writing the same again.
    written: String,
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The IIS selection to put back once IIS has been read.
    pub iis_wanted: Option<(Option<String>, Option<String>)>,
    /// The service to select again once the services have been read.
    pub services_wanted: Option<String>,
    /// The restore marker is still on disk (cleared once the app runs).
    restore_pending: bool,
    /// Drafts that could not be read at restore: kept on disk, never swept.
    unreadable: HashSet<String>,
}

impl State {
    pub fn new() -> Self {
        Self { store: Store::open().map(std::sync::Arc::new), ..Default::default() }
    }
}

impl Workspace {
    /// Text of tab `id` changed: its draft is out of date.
    pub(crate) fn session_touch(&mut self, id: u64) {
        if self.session.store.is_some() {
            let now = Instant::now();
            self.session.stale.entry(id).and_modify(|(_, last)| *last = now).or_insert((now, now));
        }
    }

    fn session_entries(&mut self, cx: &App) -> Session {
        let mut tabs = Vec::new();
        let mut active = 0;
        for (ix, t) in self.tabs.iter().enumerate() {
            let entry = match t {
                TabItem::Doc(d) => {
                    let draft = d.dirty.then(|| {
                        let key = self.session.keys.entry(d.id).or_insert_with(new_key).clone();
                        let stamp = d.path.as_deref().and(d.stamp);
                        Draft {
                            key,
                            encoding: d.encoding.label().into(),
                            line_ending: d.line_ending.label().into(),
                            base_len: stamp.map(|s| s.len),
                            base_modified_ms: stamp.and_then(|s| s.modified).and_then(ms),
                            conflict: d.conflict_on_disk,
                        }
                    });
                    // JSON holds only UTF-8 paths: an unsaved tab of another
                    // keeps its text (as untitled), a saved one is not listed.
                    let path = d.path.as_ref().filter(|p| p.to_str().is_some());
                    match (path, draft) {
                        (Some(path), draft) => {
                            let pos = d.editor.read(cx).cursor_position();
                            // The text's size stands for the file's: no disk access every tick.
                            let len = d.editor.read(cx).text().len() as u64;
                            Entry::File {
                                path: path.clone(),
                                in_editor: crate::logview::should_open_as_large(path, len),
                                line: pos.line,
                                column: pos.character,
                                draft,
                            }
                        }
                        (None, Some(draft)) => Entry::Untitled { draft },
                        // A blank Untitled tab: nothing to bring back.
                        (None, None) => continue,
                    }
                }
                TabItem::Log(l) if l.path.to_str().is_some() => Entry::Log { path: l.path.clone(), follow: l.follow },
                TabItem::Log(_) => continue,
                TabItem::Iis(v) => Entry::Iis { pool: v.selected.clone(), site: v.selected_site.clone() },
                TabItem::IisSite { site, .. } => Entry::IisSite { site: site.clone() },
                TabItem::Services(v) => Entry::Services { selected: v.selected.clone() },
                TabItem::Search(v) => {
                    let folder = v.folder.read(cx).value().trim().to_string();
                    Entry::Search {
                        folder: (!folder.is_empty()).then(|| PathBuf::from(folder)).filter(|f| f.to_str().is_some()),
                        query: v.query.read(cx).value().to_string(),
                    }
                }
                // A comparison is a view of other tabs: opened again from them.
                TabItem::Compare(_) => continue,
            };
            if ix == self.active {
                active = tabs.len();
            }
            tabs.push(entry);
        }
        // Tabs closed or saved: their drafts are no longer named.
        let live: HashSet<u64> = self.tabs.iter().filter_map(|t| match t {
            TabItem::Doc(d) if d.dirty => Some(d.id),
            _ => None,
        }).collect();
        self.session.keys.retain(|id, _| live.contains(id));
        self.session.stale.retain(|id, _| live.contains(id));
        let mut kept: Vec<String> = self.session.unreadable.iter().cloned().collect();
        kept.sort();
        Session { version: VERSION, active, tabs, kept }
    }

    /// Drafts to write now: the stale ones, or (`all`) every unsaved tab.
    fn due_drafts(&mut self, all: bool, cx: &App) -> Vec<(String, Rope)> {
        let now = Instant::now();
        let due: Vec<u64> = self
            .session
            .stale
            .iter()
            .filter(|(_, (first, last))| {
                all || now.duration_since(*last) >= DRAFT_PAUSE || now.duration_since(*first) >= DRAFT_MAX_AGE
            })
            .map(|(id, _)| *id)
            .collect();
        let mut out = Vec::new();
        for id in due.iter().copied().chain(if all { self.session.keys.keys().copied().collect() } else { Vec::new() }) {
            let (Some(key), Some(TabItem::Doc(d))) =
                (self.session.keys.get(&id), self.index_of(id).and_then(|ix| self.tabs.get(ix)))
            else {
                continue;
            };
            if d.dirty && !out.iter().any(|(k, _)| k == key) {
                out.push((key.clone(), d.editor.read(cx).text().clone()));
            }
        }
        for id in due {
            self.session.stale.remove(&id);
        }
        out
    }

    /// Every 1.5 s: write what changed, off the main thread.
    pub(crate) fn session_tick(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.session.store.clone() else { return };
        // Running for a tick after restoring: a crash now is not the restore's
        // (also when no frame was drawn, as for a window macOS hides).
        if std::mem::take(&mut self.session.restore_pending) {
            store.end_restore();
        }
        if self.session.busy.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let session = self.session_entries(cx);
        let Ok(json) = serde_json::to_string_pretty(&session) else { return };
        let drafts = self.due_drafts(false, cx);
        if drafts.is_empty() && json == self.session.written {
            return;
        }
        self.session.written = json.clone();
        let busy = self.session.busy.clone();
        busy.store(true, std::sync::atomic::Ordering::Release);
        let keep = self.session.unreadable.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { store.write(&drafts, &json, &keep) }).await;
            busy.store(false, std::sync::atomic::Ordering::Release);
            if let Err(e) = result {
                eprintln!("session not saved: {e}");
                // Try again next tick, drafts included.
                let _ = this.update(cx, |this, _| {
                    this.session.written.clear();
                    let now = Instant::now();
                    for id in this.session.keys.keys().copied().collect::<Vec<_>>() {
                        this.session.stale.entry(id).or_insert((now, now));
                    }
                });
            }
        })
        .detach();
    }

    /// At quit: every unsaved tab and the session, now. `true` when all of
    /// it is on disk (nothing is lost by quitting without asking).
    pub(crate) fn session_flush(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(store) = self.session.store.clone() else { return false };
        // A write already running finishes first (it may delete drafts).
        while self.session.busy.load(std::sync::atomic::Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let session = self.session_entries(cx);
        let Ok(json) = serde_json::to_string_pretty(&session) else { return false };
        let drafts = self.due_drafts(true, cx);
        match store.write(&drafts, &json, &self.session.unreadable) {
            Ok(()) => {
                self.session.written = json;
                true
            }
            Err(e) => {
                eprintln!("session not saved: {e}");
                false
            }
        }
    }

    /// Bring the saved tabs back. Returns how many tabs it opened.
    pub(crate) fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let Some(store) = self.session.store.clone() else { return 0 };
        let session = match store.load() {
            Ok(Some(s)) => s,
            Ok(None) => return 0,
            Err((why, kept)) => {
                // The unsaved text comes back anyway, in tabs of its own
                // (sealed drafts cannot be read from the folder by hand).
                let drafts = store.drafts_in(&kept);
                for text in &drafts {
                    let id = self.alloc_id();
                    let doc = Document::new_untitled(id, window, cx);
                    self.add_doc(doc, window, cx);
                    if let Some(doc) = self.doc_mut(id) {
                        crate::find::replace_whole_text(doc, text.clone(), window, cx);
                        doc.recompute_dirty(cx);
                    }
                }
                let what = match drafts.len() {
                    0 => String::new(),
                    1 => " Its unsaved text is open in a new tab.".into(),
                    n => format!(" Their unsaved text is open in {n} new tabs."),
                };
                self.notify_info(format!("Your tabs were not reopened: {why}.{what}"), window, cx);
                return drafts.len();
            }
        };
        store.begin_restore();
        self.session.restore_pending = true;
        let mut gone: Vec<String> = Vec::new();
        let mut active_id = None;
        // Drafts kept from earlier: back as tabs once they can be read.
        let mut recovered = 0;
        for key in &session.kept {
            match store.read_draft(key) {
                Ok(Some(text)) => {
                    let id = self.alloc_id();
                    let doc = Document::new_untitled(id, window, cx);
                    self.add_doc(doc, window, cx);
                    self.session.keys.insert(id, key.clone());
                    if let Some(doc) = self.doc_mut(id) {
                        crate::find::replace_whole_text(doc, text, window, cx);
                        doc.recompute_dirty(cx);
                    }
                    recovered += 1;
                }
                Ok(None) => {}
                Err(_) => {
                    self.session.unreadable.insert(key.clone());
                }
            }
        }
        if recovered > 0 {
            self.notify_info(format!("Unsaved text kept from an earlier session could be read again: {recovered} new tab(s)."), window, cx);
        }
        let mut opened = recovered;
        for (ix, entry) in session.tabs.into_iter().enumerate() {
            let id = self.restore_entry(entry, &store, &mut gone, window, cx);
            if id.is_some() {
                opened += 1;
            }
            if ix == session.active {
                active_id = id;
            }
        }
        if let Some(ix) = active_id.and_then(|id| self.index_of(id)).or_else(|| self.tabs.len().checked_sub(1)) {
            self.activate(ix, window, cx);
        }
        if !gone.is_empty() {
            self.notify_info(format!("Not reopened: {}.", gone.join("; ")), window, cx);
        }
        if crate::workspace::probe_mode() {
            for t in &self.tabs {
                match t {
                    TabItem::Doc(d) => println!(
                        "restored doc={} dirty={} conflict={} len={}",
                        d.path.as_deref().map_or("untitled".into(), |p| p.display().to_string()),
                        d.dirty,
                        d.conflict_on_disk,
                        d.editor.read(cx).text().len()
                    ),
                    TabItem::Log(l) => println!("restored log={} follow={}", l.path.display(), l.follow),
                    TabItem::Search(v) => println!("restored search query={:?}", v.query.read(cx).value().to_string()),
                    other => println!("restored tab id={}", other.id()),
                }
            }
            println!("restored={opened} gone={gone:?}");
        }
        // Restored: a crash from here on is not the restore's.
        let done = store.clone();
        window.on_next_frame(move |_, _| done.end_restore());
        opened
    }

    fn restore_entry(
        &mut self,
        entry: Entry,
        store: &Store,
        gone: &mut Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let name = |p: &Path| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        match entry {
            Entry::File { path, in_editor, line, column, draft } => {
                let text = match draft.as_ref().map(|d| store.read_draft(&d.key)) {
                    Some(Ok(t)) => t,
                    Some(Err(why)) => {
                        // Kept on disk; the file opens as it is.
                        if let Some(d) = &draft {
                            self.session.unreadable.insert(d.key.clone());
                        }
                        gone.push(format!("the unsaved changes to {}: {why}. They are kept, and open once they can be read", name(&path)));
                        None
                    }
                    None => None,
                };
                let id = match (path.is_file(), text) {
                    // A file changed or deleted since keeps the unsaved text.
                    (true, Some(text)) => {
                        let d = draft.as_ref()?;
                        match self.restore_open(&path, true, window, cx) {
                            Some(id) => {
                                let changed = d.conflict || !unchanged_since(&path, d);
                                self.restore_draft(id, text, d, window, cx);
                                if changed && let Some(doc) = self.doc_mut(id) {
                                    doc.conflict_on_disk = true;
                                }
                                id
                            }
                            // There but unreadable now (no access, in use):
                            // the unsaved text still comes back.
                            None => {
                                let id = self.restore_untitled(text, d, window, cx);
                                if let Some(doc) = self.doc_mut(id) {
                                    doc.path = Some(path.clone());
                                    doc.conflict_on_disk = true;
                                    doc.refresh_kind(cx);
                                }
                                id
                            }
                        }
                    }
                    (false, Some(text)) => {
                        let id = self.restore_untitled(text, draft.as_ref()?, window, cx);
                        if let Some(doc) = self.doc_mut(id) {
                            doc.path = Some(path.clone());
                            doc.refresh_kind(cx);
                        }
                        self.notify_info(
                            format!("{} was deleted or moved since; your unsaved version is back. Save to write it there again.", name(&path)),
                            window,
                            cx,
                        );
                        id
                    }
                    (true, None) => self.restore_open(&path, in_editor, window, cx)?,
                    (false, None) => {
                        gone.push(format!("{} (no longer there)", name(&path)));
                        return None;
                    }
                };
                if let Some(TabItem::Doc(d)) = self.index_of(id).and_then(|ix| self.tabs.get(ix)) {
                    let editor = d.editor.clone();
                    editor.update(cx, |s, cx| s.set_cursor_position(Position::new(line, column), window, cx));
                }
                Some(id)
            }
            Entry::Untitled { draft } => match store.read_draft(&draft.key) {
                Ok(Some(text)) => Some(self.restore_untitled(text, &draft, window, cx)),
                Ok(None) => {
                    gone.push("an untitled tab (its text was not found)".into());
                    None
                }
                Err(why) => {
                    self.session.unreadable.insert(draft.key.clone());
                    gone.push(format!("an untitled tab: {why}. Its text is kept, and opens once it can be read"));
                    None
                }
            },
            Entry::Log { path, follow } => {
                if !path.is_file() {
                    gone.push(format!("{} (no longer there)", name(&path)));
                    return None;
                }
                let id = self.open_log_view(path, window, cx)?;
                if let Some(TabItem::Log(l)) = self.index_of(id).and_then(|ix| self.tabs.get_mut(ix)) {
                    l.follow = follow;
                }
                Some(id)
            }
            Entry::Iis { pool, site } => {
                if !self.iis_available {
                    gone.push("IIS (not on this computer)".into());
                    return None;
                }
                self.session.iis_wanted = Some((pool, site));
                self.open_iis_manager(window, cx);
                self.iis_ix().map(|ix| self.tabs[ix].id())
            }
            Entry::IisSite { site } => {
                // Its data comes from the IIS tab (restored before it).
                self.iis_ix()?;
                self.iis_open_site_tab(site, window, cx);
                self.tabs.get(self.active).map(|t| t.id())
            }
            Entry::Services { selected } => {
                self.open_services(window, cx);
                let ix = self.services_ix()?;
                self.session.services_wanted = selected.clone();
                if let Some(v) = self.services_view_mut() {
                    v.selected = selected;
                }
                Some(self.tabs[ix].id())
            }
            Entry::Search { folder, query } => {
                if let Some(f) = &folder
                    && !f.is_dir()
                {
                    gone.push(format!("Find in Folder ({} is no longer there)", f.display()));
                    return None;
                }
                self.open_folder_search(folder, window, cx);
                let ix = self.tabs.iter().position(|t| matches!(t, TabItem::Search(_)))?;
                if let TabItem::Search(v) = &self.tabs[ix] {
                    let q = v.query.clone();
                    q.update(cx, |s, cx| s.set_value(query, window, cx));
                }
                Some(self.tabs[ix].id())
            }
        }
    }

    /// A file into a tab as when opened, without what opening by hand does
    /// (recent files, an "Opened" snapshot).
    fn restore_open(&mut self, path: &Path, in_editor: bool, window: &mut Window, cx: &mut Context<Self>) -> Option<u64> {
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if !in_editor && crate::logview::should_open_as_large(path, len) {
            return self.open_log_view(path.to_path_buf(), window, cx);
        }
        match np_core::load(path) {
            Ok(file) => {
                let id = self.alloc_id();
                let doc = Document::from_loaded(id, file, window, cx);
                self.add_doc(doc, window, cx);
                Some(id)
            }
            Err(e) => {
                self.notify_error(e.to_string(), window, cx);
                None
            }
        }
    }

    fn restore_untitled(&mut self, text: String, draft: &Draft, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let id = self.alloc_id();
        let doc = Document::new_untitled(id, window, cx);
        self.add_doc(doc, window, cx);
        self.restore_draft(id, text, draft, window, cx);
        id
    }

    /// The draft's text into tab `id`, as an edit (Undo goes back to the
    /// file), keeping the draft's name for the next save of the session.
    fn restore_draft(&mut self, id: u64, text: String, draft: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.session.keys.insert(id, draft.key.clone());
        let Some(doc) = self.doc_mut(id) else { return };
        if let Some(e) = encoding_named(&draft.encoding) {
            doc.encoding = e;
        }
        if let Some(l) = line_ending_named(&draft.line_ending) {
            doc.line_ending = l;
        }
        crate::find::replace_whole_text(doc, text, window, cx);
        doc.recompute_dirty(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Draft, Entry, Session, Store, VERSION, encoding_named, line_ending_named, ms, unchanged_since};
    use gpui_kit::component::input::Rope;
    use np_core::{LineEnding, TextEncoding};
    use std::path::Path;

    fn store_in(dir: &Path) -> Store {
        Store::open_in(dir.to_path_buf(), std::sync::Arc::new(np_core::vault::Vault::plain())).expect("store")
    }

    fn sample() -> Session {
        let draft = Draft {
            key: "k1".into(),
            encoding: "UTF-8".into(),
            line_ending: "LF".into(),
            base_len: Some(3),
            base_modified_ms: Some(1),
            conflict: false,
        };
        Session {
            version: VERSION,
            kept: vec![],
            active: 1,
            tabs: vec![
                Entry::File { path: "/srv/a.json".into(), in_editor: false, line: 4, column: 2, draft: Some(draft.clone()) },
                Entry::Untitled { draft: Draft { key: "k2".into(), ..draft } },
                Entry::Log { path: "/var/log/x.log".into(), follow: true },
                Entry::Iis { pool: Some("Api".into()), site: None },
                Entry::IisSite { site: "Default Web Site".into() },
                Entry::Services { selected: Some("W3SVC".into()) },
                Entry::Search { folder: None, query: "error".into() },
            ],
        }
    }

    #[test]
    fn sessions_and_drafts_survive_and_never_lose_text() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        // A second process cannot take the session while this one has it.
        assert!(
            std::fs::OpenOptions::new().write(true).open(dir.path().join("session.lock")).unwrap().try_lock().is_err(),
            "the lock is held"
        );

        let s = sample();
        let json = serde_json::to_string_pretty(&s).unwrap();
        let stray = dir.path().join("drafts/old.txt");
        std::fs::write(&stray, "closed tab").unwrap();
        store.write(&[("k1".into(), Rope::from("draft one")), ("k2".into(), Rope::from("مسودة"))], &json, &Default::default()).unwrap();
        assert_eq!(store.load().unwrap(), Some(s));
        assert_eq!(store.read_draft("k1").unwrap().as_deref(), Some("draft one"));
        assert_eq!(store.read_draft("k2").unwrap().as_deref(), Some("مسودة"));
        assert!(!stray.exists(), "a draft no session names is deleted");

        // Older files without the optional fields still read.
        std::fs::write(dir.path().join("session.json"), r#"{"version":1,"active":0,"tabs":[{"kind":"file","path":"/x.md"}]}"#).unwrap();
        assert!(matches!(&store.load().unwrap().unwrap().tabs[0], Entry::File { draft: None, line: 0, .. }));

        // A restore that never finished: set aside with its drafts, not lost.
        store.write(&[("k1".into(), Rope::from("keep me"))], &json, &Default::default()).unwrap();
        store.begin_restore();
        let (_, kept) = store.load().unwrap_err();
        assert_eq!(std::fs::read_to_string(kept.join("drafts/k1.txt")).unwrap(), "keep me");
        assert_eq!(store.load().unwrap(), None, "next start begins afresh");

        // A session that does not read back is refused, drafts untouched.
        store.write(&[("k1".into(), Rope::from("safe"))], &json, &Default::default()).unwrap();
        assert!(store.write(&[], "", &Default::default()).is_err() && store.write(&[], "{", &Default::default()).is_err());
        assert_eq!(store.read_draft("k1").unwrap().as_deref(), Some("safe"));

        // A draft no tab names stays while it is marked as kept.
        let empty = serde_json::to_string(&Session { version: VERSION, active: 0, tabs: vec![], kept: vec![] }).unwrap();
        let keep: std::collections::HashSet<String> = ["k1".to_string()].into();
        store.write(&[], &empty, &keep).unwrap();
        assert!(store.read_draft("k1").unwrap().is_some(), "kept");

        // Unreadable: set aside too.
        std::fs::write(dir.path().join("session.json"), "{ not json").unwrap();
        let (why, kept) = store.load().unwrap_err();
        assert!(why.contains("could not be read") && kept.join("session.json").exists());
    }

    #[test]
    fn a_draft_knows_when_its_file_changed() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        std::fs::write(&f, "abc").unwrap();
        let stamp = np_core::disk_stamp(&f).unwrap();
        let d = Draft {
            key: "k".into(),
            encoding: "UTF-8".into(),
            line_ending: "LF".into(),
            base_len: Some(stamp.len),
            base_modified_ms: stamp.modified.and_then(ms),
            conflict: false,
        };
        assert!(unchanged_since(&f, &d));
        std::fs::write(&f, "abcd").unwrap();
        assert!(!unchanged_since(&f, &d));
        assert!(!unchanged_since(&dir.path().join("gone.txt"), &d));
        assert_eq!(encoding_named(TextEncoding::Utf8.label()), Some(TextEncoding::Utf8));
        assert_eq!(line_ending_named(LineEnding::CrLf.label()), Some(LineEnding::CrLf));
    }
}
