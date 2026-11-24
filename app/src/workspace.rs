//! The main window's state and behaviour: open documents, saving, file
//! watching, find, go-to-line, format, compare, layered settings, history and
//! preferences. Window chrome is drawn in `chrome.rs`, side panels in
//! `panels.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState, Position};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_core::{FileKind, LineEnding, TextEncoding};
use np_formats::layers::{self, Effective, Layer};
use np_history::{Reason, Snapshot, Store};

use crate::actions::*;
use crate::compare::{self, CompareView, Side};
use crate::document::{self, Document};
use crate::find::{self, FindBar};
use crate::panels::{IisState, Panel};
use crate::settings::Settings;

pub enum TabItem {
    Doc(Document),
    Compare(CompareView),
    /// Huge file in the read-only large-file viewer.
    Log(crate::logview::LogView),
}

impl TabItem {
    pub fn id(&self) -> u64 {
        match self {
            TabItem::Doc(d) => d.id,
            TabItem::Compare(c) => c.id,
            TabItem::Log(l) => l.id,
        }
    }
}

/// The merged view of a layered JSON set (`name.json` + `name.Env.json`).
pub struct LayersView {
    pub base: PathBuf,
    pub envs: Vec<(String, PathBuf)>,
    /// Environment layered on top of the base; `None` = base only.
    pub selected: Option<String>,
    pub layer_names: Vec<String>,
    pub layer_paths: Vec<PathBuf>,
    pub rows: Vec<Effective>,
    pub error: Option<String>,
}

pub struct GoToBar {
    pub visible: bool,
    pub input: Entity<InputState>,
    /// Where the cursor was when the bar opened; Escape goes back there.
    pub origin: Option<Position>,
}

pub struct Workspace {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) tabs: Vec<TabItem>,
    pub(crate) active: usize,
    next_id: u64,
    closed: Vec<PathBuf>,
    pub(crate) settings: Settings,
    pub(crate) find: FindBar,
    pub(crate) goto: GoToBar,
    pub(crate) keys_filter: Entity<InputState>,
    pub(crate) keys_effective: bool,
    pub(crate) layers: Option<LayersView>,
    /// Environment chosen per layered set (keyed by base file path).
    layer_choice: HashMap<PathBuf, Option<String>>,
    pub(crate) snapshot_label: Entity<InputState>,
    pub(crate) iis_account: Entity<InputState>,
    pub(crate) ignore_keys_input: Entity<InputState>,
    pub(crate) ignore_lines_input: Entity<InputState>,
    pub(crate) history: Option<Store>,
    pub(crate) history_list: Vec<Snapshot>,
    pub(crate) iis: Option<IisState>,
    pub(crate) track: Option<crate::track_ui::TrackView>,
    pub(crate) track_store: Option<PathBuf>,
    pub(crate) track_inputs: crate::track_ui::TrackInputs,
    pub(crate) folders: Vec<crate::extras::FolderView>,
    pub(crate) folders_scanning: bool,
    /// Cached list of tracked folders (refreshed in the background).
    pub(crate) tracked_roots: Vec<PathBuf>,
    pub(crate) weak: WeakEntity<Workspace>,
    window_title: String,
    issue_cursor: usize,
    pub(crate) settings_dirty: bool,
    _subscriptions: Vec<Subscription>,
    _watcher: Task<()>,
    _os_opens: Task<()>,
}

impl Workspace {
    pub fn new(window: &mut Window, requests: crate::OpenRequests, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let find = FindBar::new(window, cx);
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let keys_filter = input("Filter keys or values");
        let snapshot_label = input("Label, e.g. before v2.4 deploy");
        let iis_account = input(r"IIS AppPool\MyPool");
        let goto_input = input("Line or line:column");
        let ignore_keys_input = input("Ignore keys, e.g. ConnectionStrings:*, *:Password");
        let ignore_lines_input = input("Ignore lines matching (regex | regex)");
        let keys = settings.ignore_keys.join(", ");
        let lines = settings.ignore_lines.join(" | ");
        ignore_keys_input.update(cx, |s, cx| s.set_value(keys, window, cx));
        ignore_lines_input.update(cx, |s, cx| s.set_value(lines, window, cx));

        let track_inputs = crate::track_ui::TrackInputs::new(window, cx);
        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &track_inputs.note,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.take_track_checkpoint(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &find.find_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => this.refresh_find(cx),
                InputEvent::PressEnter { shift, .. } => this.find_step(!*shift, window, cx),
                _ => {}
            },
        ));
        subs.push(cx.subscribe_in(
            &find.replace_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.replace_one(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe(&keys_filter, |_, _, _: &InputEvent, cx| cx.notify()));
        subs.push(cx.subscribe_in(
            &snapshot_label,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.take_snapshot(window, cx);
                }
            },
        ));
        subs.push(cx.subscribe_in(
            &goto_input,
            window,
            |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => this.goto_preview(window, cx),
                InputEvent::PressEnter { .. } => this.close_goto(true, window, cx),
                _ => {}
            },
        ));
        for input in [&ignore_keys_input, &ignore_lines_input] {
            subs.push(
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, _, cx| {
                    if let InputEvent::PressEnter { .. } | InputEvent::Blur = ev {
                        this.apply_ignore_inputs(cx);
                    }
                }),
            );
        }

        // Ask before closing the window with unsaved work.
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.confirm_quit(window, cx))
                .unwrap_or(true)
        });

        // Notice files changed by other programs (deployments, scripts).
        let watcher = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                // Tracked folder: notice added/changed/deleted files, wherever
                // the change came from.
                let _ = this.update(cx, |this, cx| {
                    this.refresh_track_status(cx);
                    this.refresh_folders(cx);
                    this.log_tick(cx);
                    if std::mem::take(&mut this.settings_dirty) {
                        this.settings.save();
                    }
                });
                let Ok(list) = this.update(cx, |this, _| this.watch_list()) else {
                    break;
                };
                if list.is_empty() {
                    continue;
                }
                let changed = cx
                    .background_spawn(async move {
                        list.into_iter()
                            .filter(|(_, p, old)| np_core::disk_stamp(p) != *old)
                            .map(|(id, _, _)| id)
                            .collect::<Vec<_>>()
                    })
                    .await;
                if changed.is_empty() {
                    continue;
                }
                let _ = this.update_in(cx, |this, window, cx| {
                    for id in changed {
                        this.on_disk_change(id, window, cx);
                    }
                });
            }
        });

        // Files handed over by the OS (Finder "Open With", Dock drops).
        let os_opens = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let paths: Vec<PathBuf> = match requests.lock() {
                    Ok(mut q) => q.drain(..).collect(),
                    Err(_) => break,
                };
                if paths.is_empty() {
                    continue;
                }
                let alive = this.update_in(cx, |this, window, cx| {
                    for p in paths {
                        this.open_path(p, window, cx);
                    }
                    cx.activate(true);
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        let mut this = Self {
            weak: cx.entity().downgrade(),
            folders: Vec::new(),
            folders_scanning: false,
            tracked_roots: Vec::new(),
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            closed: Vec::new(),
            settings,
            find,
            goto: GoToBar {
                visible: false,
                input: goto_input,
                origin: None,
            },
            keys_filter,
            keys_effective: true,
            layers: None,
            layer_choice: HashMap::new(),
            snapshot_label,
            iis_account,
            ignore_keys_input,
            ignore_lines_input,
            history: Store::open_default().ok(),
            history_list: Vec::new(),
            iis: None,
            track: None,
            track_store: np_track::Tracker::default_store(),
            track_inputs,
            window_title: String::new(),
            issue_cursor: 0,
            settings_dirty: false,
            _subscriptions: subs,
            _watcher: watcher,
            _os_opens: os_opens,
        };
        this.restore_folders(cx);
        crate::theme::apply(this.settings.theme.as_deref(), cx);
        // Follow the system light/dark switch unless a theme was chosen.
        let appearance = cx.observe_window_appearance(window, |this, _, cx| {
            if this.settings.theme.is_none() {
                crate::theme::apply(None, cx);
            }
        });
        this._subscriptions.push(appearance);
        this
    }

    // ----- lookup ----------------------------------------------------------------

    pub(crate) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(crate) fn active_doc(&self) -> Option<&Document> {
        match self.tabs.get(self.active) {
            Some(TabItem::Doc(d)) => Some(d),
            _ => None,
        }
    }

    pub(crate) fn active_doc_mut(&mut self) -> Option<&mut Document> {
        match self.tabs.get_mut(self.active) {
            Some(TabItem::Doc(d)) => Some(d),
            _ => None,
        }
    }

    pub(crate) fn doc(&self, id: u64) -> Option<&Document> {
        self.tabs.iter().find_map(|t| match t {
            TabItem::Doc(d) if d.id == id => Some(d),
            _ => None,
        })
    }

    fn doc_mut(&mut self, id: u64) -> Option<&mut Document> {
        self.tabs.iter_mut().find_map(|t| match t {
            TabItem::Doc(d) if d.id == id => Some(d),
            _ => None,
        })
    }

    fn doc_by_path(&self, path: &Path) -> Option<&Document> {
        self.tabs.iter().find_map(|t| match t {
            TabItem::Doc(d) if d.path.as_deref() == Some(path) => Some(d),
            _ => None,
        })
    }

    pub(crate) fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id() == id)
    }

    fn watch_list(&self) -> Vec<(u64, PathBuf, Option<np_core::DiskStamp>)> {
        self.tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) => d.path.clone().map(|p| (d.id, p, d.stamp)),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn notify_error(
        &self,
        msg: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.push_notification(Notification::error(msg), cx);
    }

    pub(crate) fn notify_info(
        &self,
        msg: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.push_notification(Notification::info(msg), cx);
    }

    fn snapshot(&self, path: &Path, bytes: &[u8], reason: Reason, label: Option<String>) {
        if probe_mode() {
            return;
        }
        if let Some(store) = &self.history {
            let _ = store.snapshot(path, bytes, reason, label);
        }
    }

    /// Text of a file: from its open tab (unsaved edits included) or disk.
    fn text_of(&self, path: &Path, cx: &App) -> String {
        match self.doc_by_path(path) {
            Some(d) => d.text(cx),
            None => std::fs::read(path)
                .map(|b| np_core::decode(&b).text)
                .unwrap_or_default(),
        }
    }

    // ----- opening and tabs ------------------------------------------------------

    pub fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.alloc_id();
        let doc = Document::new_untitled(id, window, cx);
        self.add_doc(doc, window, cx);
    }

    /// Open `path` (or switch to its tab). Returns the document id.
    pub fn open_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let path = np_core::clean_path(&path);
        if path.is_dir() {
            self.add_folder(path, cx);
            return None;
        }
        // Huge files go to the large-file viewer, never into memory.
        if let Some(ix) = self
            .tabs
            .iter()
            .position(|t| matches!(t, TabItem::Log(l) if l.path == path))
        {
            self.activate(ix, window, cx);
            return Some(self.tabs[ix].id());
        }
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if crate::logview::should_open_as_large(&path, len) && self.doc_by_path(&path).is_none() {
            return self.open_log_view(path, window, cx);
        }
        if let Some(id) = self.doc_by_path(&path).map(|d| d.id) {
            if let Some(ix) = self.index_of(id) {
                self.activate(ix, window, cx);
            }
            return Some(id);
        }
        match np_core::load(&path) {
            Ok(file) => {
                self.snapshot(&path, &file.bytes, Reason::Opened, None);
                let mixed = file.mixed_line_endings;
                let id = self.alloc_id();
                let doc = Document::from_loaded(id, file, window, cx);
                // Replace a lone blank Untitled tab.
                if self.tabs.len() == 1
                    && matches!(self.tabs.first(), Some(TabItem::Doc(d))
                        if d.path.is_none() && !d.dirty && d.editor.read(cx).text().len() == 0)
                {
                    self.tabs.clear();
                    self.active = 0;
                }
                if !probe_mode() {
                    self.settings.remember_recent(&path);
                    self.settings.save();
                }
                self.add_doc(doc, window, cx);
                if mixed {
                    self.notify_info(
                        "This file mixes line endings. Saving normalises them to the one shown in the status bar.",
                        window,
                        cx,
                    );
                }
                Some(id)
            }
            Err(e) => {
                self.notify_error(e.to_string(), window, cx);
                None
            }
        }
    }

    fn add_doc(&mut self, mut doc: Document, window: &mut Window, cx: &mut Context<Self>) {
        let id = doc.id;
        doc._subscription = Some(cx.subscribe_in(
            &doc.editor,
            window,
            move |this, _, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    this.on_doc_changed(id, cx);
                }
            },
        ));
        self.tabs.push(TabItem::Doc(doc));
        let ix = self.tabs.len() - 1;
        self.schedule_analyze(id, false, cx);
        self.activate(ix, window, cx);
    }

    pub(crate) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if let Some(TabItem::Doc(d)) = self.tabs.get_mut(self.active)
            && let Some(c) = &d.find_highlights
        {
            c.set(Vec::new(), cx);
        }
        self.active = ix;
        self.goto.visible = false;
        self.refresh_find(cx);
        self.reload_history_list();
        self.refresh_layers(cx);
        self.sync_tracker(cx);
        if self.settings.panel == Some(Panel::Iis) {
            self.run_iis_check(None, cx);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn focus_active(&self, window: &mut Window, cx: &mut App) {
        match self.tabs.get(self.active) {
            Some(TabItem::Doc(d)) => {
                let handle = d.editor.focus_handle(cx);
                window.defer(cx, move |window, cx| handle.focus(window, cx));
            }
            _ => self.focus_handle.focus(window, cx),
        }
    }

    pub(crate) fn close_tab_id(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else { return };
        if let TabItem::Doc(d) = &self.tabs[ix]
            && d.dirty
        {
            let name = d.file_name();
            let answer = window.prompt(
                PromptLevel::Warning,
                &format!("Save changes to {name}?"),
                Some("Your changes will be lost if you don't save them."),
                &["Save", "Don't Save", "Cancel"],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                let choice = answer.await.unwrap_or(2);
                let _ = this.update_in(cx, |this, window, cx| match choice {
                    0 => {
                        if this.save_id(id, false, window, cx) {
                            this.remove_tab(id, window, cx);
                        }
                    }
                    1 => this.remove_tab(id, window, cx),
                    _ => {}
                });
            })
            .detach();
            return;
        }
        self.remove_tab(id, window, cx);
    }

    fn remove_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else { return };
        let active_id = self.tabs.get(self.active).map(TabItem::id);
        if let TabItem::Doc(d) = &self.tabs[ix]
            && let Some(p) = &d.path
        {
            self.closed.push(p.clone());
        }
        self.tabs.remove(ix);
        if self.tabs.is_empty() {
            self.active = 0;
            self.new_file(window, cx);
            return;
        }
        // Closing a background tab keeps the current one active.
        let next = active_id
            .filter(|a| *a != id)
            .and_then(|a| self.index_of(a))
            .unwrap_or_else(|| ix.min(self.tabs.len() - 1));
        self.active = next;
        self.activate(next, window, cx);
    }

    // ----- editing state ------------------------------------------------------------

    fn on_doc_changed(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(doc) = self.doc_mut(id) {
            doc.recompute_dirty(cx);
            // Line numbers moved: our fold ranges are stale until the next
            // analysis (the editor's own brace folding covers the gap).
            doc.folds.clear();
            // Untitled tabs have no extension: pick JSON/XML from the content.
            if doc.path.is_none() && !doc.language_locked {
                let kind = {
                    let rope = doc.editor.read(cx).text();
                    let head = rope.slice(0..rope.len().min(256)).to_string();
                    np_core::detect_kind(None, &head)
                };
                if kind != doc.kind {
                    doc.refresh_kind(cx);
                }
            }
        }
        if self.active_doc().is_some_and(|d| d.id == id) && self.find.visible {
            self.refresh_find(cx);
        }
        self.schedule_analyze(id, true, cx);
        cx.notify();
    }

    /// Health check, key flattening, live compares and layers; debounced
    /// while typing.
    fn schedule_analyze(&mut self, id: u64, debounce: bool, cx: &mut Context<Self>) {
        let Some(doc) = self.doc_mut(id) else { return };
        doc.analyze_task = cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
            }
            // Plain text has no health check, keys or folds: skip copying
            // the whole text (it can be large) just to find nothing.
            let Ok(Some((kind, text, path))) = this.update(cx, |this, cx| {
                this.doc(id).map(|d| {
                    let text = (d.kind != FileKind::Other).then(|| d.text(cx));
                    (d.kind, text, d.path.clone())
                })
            }) else {
                return;
            };
            let (report, entries, folds) = match text {
                Some(text) => {
                    cx.background_spawn(async move {
                        let (r, e) = document::analyze(kind, &text, path.as_deref());
                        (r, e, document::fold_ranges(kind, &text))
                    })
                    .await
                }
                None => (None, Vec::new(), Vec::new()),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(doc) = this.doc_mut(id) {
                    doc.report = report;
                    doc.entries = entries;
                    doc.apply_diagnostics(cx);
                    // Our own fold ranges: braces *and* brackets for JSON,
                    // elements for XML, indentation for YAML. Applied (and
                    // re-applied after the highlighter) by `sync_folds`.
                    doc.folds = folds;
                }
                this.refresh_compares_for(id, cx);
                this.refresh_layers(cx);
                cx.notify();
            });
        });
    }

    fn on_disk_change(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc_mut(id) else { return };
        let Some(path) = doc.path.clone() else { return };
        let name = doc.file_name();
        let loaded = match np_core::load(&path) {
            Ok(f) => f,
            Err(_) => {
                doc.stamp = np_core::disk_stamp(&path);
                self.notify_error(
                    format!("{name} was deleted or moved on disk. Save to write it back."),
                    window,
                    cx,
                );
                return;
            }
        };
        doc.stamp = loaded.stamp;
        if document::Fingerprint::of_str(&loaded.text) == doc.saved
            && loaded.encoding == doc.saved_encoding
        {
            return;
        }
        let dirty = doc.dirty;
        self.snapshot(&path, &loaded.bytes, Reason::ChangedOnDisk, None);
        let Some(doc) = self.doc_mut(id) else { return };
        if dirty {
            // Never overwrite unsaved edits: the banner asks.
            doc.conflict_on_disk = true;
            cx.notify();
            return;
        }
        Self::reload_from(doc, loaded, window, cx);
        self.reload_history_list();
        self.notify_info(
            format!("{name} changed on disk and was reloaded. The previous version is in History."),
            window,
            cx,
        );
    }

    fn reload_from(
        doc: &mut Document,
        loaded: np_core::LoadedFile,
        window: &mut Window,
        cx: &mut App,
    ) {
        doc.encoding = loaded.encoding;
        doc.line_ending = loaded.line_ending;
        doc.mixed_line_endings = loaded.mixed_line_endings;
        doc.mark_saved(&loaded.text, loaded.stamp);
        // Through the editor's edit path, so Undo brings back what was there.
        find::replace_whole_text(doc, loaded.text, window, cx);
    }

    pub(crate) fn reload_active_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        let Some(path) = doc.path.clone() else { return };
        match np_core::load(&path) {
            Ok(loaded) => Self::reload_from(doc, loaded, window, cx),
            Err(e) => self.notify_error(e.to_string(), window, cx),
        }
        cx.notify();
    }

    /// Re-read the file with a different encoding (when detection guessed
    /// wrong, e.g. legacy ANSI shown as UTF-8).
    pub(crate) fn reopen_with_encoding(
        &mut self,
        encoding: TextEncoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        let Some(path) = doc.path.clone() else { return };
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = np_core::decode_as(&bytes, encoding);
                doc.encoding = encoding;
                doc.saved_encoding = encoding;
                doc.saved = document::Fingerprint::of_str(&text);
                find::replace_whole_text(doc, text, window, cx);
            }
            Err(e) => self.notify_error(e.to_string(), window, cx),
        }
        cx.notify();
    }

    pub(crate) fn set_encoding(&mut self, encoding: TextEncoding, cx: &mut Context<Self>) {
        if let Some(d) = self.active_doc_mut() {
            d.encoding = encoding;
            d.recompute_dirty(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_line_ending(&mut self, eol: LineEnding, cx: &mut Context<Self>) {
        if let Some(d) = self.active_doc_mut() {
            d.line_ending = eol;
            d.mixed_line_endings = false;
            d.recompute_dirty(cx);
        }
        cx.notify();
    }

    // ----- saving ---------------------------------------------------------------------

    /// Returns true when written synchronously (false when a Save As dialog
    /// opened instead, or on error).
    pub(crate) fn save_id(
        &mut self,
        id: u64,
        save_as: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(doc) = self.doc(id) else {
            return false;
        };
        match (&doc.path, save_as) {
            (Some(path), false) => {
                let path = path.clone();
                self.write_doc(id, &path, window, cx)
            }
            _ => {
                let dir = doc
                    .path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(|| PathBuf::from("."));
                let name = doc.file_name();
                let rx = cx.prompt_for_new_path(&dir, Some(&name));
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(path))) = rx.await else { return };
                    let _ = this.update_in(cx, |this, window, cx| {
                        if let Some(doc) = this.doc_mut(id) {
                            doc.path = Some(path.clone());
                            doc.refresh_kind(cx);
                        }
                        this.write_doc(id, &path, window, cx);
                        this.schedule_analyze(id, false, cx);
                    });
                })
                .detach();
                false
            }
        }
    }

    fn write_doc(
        &mut self,
        id: u64,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Keep whatever is on disk right now (someone else may have changed
        // it in the last moments) before overwriting it.
        if let Ok(disk) = std::fs::read(path) {
            self.snapshot(path, &disk, Reason::ChangedOnDisk, None);
        }
        let Some(doc) = self.doc_mut(id) else {
            return false;
        };
        let text = doc.text(cx);
        match np_core::save_atomic(path, &text, doc.encoding, doc.line_ending) {
            Ok((bytes, stamp)) => {
                doc.mark_saved(&text, stamp);
                doc.mixed_line_endings = false;
                self.snapshot(path, &bytes, Reason::Saved, None);
                self.reload_history_list();
                self.refresh_track_status(cx);
                cx.notify();
                true
            }
            Err(e) => {
                self.notify_error(format!("Could not save: {e}"), window, cx);
                false
            }
        }
    }

    pub(crate) fn confirm_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let dirty: Vec<u64> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) if d.dirty => Some(d.id),
                _ => None,
            })
            .collect();
        if dirty.is_empty() {
            return true;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("You have {} unsaved file(s).", dirty.len()),
            Some("Save them before closing?"),
            &["Save All", "Discard", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let choice = answer.await.unwrap_or(2);
            let _ = this.update_in(cx, |this, window, cx| match choice {
                0 => {
                    let all_saved = dirty.iter().all(|id| this.save_id(*id, false, window, cx));
                    if all_saved {
                        cx.quit();
                    }
                }
                1 => cx.quit(),
                _ => {}
            });
        })
        .detach();
        false
    }

    // ----- find -------------------------------------------------------------------------

    pub(crate) fn refresh_find(&mut self, cx: &mut Context<Self>) {
        let Workspace {
            find, tabs, active, ..
        } = self;
        if let Some(TabItem::Doc(doc)) = tabs.get_mut(*active) {
            find.refresh(doc, cx);
        }
        cx.notify();
    }

    pub(crate) fn find_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Workspace {
            find, tabs, active, ..
        } = self;
        if let Some(TabItem::Doc(doc)) = tabs.get_mut(*active) {
            find.step(doc, forward, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn replace_one(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Workspace {
            find, tabs, active, ..
        } = self;
        if let Some(TabItem::Doc(doc)) = tabs.get_mut(*active) {
            find.replace_one(doc, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Workspace {
            find, tabs, active, ..
        } = self;
        let mut n = 0;
        if let Some(TabItem::Doc(doc)) = tabs.get_mut(*active) {
            n = find.replace_all(doc, window, cx);
        }
        self.notify_info(
            format!("Replaced {n} occurrence(s). Undo reverts all of them."),
            window,
            cx,
        );
        cx.notify();
    }

    fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(log) = self.active_log() {
            let find = log.find.clone();
            find.update(cx, |s, cx| {
                s.focus(window, cx);
                s.select_all(window, cx);
            });
            return;
        }
        if self.active_doc().is_none() {
            return;
        }
        self.goto.visible = false;
        self.find.visible = true;
        self.find.replace_visible = replace || self.find.replace_visible;
        let doc = self.active_doc().unwrap();
        let state = doc.editor.read(cx);
        let range = state.selected_range();
        if !range.is_empty() && range.len() < 200 {
            let sel = state.text().slice(range).to_string();
            if !sel.contains('\n') {
                self.find
                    .find_input
                    .update(cx, |s, cx| s.set_value(sel, window, cx));
            }
        }
        let input = if replace && !self.find.find_input.read(cx).value().is_empty() {
            self.find.replace_input.clone()
        } else {
            self.find.find_input.clone()
        };
        input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        self.refresh_find(cx);
    }

    pub(crate) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.visible = false;
        let Workspace {
            find, tabs, active, ..
        } = self;
        if let Some(TabItem::Doc(doc)) = tabs.get_mut(*active) {
            find.clear(doc, cx);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    // ----- go to line ------------------------------------------------------------------

    fn open_goto(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        self.goto.origin = Some(doc.editor.read(cx).cursor_position());
        self.goto.visible = true;
        self.goto.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn parse_goto(&self, cx: &App) -> Option<(usize, usize)> {
        let value = self.goto.input.read(cx).value().to_string();
        let mut parts = value
            .split([':', ','])
            .map(|s| s.trim().parse::<usize>().ok());
        let line = parts.next().flatten()?;
        let col = parts.next().flatten().unwrap_or(1);
        Some((line.max(1) - 1, col.max(1) - 1))
    }

    /// Jump as the user types, without leaving the bar.
    fn goto_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((line, col)) = self.parse_goto(cx) else {
            return;
        };
        if let Some(doc) = self.active_doc() {
            let editor = doc.editor.clone();
            find::move_cursor_quietly(&editor, Position::new(line as u32, col as u32), window, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_goto(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.goto.visible {
            return;
        }
        self.goto.visible = false;
        if !commit && let (Some(origin), Some(doc)) = (self.goto.origin, self.active_doc()) {
            doc.editor
                .update(cx, |s, cx| s.set_cursor_position(origin, window, cx));
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(crate) fn go_to(
        &mut self,
        line: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_doc() else { return };
        doc.editor.update(cx, |state, cx| {
            let pos = Position::new(line as u32, column as u32);
            // Open any fold hiding the target, or the cursor stops at its edge.
            state.unfold_at(pos, cx);
            state.set_cursor_position(pos, window, cx);
            state.focus(window, cx);
        });
    }

    /// Open (or switch to) `path` and put the cursor on `line`.
    pub(crate) fn open_at(
        &mut self,
        path: PathBuf,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_path(path, window, cx).is_some() {
            self.go_to(line, 0, window, cx);
        }
    }

    /// Pick the language of the active tab (status bar menu).
    pub(crate) fn set_language(
        &mut self,
        syntax: &'static str,
        kind: FileKind,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        doc.set_language(syntax, kind, cx);
        let id = doc.id;
        self.schedule_analyze(id, false, cx);
        cx.notify();
    }

    /// Jump to the next problem in the active file (errors first). With no
    /// problems, toggle the Health panel instead.
    pub(crate) fn next_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut issues: Vec<(np_formats::Severity, usize, usize)> = self
            .active_doc()
            .and_then(|d| d.report.as_ref())
            .map(|r| {
                r.issues
                    .iter()
                    .map(|i| (i.severity, i.line, i.column))
                    .collect()
            })
            .unwrap_or_default();
        if issues.is_empty() {
            self.toggle_panel(Panel::Health, cx);
            return;
        }
        // Errors, then warnings, then hints; top to bottom within each.
        issues.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let i = self.issue_cursor % issues.len();
        self.issue_cursor = i + 1;
        let (_, line, col) = issues[i];
        self.go_to(line, col, window, cx);
        cx.notify();
    }

    pub(crate) fn fold(&mut self, fold: bool, cx: &mut Context<Self>) {
        if let Some(doc) = self.active_doc() {
            doc.editor.update(cx, |s, cx| {
                if fold {
                    s.fold_all(cx)
                } else {
                    s.unfold_all(cx)
                }
            });
        }
    }

    /// JSON: spread the object/array under the cursor over several lines
    /// (`expand`), or put it on one line.
    pub(crate) fn reshape_node(
        &mut self,
        expand: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_doc() else { return };
        if doc.kind != FileKind::Json {
            self.notify_info("Expand / collapse object works on JSON.", window, cx);
            return;
        }
        let text = doc.text(cx);
        let offset = doc.editor.read(cx).cursor();
        let result = if expand {
            np_formats::json::expand_at(&text, offset, "  ")
        } else {
            np_formats::json::collapse_at(&text, offset)
        };
        match result {
            Ok(new) if new == text => {}
            Ok(new) => find::replace_whole_text(self.active_doc().unwrap(), new, window, cx),
            Err(e) => self.notify_info(e, window, cx),
        }
    }

    // ----- format ----------------------------------------------------------------------

    fn format_active(&mut self, minify: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        let text = doc.text(cx);
        let result = match (doc.kind, minify) {
            (FileKind::Json, false) => np_formats::json::format(&text, "  "),
            (FileKind::Json, true) => np_formats::json::minify(&text),
            (FileKind::Xml, false) => np_formats::xml::format(&text, "  "),
            (FileKind::Xml, true) => {
                self.notify_info("Minify is for JSON only.", window, cx);
                return;
            }
            (FileKind::Yaml, _) => {
                self.notify_info(
                    "YAML is checked, not reformatted: rewriting YAML loses comments and can change meaning.",
                    window,
                    cx,
                );
                return;
            }
            (FileKind::Other, _) => {
                self.notify_info(
                    "Format works on JSON and XML. Pick a language from the status bar if this file is one.",
                    window,
                    cx,
                );
                return;
            }
        };
        match result {
            Ok(new) if new == text => self.notify_info("Already formatted.", window, cx),
            Ok(new) => find::replace_whole_text(self.active_doc().unwrap(), new, window, cx),
            Err(issue) => self.notify_error(
                format!(
                    "Not formatted: line {}, column {}: {}",
                    issue.line + 1,
                    issue.column + 1,
                    issue.message
                ),
                window,
                cx,
            ),
        }
    }

    // ----- compare -----------------------------------------------------------------------

    fn side_of(&self, id: u64, cx: &App) -> Option<Side> {
        let d = self.doc(id)?;
        Some(Side {
            title: d
                .path
                .as_deref()
                .map(np_core::display_path)
                .unwrap_or_else(|| d.file_name()),
            doc: Some(id),
            text: d.text(cx),
        })
    }

    pub(crate) fn open_compare(
        &mut self,
        left: Side,
        right: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_compare_as(left, right, None, window, cx);
    }

    /// Like `open_compare`, with the file name and kind given when neither
    /// side is an open tab (e.g. a deleted file vs its checkpoint).
    pub(crate) fn open_compare_as(
        &mut self,
        left: Side,
        right: Side,
        named: Option<(String, FileKind)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = right
            .doc
            .and_then(|id| self.doc(id))
            .or_else(|| left.doc.and_then(|id| self.doc(id)));
        let (name, kind) = match (source, named) {
            (Some(d), _) => (d.file_name(), d.kind),
            (None, Some(n)) => n,
            (None, None) => ("file".into(), np_core::detect_kind(None, &right.text)),
        };
        let id = self.alloc_id();
        let view = CompareView::new(id, &name, kind, left, right, &self.settings, cx);
        if view.identical {
            self.notify_info("No differences: both sides are identical.", window, cx);
        }
        self.tabs.push(TabItem::Compare(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    pub(crate) fn compare_tab_pair(
        &mut self,
        left_id: u64,
        right_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(l), Some(r)) = (self.side_of(left_id, cx), self.side_of(right_id, cx)) else {
            return;
        };
        self.open_compare(l, r, window, cx);
    }

    /// Open another file as a tab (so both sides are editable) and compare.
    fn compare_with_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.active_doc().map(|d| d.id) else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Compare with".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(other) = this.open_path(path, window, cx) {
                    this.compare_tab_pair(other, current, window, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn compare_with_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        let Some(path) = doc.path.clone() else {
            self.notify_info("This file has never been saved.", window, cx);
            return;
        };
        let id = doc.id;
        match np_core::load(&path) {
            Ok(disk) => {
                let left = Side {
                    title: format!("{} (on disk)", np_core::display_path(&path)),
                    doc: None,
                    text: disk.text,
                };
                let right = self.side_of(id, cx).unwrap();
                self.open_compare(left, right, window, cx);
            }
            Err(e) => self.notify_error(e.to_string(), window, cx),
        }
    }

    pub(crate) fn compare_with_tab_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::Sizable as _;
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        let Some(current) = self.active_doc().map(|d| d.id) else {
            return;
        };
        let others: Vec<(u64, String)> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) if d.id != current => Some((
                    d.id,
                    d.path
                        .as_deref()
                        .map(np_core::display_path)
                        .unwrap_or_else(|| d.file_name()),
                )),
                _ => None,
            })
            .collect();
        if others.is_empty() {
            self.notify_info(
                "Open another file first, then compare the two tabs.",
                window,
                cx,
            );
            return;
        }
        let ws = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let mut list = v_flex().gap_1();
            for (id, title) in &others {
                let (id, ws) = (*id, ws.clone());
                list = list.child(
                    Button::new(("cmp", id as usize))
                        .ghost()
                        .small()
                        .label(title.clone())
                        .on_click(move |_, window, cx| {
                            ws.update(cx, |this, cx| {
                                this.compare_tab_pair(id, current, window, cx)
                            });
                            window.close_dialog(cx);
                        }),
                );
            }
            dialog.title("Compare the current file with…").child(list)
        });
    }

    /// Re-run compares showing document `id` after it changed.
    fn refresh_compares_for(&mut self, id: u64, cx: &mut Context<Self>) {
        let referenced = self.tabs.iter().any(|t| {
            matches!(t, TabItem::Compare(c) if c.left.doc == Some(id) || c.right.doc == Some(id))
        });
        if !referenced {
            return;
        }
        let Some(text) = self.doc(id).map(|d| d.text(cx)) else {
            return;
        };
        let Workspace { tabs, settings, .. } = self;
        for t in tabs.iter_mut() {
            if let TabItem::Compare(c) = t {
                let mut touched = false;
                if c.left.doc == Some(id) {
                    c.left.text = text.clone();
                    touched = true;
                }
                if c.right.doc == Some(id) {
                    c.right.text = text.clone();
                    touched = true;
                }
                if touched {
                    c.recompute(settings, cx);
                }
            }
        }
    }

    pub(crate) fn with_compare(
        &mut self,
        cid: u64,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut CompareView, &Settings, &mut App),
    ) {
        let Workspace { tabs, settings, .. } = self;
        if let Some(TabItem::Compare(c)) = tabs.iter_mut().find(|t| t.id() == cid) {
            f(c, settings, cx);
        }
        cx.notify();
    }

    /// Copy the values at `paths` from one side of compare `cid` into the
    /// other, as one undoable edit in the receiving tab.
    pub(crate) fn apply_compare(
        &mut self,
        cid: u64,
        paths: Vec<String>,
        to_right: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(TabItem::Compare(c)) = self.tabs.iter().find(|t| t.id() == cid) else {
            return;
        };
        let (src, dst) = if to_right {
            (&c.left, &c.right)
        } else {
            (&c.right, &c.left)
        };
        let Some(dst_id) = dst.doc else {
            self.notify_info(
                "That side is a saved copy, not an open file, so it can't receive values.",
                window,
                cx,
            );
            return;
        };
        let kind = c.kind;
        let src_text = src.text.clone();
        let Some(doc) = self.doc(dst_id) else { return };
        let mut text = doc.text(cx);
        let mut failed = Vec::new();
        for p in &paths {
            match compare::copy_value(kind, &src_text, &text, p) {
                Ok(t) => text = t,
                Err(e) => failed.push(e),
            }
        }
        let applied = paths.len() - failed.len();
        if applied > 0 {
            find::replace_whole_text(self.doc(dst_id).unwrap(), text, window, cx);
        }
        if !failed.is_empty() {
            self.notify_error(failed.join("\n"), window, cx);
        } else if applied > 1 {
            let name = self.doc(dst_id).map(|d| d.file_name()).unwrap_or_default();
            self.notify_info(
                format!(
                    "Copied {applied} values into {name}. Save it to keep them, or Undo there."
                ),
                window,
                cx,
            );
        }
    }

    pub(crate) fn ignore_key(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .settings
            .ignore_keys
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&path))
        {
            self.settings.ignore_keys.push(path);
            self.settings.save();
        }
        let text = self.settings.ignore_keys.join(", ");
        self.ignore_keys_input
            .update(cx, |s, cx| s.set_value(text, window, cx));
        cx.notify();
    }

    fn apply_ignore_inputs(&mut self, cx: &mut Context<Self>) {
        let keys = self.ignore_keys_input.read(cx).value().to_string();
        let lines = self.ignore_lines_input.read(cx).value().to_string();
        self.settings.ignore_keys = keys
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        self.settings.ignore_lines = lines
            .split(" | ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        self.settings.save();
        let Workspace { tabs, settings, .. } = self;
        for t in tabs.iter_mut() {
            if let TabItem::Compare(c) = t {
                c.recompute(settings, cx);
            }
        }
        cx.notify();
    }

    // ----- layered settings -------------------------------------------------------------

    /// Rebuild the effective (base + environment) view for the active file.
    pub(crate) fn refresh_layers(&mut self, cx: &mut Context<Self>) {
        let path = self.active_doc().and_then(|d| d.path.clone());
        let Some((path, (base, envs))) = path.and_then(|p| layers::siblings(&p).map(|s| (p, s)))
        else {
            self.layers = None;
            return;
        };
        let this_env = layers::layer_name(&path).and_then(|(_, e)| e);
        let selected = match (this_env, self.layer_choice.get(&base)) {
            // An environment file always shows itself on top of the base.
            (Some(e), _) => Some(e),
            (None, Some(choice)) => choice.clone(),
            (None, None) => {
                // Base file: preselect the environment this folder belongs to.
                let folder_env = np_core::detect_environment(&path);
                envs.iter()
                    .find(|(name, _)| {
                        folder_env.is_some()
                            && np_core::detect_environment(Path::new(&format!("x.{name}.json")))
                                == folder_env
                    })
                    .map(|(n, _)| n.clone())
            }
        };

        let mut layer_paths = vec![base.clone()];
        let mut list = vec![Layer {
            name: base
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            text: self.text_of(&base, cx),
        }];
        if let Some(sel) = &selected
            && let Some((name, p)) = envs.iter().find(|(n, _)| n.eq_ignore_ascii_case(sel))
        {
            layer_paths.push(p.clone());
            list.push(Layer {
                name: name.clone(),
                text: self.text_of(p, cx),
            });
        }
        let (rows, error) = match layers::effective(&list) {
            Ok(rows) => (rows, None),
            Err((ix, issue)) => (
                Vec::new(),
                Some(format!(
                    "{} does not parse (line {}): {}",
                    list[ix].name,
                    issue.line + 1,
                    issue.message
                )),
            ),
        };
        self.layers = Some(LayersView {
            base,
            envs,
            selected,
            layer_names: list.into_iter().map(|l| l.name).collect(),
            layer_paths,
            rows,
            error,
        });
    }

    pub(crate) fn select_layer(&mut self, env: Option<String>, cx: &mut Context<Self>) {
        if let Some(base) = self.layers.as_ref().map(|l| l.base.clone()) {
            self.layer_choice.insert(base, env);
            self.refresh_layers(cx);
        }
        cx.notify();
    }

    // ----- history ------------------------------------------------------------------------

    pub(crate) fn reload_history_list(&mut self) {
        self.history_list = match (
            &self.history,
            self.active_doc().and_then(|d| d.path.clone()),
        ) {
            (Some(store), Some(path)) => store.list(&path).unwrap_or_default(),
            _ => Vec::new(),
        };
    }

    pub(crate) fn take_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        let Some(path) = doc.path.clone() else {
            self.notify_info(
                "Save the file first; history is kept per file path.",
                window,
                cx,
            );
            return;
        };
        let bytes = np_core::encode(&doc.text(cx), doc.encoding, doc.line_ending);
        let label = self.snapshot_label.read(cx).value().to_string();
        self.snapshot(&path, &bytes, Reason::Manual, Some(label));
        self.snapshot_label
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.reload_history_list();
        cx.notify();
    }

    pub(crate) fn compare_snapshot(
        &mut self,
        snap: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(store), Some(doc)) = (&self.history, self.active_doc()) else {
            return;
        };
        let Some(path) = doc.path.clone() else { return };
        let id = doc.id;
        match store.read(&path, snap) {
            Ok(bytes) => {
                let left = Side {
                    title: format!(
                        "{} · {}",
                        fmt_time(snap.time_ms),
                        snap.label
                            .clone()
                            .unwrap_or_else(|| snap.reason.label().into())
                    ),
                    doc: None,
                    text: np_core::decode(&bytes).text,
                };
                let right = self.side_of(id, cx).unwrap();
                self.open_compare(left, right, window, cx);
            }
            Err(e) => self.notify_error(e.to_string(), window, cx),
        }
    }

    pub(crate) fn restore_snapshot(
        &mut self,
        snap: &Snapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(store), Some(doc)) = (&self.history, self.active_doc()) else {
            return;
        };
        let Some(path) = doc.path.clone() else { return };
        match store.read(&path, snap) {
            Ok(bytes) => {
                let decoded = np_core::decode(&bytes);
                let doc = self.active_doc_mut().unwrap();
                doc.encoding = decoded.encoding;
                doc.line_ending = decoded.line_ending;
                find::replace_whole_text(doc, decoded.text, window, cx);
                self.notify_info(
                    "Restored into the editor. Review, then Save (or Undo).",
                    window,
                    cx,
                );
            }
            Err(e) => self.notify_error(e.to_string(), window, cx),
        }
    }

    // ----- IIS -----------------------------------------------------------------------------

    pub(crate) fn run_iis_check(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        let folder = folder.or_else(|| {
            self.active_doc()
                .and_then(|d| d.path.as_deref()?.parent().map(Path::to_path_buf))
        });
        let Some(folder) = folder else {
            self.iis = None;
            return;
        };
        let typed = self.iis_account.read(cx).value().trim().to_string();
        self.iis = Some(IisState::check(
            folder,
            (!typed.is_empty()).then_some(typed),
        ));
        cx.notify();
    }

    // ----- panels and preferences -----------------------------------------------------------

    pub(crate) fn set_panel(&mut self, panel: Option<Panel>, cx: &mut Context<Self>) {
        self.settings.panel = panel;
        self.settings.save();
        match panel {
            Some(Panel::History) => self.reload_history_list(),
            Some(Panel::Iis) => self.run_iis_check(None, cx),
            Some(Panel::Keys) => self.refresh_layers(cx),
            Some(Panel::Changes) => {
                self.sync_tracker(cx);
                self.refresh_track_status(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(crate) fn toggle_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        let next = if self.settings.panel == Some(panel) {
            None
        } else {
            Some(panel)
        };
        self.set_panel(next, cx);
    }

    pub(crate) fn set_wrap(&mut self, wrap: Option<bool>, cx: &mut Context<Self>) {
        self.settings.wrap = wrap;
        self.settings.save();
        cx.notify();
    }

    /// Apply the effective wrap setting to the active editor when it changes.
    /// Automatic wrap: on when the editor area (window minus sidebar and
    /// side panel) is narrower than about 110 monospace columns.
    pub(crate) fn auto_wrap(&self, window: &Window, cx: &App) -> bool {
        let mut width = window.viewport_size().width - px(70.); // gutter and padding
        if self.settings.sidebar {
            width -= px(self.settings.sidebar_width);
        }
        if self.settings.panel.is_some() && self.active_doc().is_some() {
            width -= px(self.settings.panel_width);
        }
        let column = cx.theme().mono_font_size * 0.6;
        width < column * 110.
    }

    /// Keep our fold ranges on the active editor; its highlighter replaces
    /// them with brace-only ranges whenever it re-parses.
    fn sync_folds(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        if doc.folds.is_empty() {
            return;
        }
        // Cheap check (runs every frame): count and both ends.
        let same = {
            let have = doc.editor.read(cx).fold_candidates();
            let eq = |h: &gpui_kit::component::input::FoldRange, f: &(usize, usize)| {
                h.start_line == f.0 && h.end_line == f.1
            };
            have.len() == doc.folds.len()
                && have
                    .first()
                    .zip(doc.folds.first())
                    .is_none_or(|(h, f)| eq(h, f))
                && have
                    .last()
                    .zip(doc.folds.last())
                    .is_none_or(|(h, f)| eq(h, f))
        };
        if !same {
            let ranges = doc
                .folds
                .iter()
                .map(|(a, b)| gpui_kit::component::input::FoldRange::new(*a, *b))
                .collect();
            doc.editor
                .update(cx, |s, cx| s.apply_highlighter_fold_candidates(ranges, cx));
        }
    }

    fn sync_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self.settings.effective_wrap(self.auto_wrap(window, cx));
        if let Some(d) = self.active_doc_mut()
            && d.soft_wrap != want
        {
            d.soft_wrap = want;
            d.editor
                .update(cx, |s, cx| s.set_soft_wrap(want, window, cx));
        }
    }

    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.settings.sidebar = !self.settings.sidebar;
        self.settings.save();
        cx.notify();
    }

    pub(crate) fn toggle_mask(&mut self, cx: &mut Context<Self>) {
        self.settings.mask_secrets = !self.settings.mask_secrets;
        self.settings.save();
        cx.notify();
    }

    pub(crate) fn prompt_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                for p in paths {
                    this.open_path(p, window, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn copy_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self.active_doc().and_then(|d| d.path.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(p.display().to_string()));
            self.notify_info("Path copied.", window, cx);
        }
    }

    pub(crate) fn reveal(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.active_doc().and_then(|d| d.path.clone()) {
            cx.reveal_path(&p);
        }
    }

    fn update_title(&mut self, window: &mut Window) {
        let title = match self.tabs.get(self.active) {
            Some(TabItem::Doc(d)) => {
                let dirty = if d.dirty { "● " } else { "" };
                match &d.path {
                    Some(p) => format!(
                        "{dirty}{}{} — {} — NotePad Pro",
                        np_core::detect_environment(p)
                            .map(|e| format!("[{}] ", e.badge()))
                            .unwrap_or_default(),
                        d.file_name(),
                        p.parent().map(np_core::display_path).unwrap_or_default()
                    ),
                    None => format!("{dirty}Untitled — NotePad Pro"),
                }
            }
            Some(TabItem::Compare(c)) => format!("Compare {} — NotePad Pro", c.file_name),
            Some(TabItem::Log(l)) => format!(
                "{} — {} — NotePad Pro (read-only)",
                l.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                l.path
                    .parent()
                    .map(np_core::display_path)
                    .unwrap_or_default()
            ),
            None => "NotePad Pro".into(),
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }
}

/// Benchmark mode (`NOTEPADPRO_STARTUP_PROBE`): measure, then quit, and
/// leave no trace in recent files or history.
pub(crate) fn probe_mode() -> bool {
    std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some()
}

pub(crate) fn fmt_time(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| ms.to_string())
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_title(window);
        if probe_mode() {
            // First frame with every file's text shown, then "ready" once the
            // health check / keys / folds of structured files are applied.
            static FIRST: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
            static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            let ms = || {
                crate::STARTED
                    .get()
                    .map(|t| t.elapsed().as_secs_f64() * 1000.)
                    .unwrap_or(0.)
            };
            let shown = self.tabs.iter().all(|t| match t {
                TabItem::Doc(d) => d.path.is_none() || d.editor.read(cx).text().len() > 0,
                TabItem::Log(l) => l.file.line_count() > 0 || l.file.is_empty(),
                _ => true,
            });
            if shown {
                FIRST.get_or_init(ms);
            }
            let ready = shown
                && self.tabs.iter().all(|t| match t {
                    TabItem::Doc(d) => d.kind == FileKind::Other || d.report.is_some(),
                    TabItem::Log(l) => l.file.fully_indexed(),
                    _ => true,
                });
            // NOTEPADPRO_PROBE_SEARCH=<regex>: once ready, also time a search
            // in the large-file viewer.
            static SEARCH_AT: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
            let search = std::env::var("NOTEPADPRO_PROBE_SEARCH").ok();
            let log_id = self.active_log().map(|l| l.id);
            if ready && !DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
                println!("startup_ms={:.0}", FIRST.get().copied().unwrap_or(0.));
                println!("ready_ms={:.0}", ms());
                if let (Some(p), Some(id)) = (&search, log_id) {
                    SEARCH_AT.get_or_init(ms);
                    self.probe_log_search(id, p, window, cx);
                } else {
                    window.on_next_frame(|_, cx| cx.quit());
                }
            } else if let Some(start) = SEARCH_AT.get() {
                match self.active_log() {
                    Some(l) if !l.searching => {
                        println!("search_ms={:.0}", ms() - start);
                        println!("search_hits={}", l.hits.len());
                        window.on_next_frame(|_, cx| cx.quit());
                    }
                    _ => window.request_animation_frame(),
                }
            } else if !ready {
                window.request_animation_frame();
            }
        }
        self.sync_wrap(window, cx);
        self.sync_folds(cx);
        self.alert_deletions(window, cx);
        // The go-to bar is transient: clicking elsewhere dismisses it.
        if self.goto.visible && !self.goto.input.focus_handle(cx).is_focused(window) {
            self.goto.visible = false;
        }
        let theme = cx.theme().clone();
        let show_panel = self.settings.panel.filter(|_| self.active_doc().is_some());

        v_flex()
            .id("workspace")
            .size_full()
            .key_context(WORKSPACE)
            .track_focus(&self.focus_handle)
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &NewFile, window, cx| this.new_file(window, cx)))
            .on_action(cx.listener(|this, _: &OpenFile, window, cx| this.prompt_open(window, cx)))
            .on_action(cx.listener(|this, _: &Save, window, cx| {
                if let Some(id) = this.active_doc().map(|d| d.id) {
                    this.save_id(id, false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SaveAs, window, cx| {
                if let Some(id) = this.active_doc().map(|d| d.id) {
                    this.save_id(id, true, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SaveAll, window, cx| {
                let ids: Vec<u64> = this
                    .tabs
                    .iter()
                    .filter_map(|t| match t {
                        TabItem::Doc(d) if d.dirty => Some(d.id),
                        _ => None,
                    })
                    .collect();
                for id in ids {
                    this.save_id(id, false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(id) = this.tabs.get(this.active).map(TabItem::id) {
                    this.close_tab_id(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                let n = this.tabs.len().max(1);
                this.activate((this.active + 1) % n, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                let n = this.tabs.len().max(1);
                this.activate((this.active + n - 1) % n, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                if let Some(p) = this.closed.pop() {
                    this.open_path(p, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &FindReplace, window, cx| this.open_find(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FindNext, window, cx| this.find_step(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FindPrev, window, cx| this.find_step(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| this.close_find(window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseGoTo, window, cx| this.close_goto(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FormatDocument, window, cx| {
                this.format_active(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &MinifyDocument, window, cx| {
                this.format_active(true, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToLine, window, cx| this.open_goto(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleWordWrap, window, cx| {
                let now = this.settings.effective_wrap(this.auto_wrap(window, cx));
                this.set_wrap(Some(!now), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(
                cx.listener(|this, _: &ShowHealth, _, cx| this.toggle_panel(Panel::Health, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowKeys, _, cx| this.toggle_panel(Panel::Keys, cx)))
            .on_action(
                cx.listener(|this, _: &ShowHistory, _, cx| this.toggle_panel(Panel::History, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowIis, _, cx| this.toggle_panel(Panel::Iis, cx)))
            .on_action(
                cx.listener(|this, _: &ShowChanges, _, cx| this.toggle_panel(Panel::Changes, cx)),
            )
            .on_action(
                cx.listener(|this, _: &TrackFolder, window, cx| {
                    this.track_folder_dialog(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &HidePanel, _, cx| this.set_panel(None, cx)))
            .on_action(cx.listener(|this, _: &TakeSnapshot, window, cx| {
                this.set_panel(Some(Panel::History), cx);
                this.snapshot_label.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &CompareWithFile, window, cx| {
                this.compare_with_file(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CompareWithSaved, window, cx| {
                this.compare_with_saved(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CompareWithTab, window, cx| {
                this.compare_with_tab_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyPath, window, cx| this.copy_path(window, cx)))
            .on_action(cx.listener(|this, _: &RevealInFolder, _, cx| this.reveal(cx)))
            .on_action(cx.listener(|this, _: &ToggleTheme, _, cx| {
                // Flip between the default light and dark themes.
                let dark = cx.theme().mode.is_dark();
                let name = if dark {
                    crate::theme::DEFAULT_LIGHT
                } else {
                    crate::theme::DEFAULT_DARK
                };
                this.set_theme(Some(name.to_string()), cx);
            }))
            .on_action(cx.listener(|this, _: &Quit, window, cx| {
                if this.confirm_quit(window, cx) {
                    cx.quit();
                }
            }))
            // Resizable sidebar and side panel (widths are remembered).
            .on_drag_move(cx.listener(
                |this, e: &DragMoveEvent<crate::extras::ResizeSidebar>, _, cx| {
                    let w = e
                        .event
                        .position
                        .x
                        .as_f32()
                        .clamp(crate::extras::MIN_SIDE, crate::extras::MAX_SIDE);
                    if (w - this.settings.sidebar_width).abs() >= 1. {
                        this.settings.sidebar_width = w;
                        this.settings_dirty = true;
                        cx.notify();
                    }
                },
            ))
            .on_drag_move(cx.listener(
                |this, e: &DragMoveEvent<crate::extras::ResizePanel>, window, cx| {
                    let w = (window.viewport_size().width - e.event.position.x)
                        .as_f32()
                        .clamp(
                            crate::extras::MIN_SIDE + 100.,
                            crate::extras::MAX_SIDE + 160.,
                        );
                    if (w - this.settings.panel_width).abs() >= 1. {
                        this.settings.panel_width = w;
                        this.settings_dirty = true;
                        cx.notify();
                    }
                },
            ))
            .on_action(
                cx.listener(|this, _: &OpenFolder, window, cx| this.open_folder_dialog(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FoldAll, _, cx| this.fold(true, cx)))
            .on_action(cx.listener(|this, _: &UnfoldAll, _, cx| this.fold(false, cx)))
            .on_action(
                cx.listener(|this, _: &ExpandNode, window, cx| this.reshape_node(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &CollapseNode, window, cx| {
                this.reshape_node(false, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ChooseTheme, window, cx| this.theme_dialog(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(1., cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(-1., cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom(0., cx)))
            .on_action(cx.listener(|this, _: &AddToExplorer, window, cx| {
                this.windows_explorer_integration(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RemoveFromExplorer, window, cx| {
                this.windows_explorer_integration(true, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &DefaultApps, window, cx| this.open_default_apps(window, cx)),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                for p in paths.paths() {
                    this.open_path(p.clone(), window, cx);
                }
            }))
            .child(
                // Sidebar takes the full left column; tabs, path bar and
                // editor share the right one.
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.settings.sidebar, |el| {
                        el.child(self.render_sidebar(cx))
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_tabs(cx))
                            .children(self.render_path_bar(cx))
                            .children(self.render_conflict_banner(cx))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            .child(self.render_main(window, cx))
                                            .children(self.render_find_bar(cx))
                                            .children(self.render_welcome(cx))
                                            .children(self.render_goto_bar(cx)),
                                    )
                                    .children(
                                        show_panel.map(|p| {
                                            crate::panels::render_panel(self, p, window, cx)
                                        }),
                                    ),
                            ),
                    ),
            )
            .child(self.render_status(cx))
    }
}
