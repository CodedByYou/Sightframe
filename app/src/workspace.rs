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
    /// IIS pools and sites (one at most).
    Iis(crate::iis_ui::IisView),
    /// Find in Folder (one at most).
    Search(crate::folder_search::SearchView),
    /// One IIS site, in its own tab: a view of the IIS tab's data.
    IisSite { id: u64, site: String },
    /// Windows services (one at most).
    Services(crate::services_ui::ServicesView),
}

impl TabItem {
    pub fn id(&self) -> u64 {
        match self {
            TabItem::Doc(d) => d.id,
            TabItem::Compare(c) => c.id,
            TabItem::Log(l) => l.id,
            TabItem::Iis(v) => v.id,
            TabItem::Search(v) => v.id,
            TabItem::IisSite { id, .. } => *id,
            TabItem::Services(v) => v.id,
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
    /// The first block of a block compare, once picked.
    pub(crate) compare_block: Option<compare::PickedBlock>,
    /// Pending hand-back of freed memory after closing tabs (`schedule_memory_release`).
    release_task: Task<()>,
    pub(crate) settings: Settings,
    /// This machine has IIS (or the IIS demo is on): offer the IIS tab.
    pub(crate) iis_available: bool,
    pub(crate) find: FindBar,
    pub(crate) goto: GoToBar,
    pub(crate) keys_filter: Entity<InputState>,
    pub(crate) keys_effective: bool,
    pub(crate) layers: Option<LayersView>,
    /// Keys panel → "Across files": where values come from (`sources_ui`).
    pub(crate) sources_view: Option<crate::sources_ui::SourcesView>,
    pub(crate) keys_sources: bool,
    /// Environment chosen per layered set (keyed by base file path).
    layer_choice: HashMap<PathBuf, Option<String>>,
    pub(crate) snapshot_label: Entity<InputState>,
    pub(crate) iis_account: Entity<InputState>,
    pub(crate) ignore_keys_input: Entity<InputState>,
    pub(crate) ignore_lines_input: Entity<InputState>,
    pub(crate) history: Option<Store>,
    /// Versions History could not take because another window held it the
    /// whole time: tried again on the next ticks instead of being lost.
    history_retry: std::cell::RefCell<std::collections::VecDeque<PendingSnapshot>>,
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
    pub(crate) window_title: String,
    /// The problem under the mouse in the editor (its message, severity,
    /// and where the pointer is), shown as a card next to it.
    /// The Services tab's last failed action (shown as a banner there).
    pub(crate) services_error: Option<String>,
    pub(crate) services_available: bool,
    pub(crate) hover_issue: Option<(SharedString, gpui_kit::component::highlighter::DiagnosticSeverity, Point<Pixels>)>,
    /// The connection string whose line the pointer is on (its key path):
    /// its gear shows (`chrome::render_main`).
    pub(crate) hover_conn: Option<String>,
    /// The Tree panel's open containers and scroll (`tree_ui`).
    pub(crate) tree: crate::tree_ui::TreeState,
    /// The Markdown preview takes the whole editor area (`md_preview`).
    pub(crate) preview_full: bool,
    /// Where the open tab's view (editor and panel) was last drawn, in
    /// window points: what Copy View as Image copies.
    view_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Set while Copy View as Image draws the view: panels hide secrets.
    capture_mask: bool,
    /// Hot exit: the open tabs and their unsaved text, kept on disk.
    pub(crate) session: crate::session::State,
    /// The menus drawn in our own title bar (`crate::custom_titlebar`).
    pub(crate) menu_bar: Option<Entity<gpui_kit::component::menu::AppMenuBar>>,
    issue_cursor: usize,
    pub(crate) settings_dirty: bool,
    _subscriptions: Vec<Subscription>,
    _watcher: Task<()>,
    _os_opens: Task<()>,
}

impl Workspace {
    pub fn new(window: &mut Window, requests: crate::OpenRequests, cx: &mut Context<Self>) -> Self {
        let mut settings = Settings::load();
        // The IIS check panel moved into the IIS tab (under each application):
        // a remembered open one is not shown again.
        if settings.panel == Some(Panel::Iis) {
            settings.panel = None;
        }
        // Hidden typing glow; the probe can show it without the setting.
        cx.set_global(gpui_base::input::TypingGlow(
            settings.typing_glow || std::env::var_os("NOTEPADPRO_PROBE_GLOW").is_some(),
        ));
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
            let mut tick: u32 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                tick = tick.wrapping_add(1);
                // Tracked folder: notice added/changed/deleted files, wherever
                // the change came from. Folder scans walk up to thousands of
                // files: in the background (another app in front) every 9 s.
                // Followed logs keep the fast pace.
                let _ = this.update_in(cx, |this, window, cx| {
                    if in_front(window) || tick.is_multiple_of(6) {
                        this.refresh_track_status(cx);
                        this.refresh_folders(cx);
                    }
                    this.log_tick(cx);
                    if std::mem::take(&mut this.settings_dirty) {
                        this.settings.save();
                    }
                    this.session_tick(cx);
                    this.retry_snapshots();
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
            compare_block: None,
            closed: Vec::new(),
            release_task: Task::ready(()),
            settings,
            iis_available: crate::iis_ui::iis_available(),
            find,
            goto: GoToBar {
                visible: false,
                input: goto_input,
                origin: None,
            },
            keys_filter,
            keys_effective: true,
            layers: None,
            sources_view: None,
            keys_sources: false,
            layer_choice: HashMap::new(),
            snapshot_label,
            iis_account,
            ignore_keys_input,
            ignore_lines_input,
            history: Store::open_default().ok(),
            history_retry: Default::default(),
            history_list: Vec::new(),
            iis: None,
            track: None,
            track_store: np_track::Tracker::default_store(),
            track_inputs,
            window_title: String::new(),
            hover_issue: None,
            hover_conn: None,
            tree: Default::default(),
            preview_full: false,
            view_bounds: Default::default(),
            capture_mask: false,
            session: crate::session::State::new(),
            services_error: None,
            services_available: crate::services_ui::services_available(),
            menu_bar: crate::custom_titlebar()
                .then(|| gpui_kit::component::menu::AppMenuBar::new(cx)),
            issue_cursor: 0,
            settings_dirty: false,
            _subscriptions: subs,
            _watcher: watcher,
            _os_opens: os_opens,
        };
        this.restore_folders(cx);
        // NOTEPADPRO_PROBE_THEME: a theme for this probe run (never saved).
        if probe_mode()
            && let Ok(t) = std::env::var("NOTEPADPRO_PROBE_THEME")
        {
            this.settings.theme = Some(t);
        }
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

    pub(crate) fn doc_mut(&mut self, id: u64) -> Option<&mut Document> {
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
        _cx: &mut App,
    ) {
        // On the next frame: files opened at startup are opened while the window is
        // still being built, before its notification layer exists (pushing then
        // panicked, e.g. for a file with mixed line endings on the command line).
        let note = Notification::error(msg);
        window.on_next_frame(move |window, cx| window.push_notification(note, cx));
        window.refresh();
    }

    pub(crate) fn notify_info(
        &self,
        msg: impl Into<SharedString>,
        window: &mut Window,
        _cx: &mut App,
    ) {
        // On the next frame: files opened at startup are opened while the window is
        // still being built, before its notification layer exists (pushing then
        // panicked, e.g. for a file with mixed line endings on the command line).
        let note = Notification::info(msg);
        window.on_next_frame(move |window, cx| window.push_notification(note, cx));
        window.refresh();
    }

    /// Keep `bytes` as a version of `path` in History. `true` when History
    /// has it (stored now, or the same as its latest); `false` when History
    /// is off (probe runs) or could not store it.
    pub(crate) fn snapshot(&self, path: &Path, bytes: &[u8], reason: Reason, label: Option<String>) -> bool {
        if probe_mode() {
            return false;
        }
        let Some(store) = &self.history else {
            return false;
        };
        match store.snapshot(path, bytes, reason, label.clone()) {
            Ok(_) => true,
            Err(e) if history_busy(&e) => {
                let mut retry = self.history_retry.borrow_mut();
                retry.push_back(PendingSnapshot { path: path.to_path_buf(), bytes: bytes.to_vec(), reason, label });
                // Bounded: the oldest go first if another window holds History for long.
                while retry.len() > RETRY_MAX
                    || retry.iter().map(|p| p.bytes.len()).sum::<usize>() > RETRY_MAX_BYTES && retry.len() > 1
                {
                    retry.pop_front();
                }
                false
            }
            Err(_) => false,
        }
    }

    /// Store the versions that found History busy, oldest first; those still
    /// refused wait for the next tick.
    fn retry_snapshots(&self) {
        let Some(store) = &self.history else {
            return;
        };
        let mut retry = self.history_retry.borrow_mut();
        while let Some(p) = retry.front() {
            match store.snapshot(&p.path, &p.bytes, p.reason, p.label.clone()) {
                Err(e) if history_busy(&e) => break,
                _ => {
                    retry.pop_front();
                }
            }
        }
    }

    /// Text of a file: from its open tab (unsaved edits included) or disk.
    pub(crate) fn text_of(&self, path: &Path, cx: &App) -> String {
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
        self.open_path_as(path, false, window, cx)
    }

    /// `in_editor`: load into the editor even if the file is big enough for
    /// the large-file viewer ("Edit in editor").
    pub(crate) fn open_path_as(
        &mut self,
        path: PathBuf,
        in_editor: bool,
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
            .filter(|_| !in_editor)
        {
            self.activate(ix, window, cx);
            return Some(self.tabs[ix].id());
        }
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if !in_editor
            && crate::logview::should_open_as_large(&path, len)
            && self.doc_by_path(&path).is_none()
        {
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
                self.adopt_interrupted_saves(&path, window, cx);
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
                    // Named: it may show while another tab is in front.
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.notify_info(
                        format!("{name} mixes line endings. Saving normalises them to the one shown in its status bar."),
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

    pub(crate) fn add_doc(&mut self, mut doc: Document, window: &mut Window, cx: &mut Context<Self>) {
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
        self.hover_issue = None;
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
        self.refresh_sources(cx);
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
        let was_iis = matches!(self.tabs[ix], TabItem::Iis(_));
        self.tabs.remove(ix);
        // Site tabs show the IIS tab's data: they go with it.
        if was_iis {
            self.tabs.retain(|t| !matches!(t, TabItem::IisSite { .. }));
        }
        self.schedule_memory_release(cx);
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
        self.session_touch(id);
        if let Some(doc) = self.doc_mut(id) {
            doc.recompute_dirty(cx);
            // Line numbers may have moved: our fold ranges are stale until
            // the next analysis. The editor shifts the copy it has (ranges
            // around the edit stretch with it), so the arrows stay meanwhile.
            doc.folds.clear();
            if let Some(shared) = &doc.lazy_json {
                shared.borrow_mut().clear();
            }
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
            let Ok(Some((kind, text, rope, path, keys, outline_src))) = this.update(cx, |this, cx| {
                // The key list (a string per setting) only while the Keys
                // panel shows it.
                let panel_open = !crate::opts::on(crate::opts::LAZY_KEYS)
                    || this.settings.panel == Some(Panel::Keys);
                this.doc(id).map(|d| {
                    let keys =
                        panel_open || d.editor.read(cx).text().len() < document::LAZY_KEYS_BYTES;
                    // JSON streams from the rope (a clone shares its nodes);
                    // other kinds get a copy of the text.
                    let stream = matches!(d.kind, FileKind::Json | FileKind::Yaml)
                        && crate::opts::on(crate::opts::STREAM);
                    let rope = stream.then(|| d.editor.read(cx).text().clone());
                    let text = (d.kind != FileKind::Other && !stream).then(|| d.text(cx));
                    // The path bar's outline: JSON and XML, not too large.
                    let outline_src = (matches!(d.kind, FileKind::Json | FileKind::Xml)
                        && (this.settings.path_bar_keys || this.settings.panel == Some(Panel::Tree))
                        && d.editor.read(cx).text().len() <= document::OUTLINE_MAX_BYTES)
                        .then(|| text.clone().unwrap_or_else(|| d.text(cx)));
                    (d.kind, text, rope, d.path.clone(), keys, outline_src)
                })
            }) else {
                return;
            };
            let (report, entries, folds) = match (text, rope) {
                (_, Some(rope)) => {
                    cx.background_spawn(async move {
                        if kind == FileKind::Yaml {
                            document::analyze_yaml_rope(&rope, keys)
                        } else {
                            document::analyze_json_rope(&rope, path.as_deref(), keys)
                        }
                    })
                    .await
                }
                (Some(text), None) => {
                    cx.background_spawn(async move {
                        let (r, e) = document::analyze(kind, &text, path.as_deref(), keys);
                        (r, e, document::fold_ranges(kind, &text))
                    })
                    .await
                }
                (None, None) => (None, Vec::new(), Vec::new()),
            };
            let outline = match outline_src {
                Some(src) => cx.background_spawn(async move { document::outline(kind, &src) }).await,
                None => None,
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(doc) = this.doc_mut(id) {
                    doc.report = report;
                    doc.conn_strings = std::rc::Rc::new(
                        entries
                            .iter()
                            .filter(|e| np_formats::connstr::looks_like(&e.path, &e.value))
                            .map(|e| (e.path.clone(), e.span.clone(), e.line))
                            .collect(),
                    );
                    doc.entries = entries;
                    doc.keys = if keys {
                        document::Keys::Built
                    } else {
                        document::Keys::Off
                    };
                    doc.analyzed += 1;
                    // A text that does not parse (mid-edit) keeps the last
                    // outline, so the path bar does not flicker while typing.
                    if outline.is_some() || !matches!(kind, FileKind::Json | FileKind::Xml) {
                        doc.outline = outline;
                    }
                    if probe_mode() {
                        // Deferred: the rest of this update runs first.
                        cx.spawn(async move |this, cx| {
                            let _ = this.update(cx, |this, cx| this.probe_analysis_done(id, cx));
                        })
                        .detach();
                    }
                    doc.apply_diagnostics(cx);
                    // Our own fold ranges: braces *and* brackets for JSON,
                    // elements for XML, indentation for YAML. Applied (and
                    // re-applied after the highlighter) by `sync_folds`.
                    if let Some(shared) = &doc.lazy_json {
                        *shared.borrow_mut() = folds
                            .iter()
                            .map(|&(a, b)| gpui_kit::component::input::FoldRange::new(a, b))
                            .collect();
                    }
                    doc.folds = folds;
                    doc.folds_applied = false;
                }
                this.refresh_compares_for(id, cx);
                this.refresh_layers(cx);
                this.refresh_sources(cx);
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
        doc.disk_mixed = loaded.mixed_line_endings;
        doc.lossy = loaded.lossy;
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
                let (text, lossy) = np_core::decode_as_checked(&bytes, encoding);
                doc.lossy = lossy;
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
            // For a mixed file this is a change: saving unifies them (`disk_mixed`).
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
                        // Overwriting a file chosen in the dialog is what the user asked
                        // for: no "changed since you opened it" question.
                        let checks = SaveChecks { disk: false, ..SaveChecks::ALL };
                        this.write_doc_checked(id, &path, checks, window, cx);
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
        self.write_doc_checked(id, path, SaveChecks::ALL, window, cx)
    }

    /// Save, first asking when that would overwrite a version someone else
    /// wrote since the tab last read the file, or replace invalid bytes with
    /// U+FFFD. Returns true when written now (false when it asked, or failed).
    fn write_doc_checked(
        &mut self,
        id: u64,
        path: &Path,
        checks: SaveChecks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(doc) = self.doc(id) else {
            return false;
        };
        let name = doc.file_name();
        let same_file = doc.path.as_deref() == Some(path);
        let disk = np_core::disk_stamp(path);
        // Nothing to write: the same bytes are on disk. Also keeps an untouched
        // file with mixed line endings exactly as it is.
        if same_file && !doc.dirty && !doc.conflict_on_disk && disk.is_some() && disk == doc.stamp {
            return true;
        }
        // Changed on disk since this tab read it (the watcher may not have
        // noticed yet, or the banner is still open).
        let changed = same_file
            && (doc.conflict_on_disk || (disk.is_some() && doc.stamp.is_some() && disk != doc.stamp));
        let question = if checks.disk && changed {
            Some((
                SaveChecks { disk: false, ..checks },
                format!("{name} was changed by another program since you opened it."),
                "Saving replaces that version. It stays in History.",
                "Overwrite",
            ))
        } else if checks.lossy && doc.lossy {
            Some((
                SaveChecks { lossy: false, ..checks },
                format!("{name} has bytes that are not valid {}.", doc.encoding.label()),
                "They are shown as \u{FFFD} and saving writes \u{FFFD} in their place. Reopen with another encoding (status bar) to keep them.",
                "Save Anyway",
            ))
        } else {
            None
        };
        if let Some((next, message, detail, yes)) = question {
            let answer = window.prompt(PromptLevel::Warning, &message, Some(detail), &[yes, "Cancel"], cx);
            let path = path.to_path_buf();
            cx.spawn_in(window, async move |this, cx| {
                if answer.await == Ok(0) {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.write_doc_checked(id, &path, next, window, cx);
                    });
                }
            })
            .detach();
            return false;
        }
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
                doc.disk_mixed = false;
                doc.lossy = false;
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

    /// A save of `path` that was cut short (crash, kill, power loss) may have
    /// left the version being saved beside it. Move it into History, labelled,
    /// and say so; the file itself is whole either way.
    fn adopt_interrupted_saves(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if probe_mode() {
            return;
        }
        // Skip files written in the last 10 s: another window may be saving.
        let stray = np_core::interrupted_saves(path, Duration::from_secs(10));
        if stray.is_empty() {
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut kept = 0;
        for p in &stray {
            let stored = match (&self.history, std::fs::read(p)) {
                (Some(store), Ok(bytes)) => store
                    .snapshot(path, &bytes, Reason::Manual, Some("Interrupted save".into()))
                    .is_ok(),
                _ => false,
            };
            if stored && std::fs::remove_file(p).is_ok() {
                kept += 1;
            }
        }
        if kept == stray.len() {
            self.reload_history_list();
            self.notify_info(
                format!("A save of {name} was interrupted earlier. The version it was writing is in History (\"Interrupted save\")."),
                window,
                cx,
            );
        } else {
            self.notify_error(
                format!(
                    "A save of {name} was interrupted earlier and left {} beside it. It may hold unsaved edits.",
                    stray.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
                ),
                window,
                cx,
            );
        }
    }

    pub(crate) fn confirm_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Hot exit: with every tab and its unsaved text on disk, quitting
        // loses nothing, so it does not ask. Without the session (another
        // window owns it, or it could not be written) it asks as before.
        if self.session_flush(cx) {
            return true;
        }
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

    /// Large file: turn syntax colouring on after all (language menu).
    pub(crate) fn enable_highlighting(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        doc.highlight_off = false;
        doc.refresh_kind(cx);
        cx.notify();
    }

    /// Recreate editors whose language moved away from lazily coloured JSON
    /// (see `Document::rebuild_editor`). Text, cursor and dirty state are
    /// kept; that tab's undo history starts afresh.
    fn rebuild_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending: Vec<(u64, &'static str)> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) => d.rebuild_editor.map(|l| (d.id, l)),
                _ => None,
            })
            .collect();
        for (id, lang) in pending {
            let Some(doc) = self.doc_mut(id) else {
                continue;
            };
            let text = doc.text(cx);
            let cursor = doc.editor.read(cx).cursor_position();
            let editor = document::make_editor(text, lang, window, cx);
            let doc = self.doc_mut(id).expect("doc");
            doc.editor = editor.clone();
            doc.lazy_json = None;
            doc.rebuild_editor = None;
            doc.soft_wrap = false;
            doc._subscription =
                Some(
                    cx.subscribe_in(&editor, window, move |this, _, ev: &InputEvent, _, cx| {
                        if let InputEvent::Change = ev {
                            this.on_doc_changed(id, cx);
                        }
                    }),
                );
            if let Some(doc) = self.doc(id) {
                doc.apply_diagnostics(cx);
                find::move_cursor_quietly(&doc.editor, cursor, window, cx);
            }
        }
    }

    /// Build the active file's key list when the Keys panel shows it
    /// (runs every frame; cheap unless there is work to start).
    fn sync_keys(&mut self, cx: &mut Context<Self>) {
        if self.settings.panel != Some(Panel::Keys) {
            // Panel closed: big files drop their key list right away.
            if !crate::opts::on(crate::opts::LAZY_KEYS) {
                return;
            }
            for t in self.tabs.iter_mut() {
                if let TabItem::Doc(d) = t
                    && d.keys == document::Keys::Built
                    && d.editor.read(cx).text().len() >= document::LAZY_KEYS_BYTES
                {
                    d.entries = Vec::new();
                    d.keys = document::Keys::Off;
                }
            }
            return;
        }
        let Some(doc) = self.active_doc_mut() else {
            return;
        };
        if doc.kind == FileKind::Other || doc.keys != document::Keys::Off {
            return;
        }
        doc.keys = document::Keys::Pending;
        let id = doc.id;
        self.schedule_analyze(id, false, cx);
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

    /// In Read-Only Mode, say so and refuse: for every action that starts,
    /// stops, changes or deploys anything on the server.
    pub(crate) fn read_only_refuses(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.settings.read_only {
            self.notify_info("Read-Only Mode is on (View menu): nothing on the server is changed from Sightframe.", window, cx);
        }
        self.settings.read_only
    }

    pub(crate) fn side_of(&self, id: u64, cx: &App) -> Option<Side> {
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
            // No file tab (e.g. the IIS tab): keep the last result.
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
        // Closing the preview stops the diagram worker and drops its images.
        if self.settings.panel == Some(Panel::Preview) && panel != Some(Panel::Preview) {
            crate::mermaid::release();
        }
        if self.settings.panel == Some(Panel::Tree) && panel != Some(Panel::Tree) {
            self.tree.release();
            // The outlines were kept for the tree only: drop them too.
            if !self.settings.path_bar_keys {
                for t in &mut self.tabs {
                    if let TabItem::Doc(d) = t {
                        d.outline = None;
                    }
                }
            }
        }
        self.settings.panel = panel;
        self.settings.save();
        match panel {
            Some(Panel::History) => self.reload_history_list(),
            Some(Panel::Iis) => self.run_iis_check(None, cx),
            Some(Panel::Keys) => {
                self.refresh_layers(cx);
                self.refresh_sources(cx);
            }
            Some(Panel::Changes) => {
                self.sync_tracker(cx);
                self.refresh_track_status(cx);
            }
            // The tree needs the outline (kept only with the path bar's keys on).
            Some(Panel::Tree) => {
                if let Some(id) = self.active_doc().filter(|d| d.outline.is_none()).map(|d| d.id) {
                    self.schedule_analyze(id, false, cx);
                }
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

    /// Put our fold ranges on the active editor after each analysis, and
    /// again if a highlighter change replaced them with its own.
    fn sync_folds(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        if doc.folds.is_empty() {
            return;
        }
        // Cheap check (runs every frame): count and both ends.
        let same = doc.folds_applied && {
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
                .update(cx, |s, cx| s.set_external_fold_candidates(ranges, cx));
        }
        if let Some(doc) = self.active_doc_mut() {
            doc.folds_applied = true;
        }
    }

    fn sync_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self.settings.effective_wrap(self.auto_wrap(window, cx))
            || (probe_mode() && std::env::var_os("NOTEPADPRO_PROBE_WRAP").is_some());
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

    /// Copy View as Image: the open tab's view (editor and panel, without
    /// the tabs, sidebar or status bar) to the clipboard as a picture.
    /// Panels hide their secrets for it and the editor's secret values are
    /// blanked out of the picture; the Markdown preview cannot be, so with a
    /// secret in the file it asks first.
    pub(crate) fn copy_view_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let secret = self.settings.panel == Some(Panel::Preview)
            && self.active_doc().is_some_and(|d| !crate::capture::secret_ranges(&d.text(cx)).is_empty())
            // Probe runs cannot answer a sheet.
            && !(probe_mode() && std::env::var_os("NOTEPADPRO_PROBE_CAPTURE_ANYWAY").is_some());
        if !secret {
            self.capture_view(Duration::from_millis(450), window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "This file has a password or key in it.",
            Some("The editor's secrets are blanked out of the picture, but the preview shows them as written."),
            &["Copy Anyway", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |this, window, cx| this.capture_view(Duration::from_millis(600), window, cx));
            }
        })
        .detach();
    }

    /// After `wait` (menus, the command box and dialogs closing; panels
    /// redrawn with their secrets hidden), the view's pixels.
    fn capture_view(&mut self, wait: Duration, window: &mut Window, cx: &mut Context<Self>) {
        // Panels hide secrets for the picture (never saved as the setting).
        self.capture_mask = true;
        cx.notify();
        window.refresh();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let bounds = this.view_bounds.get();
                let blank = this.secret_rects(window, cx);
                let bar = {
                    let (bg, fg) = (cx.theme().background.to_rgb(), cx.theme().muted_foreground.to_rgb());
                    let mix = |a: f32, b: f32| ((a * 0.65 + b * 0.35) * 255.0).round() as u8;
                    [mix(bg.r, fg.r), mix(bg.g, fg.g), mix(bg.b, fg.b)]
                };
                let scale = window.scale_factor();
                let got = crate::capture::window(window).and_then(|shot| crate::capture::crop(&shot, bounds, scale)).map(|mut shot| {
                    crate::capture::redact(&mut shot, bounds.origin, &blank, scale, bar);
                    shot
                });
                this.capture_mask = false;
                cx.notify();
                match got.and_then(|shot| this.picture_to_clipboard(&shot, cx).map(|()| shot)) {
                    Ok(shot) => {
                        this.notify_info(format!("Copied the view as an image ({} × {}).", shot.width, shot.height), window, cx)
                    }
                    Err(e) => {
                        println!("capture_error={e}");
                        this.notify_info(format!("The view could not be copied: {e}."), window, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Where the editor shows a secret value now (window points, one per
    /// screen row), clipped to the editor's visible area.
    fn secret_rects(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Bounds<Pixels>> {
        let Some(doc) = self.active_doc() else { return Vec::new() };
        if self.settings.panel == Some(Panel::Preview) && self.preview_full {
            return Vec::new(); // the editor is hidden
        }
        let text = doc.text(cx);
        let ranges = crate::capture::secret_ranges(&text);
        if ranges.is_empty() {
            return Vec::new();
        }
        doc.editor.update(cx, |s, cx| {
            let view = s.input_bounds();
            let mut rows: Vec<Bounds<Pixels>> = Vec::new();
            for r in ranges {
                // Character by character: a long value may wrap over rows.
                for (i, ch) in text[r.clone()].char_indices() {
                    let at = r.start + i;
                    let Some(b) = s.range_bounds(at..at + ch.len_utf8(), window, cx) else { continue };
                    match rows.last_mut() {
                        Some(last) if last.origin.y == b.origin.y && b.origin.x >= last.origin.x => {
                            last.size.width = (b.origin.x + b.size.width - last.origin.x).max(last.size.width);
                        }
                        _ => rows.push(b),
                    }
                }
            }
            rows.into_iter().filter_map(|b| {
                let c = b.intersect(&view);
                (c.size.width > px(0.) && c.size.height > px(0.)).then_some(c)
            }).collect()
        })
    }

    /// A picture to the clipboard; probe runs print its size (and with
    /// `NOTEPADPRO_PROBE_CAPTURE_OUT` save it) instead.
    pub(crate) fn picture_to_clipboard(&self, shot: &crate::capture::Shot, cx: &mut App) -> Result<(), String> {
        if std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_none() {
            return crate::capture::to_clipboard(shot, cx);
        }
        let png = crate::capture::png(shot)?;
        println!("capture={}x{} png_bytes={} dib_bytes={}", shot.width, shot.height, png.len(), crate::capture::dib(shot).len());
        if let Some(out) = std::env::var_os("NOTEPADPRO_PROBE_CAPTURE_OUT") {
            let _ = std::fs::write(out, &png);
        }
        Ok(())
    }

    /// Whether panels hide secret values now: the setting, or a picture
    /// being taken.
    pub(crate) fn masking(&self) -> bool {
        self.settings.mask_secrets || self.capture_mask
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
        // Short like VS Code: the file name and the folder that tells it
        // apart from other open files with the same name (or just its own
        // folder); the full path is in the path bar.
        let folder = |path: &Path| -> String {
            let labels = np_core::tab_labels(&self.doc_paths());
            self.tabs
                .get(self.active)
                .and_then(|_| labels.get(self.active))
                .map(|(_, f)| f.clone())
                .filter(|f| !f.is_empty())
                .or_else(|| {
                    path.parent()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_default()
        };
        let name_of = |path: &Path| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let title = match self.tabs.get(self.active) {
            Some(TabItem::Doc(d)) => {
                let dirty = if d.dirty { "● " } else { "" };
                match &d.path {
                    // The environment shows as its coloured dot (tabs, sidebar,
                    // path bar, title bar), not as a tag in the title.
                    Some(p) => format!("{dirty}{} — {} — Sightframe", name_of(p), folder(p)),
                    None => format!("{dirty}Untitled — Sightframe"),
                }
            }
            Some(TabItem::Compare(c)) => format!("Compare {} — Sightframe", c.file_name),
            Some(TabItem::Iis(_)) => "IIS — Sightframe".to_string(),
            Some(TabItem::IisSite { site, .. }) => format!("{} — IIS — Sightframe", self.site_title(site)),
            Some(TabItem::Services(_)) => "Services — Sightframe".to_string(),
            Some(TabItem::Search(_)) => "Find in Folder — Sightframe".to_string(),
            Some(TabItem::Log(l)) => format!(
                "{} — {} (read-only) — Sightframe",
                name_of(&l.path),
                folder(&l.path)
            ),
            None => "Sightframe".into(),
        };
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }
}

/// Probe: when the timed edit was made, and the analysis count before it.
pub(crate) static PROBE_EDIT_AT: std::sync::OnceLock<(f64, u64)> = std::sync::OnceLock::new();
/// Probe: when the timed search started.
pub(crate) static PROBE_SEARCH_AT: std::sync::OnceLock<f64> = std::sync::OnceLock::new();

/// Milliseconds since the process started.
pub(crate) fn probe_ms() -> f64 {
    crate::STARTED
        .get()
        .map(|t| t.elapsed().as_secs_f64() * 1000.)
        .unwrap_or(0.)
}

/// Probe: type `left` more characters into `editor`, one per frame, then
/// print the average time per keystroke (`NOTEPADPRO_PROBE_TYPE=N`).
fn probe_type(
    editor: Entity<gpui_kit::component::input::EditorState>,
    left: usize,
    total: usize,
    start: std::time::Instant,
    window: &mut Window,
    cx: &mut App,
) {
    if left == 0 {
        let ms = start.elapsed().as_secs_f64() * 1000.;
        println!("type_ms_per_key={:.1}", ms / total as f64);
        return;
    }
    let key = std::time::Instant::now();
    editor.update(cx, |s, cx| s.replace("x".to_string(), window, cx));
    window.on_next_frame(move |window, cx| {
        if total - left < 5 {
            println!(
                "key{}_ms={:.1}",
                total - left + 1,
                key.elapsed().as_secs_f64() * 1000.
            );
        }
        window.refresh();
        probe_type(editor, left - 1, total, start, window, cx);
    });
}

impl Workspace {
    /// Probe: an analysis finished. Ends a timed edit; timed here rather
    /// than on the next frame, which macOS may delay for a background window.
    pub(crate) fn probe_analysis_done(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((start, before)) = PROBE_EDIT_AT.get().copied() else {
            return;
        };
        if self.doc(id).is_some_and(|d| d.analyzed > before && d.dirty) {
            println!("edit_ms={:.0}", probe_ms() - start);
            Self::probe_finish(cx);
        }
    }

    /// Probe: type one character into the active document and time it:
    /// `key_ms` until the frame showing it is drawn (the editor does its
    /// layout and colouring work while drawing; includes waiting for the
    /// display's refresh), `edit_ms` until the health check, folds and keys
    /// are redone (`probe_analysis_done`).
    fn probe_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabItem::Doc(d)) = self.tabs.get(self.active) else {
            return;
        };
        let editor = d.editor.clone();
        PROBE_EDIT_AT.get_or_init(|| (probe_ms(), d.analyzed));
        let t = std::time::Instant::now();
        editor.update(cx, |s, cx| {
            s.set_selected_range(1..1, cx);
            s.replace(" ".to_string(), window, cx);
        });
        window.on_next_frame(move |window, _| {
            window.refresh();
            window.on_next_frame(move |_, _| {
                println!("key_ms={:.1}", t.elapsed().as_secs_f64() * 1000.);
            });
        });
    }

    /// Probe (`NOTEPADPRO_PROBE_SAVE=1`, on a scratch copy): Save with no edits
    /// must not touch the file; then add a line, Save, and compare the bytes on
    /// disk with the text encoded as the file was (encoding, BOM, line endings).
    fn probe_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabItem::Doc(d)) = self.tabs.get(self.active) else {
            return Self::probe_finish(cx);
        };
        let (id, editor) = (d.id, d.editor.clone());
        let Some(path) = d.path.clone() else {
            return Self::probe_finish(cx);
        };
        let before = std::fs::read(&path).ok();
        let stamp = np_core::disk_stamp(&path);
        let ok = self.save_id(id, false, window, cx);
        let untouched = std::fs::read(&path).ok() == before && np_core::disk_stamp(&path) == stamp;
        println!("save_unchanged ok={ok} file_untouched={untouched}");

        editor.update(cx, |s, cx| {
            let end = s.text().len();
            s.set_selected_range(end..end, cx);
            s.replace("\nprobe line".to_string(), window, cx);
        });
        if let Some(d) = self.doc_mut(id) {
            d.recompute_dirty(cx);
        }
        let ok = self.save_id(id, false, window, cx);
        if let Some(d) = self.doc(id) {
            let expected = np_core::encode(&d.text(cx), d.encoding, d.line_ending);
            let on_disk = std::fs::read(&path).unwrap_or_default();
            println!(
                "save_edited ok={ok} bytes_match={} dirty_after={} encoding={} eol={}",
                on_disk == expected,
                d.dirty,
                d.encoding.label(),
                d.line_ending.label()
            );
        }
        Self::probe_finish(cx);
    }

    /// After a tab closes, hand the freed memory back to the system (`platform_memory`).
    /// The editor entity and its text are dropped a moment later, when gpui releases the
    /// entity, hence the delay. Debounced: closing many tabs at once releases once.
    pub(crate) fn schedule_memory_release(&mut self, cx: &mut Context<Self>) {
        self.release_task = cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            // On the UI thread: the allocator returns the pages of the calling thread's
            // heap, and the closed documents were freed there.
            crate::platform_memory::release_free_memory();
        });
    }

    /// Probe (`NOTEPADPRO_PROBE_CYCLES=N`): N times, let the open files settle, print
    /// `open K`, close every tab, let it settle, print `closed K`, and reopen the same
    /// files. Each line is followed by a 2 s pause so a script can read the memory
    /// footprint at that point (`scripts/bench_tabs.py`).
    fn probe_cycles(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        let files: Vec<PathBuf> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) => d.path.clone(),
                TabItem::Log(l) => Some(l.path.clone()),
                _ => None,
            })
            .collect();
        let say = |line: String| {
            use std::io::Write;
            println!("{line}");
            let _ = std::io::stdout().flush();
        };
        cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let wait = |ms: u64| executor.timer(Duration::from_millis(ms));
            // NOTEPADPRO_PROBE_CYCLE_PAUSE_MS: how long to stay at each printed point
            // (long enough for a heap profile, if wanted).
            let pause: u64 = std::env::var("NOTEPADPRO_PROBE_CYCLE_PAUSE_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2500);
            for k in 1..=n {
                wait(3000).await;
                say(format!("open {k}"));
                wait(pause).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let ids: Vec<u64> = this.tabs.iter().map(TabItem::id).collect();
                    for id in ids {
                        this.remove_tab(id, window, cx);
                    }
                    // Reopening the same paths must not hit "reopen closed tab" state.
                    this.closed.clear();
                });
                wait(3000).await;
                let alive = this
                    .update(cx, |_, cx| crate::probe_bidi::live_editors(cx))
                    .unwrap_or(0);
                say(format!("live-editors {alive}"));
                say(format!("closed {k}"));
                wait(pause).await;
                if k < n {
                    let files = files.clone();
                    let _ = this.update_in(cx, |this, window, cx| {
                        for f in files {
                            this.open_path(f, window, cx);
                        }
                    });
                }
            }
            say("holding".into());
            let _ = this.update(cx, |_, cx| cx.quit());
        })
        .detach();
    }

    /// Probe: a large-file search finished.
    pub(crate) fn probe_search_done(&mut self, hits: usize, cx: &mut Context<Self>) {
        if let Some(start) = PROBE_SEARCH_AT.get().copied() {
            println!("search_ms={:.0}", probe_ms() - start);
            println!("search_hits={hits}");
            Self::probe_finish(cx);
        }
    }

    /// Apply a problem's quick fix in the active file: the one with this
    /// message (Health panel), or the one at the cursor (Quick Fix). The file
    /// is checked again first, so the fix fits the text as it is now; one
    /// edit, undone with Undo.
    pub(crate) fn apply_quick_fix(&mut self, message: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        let text = doc.text(cx);
        let cursor = doc.editor.read(cx).cursor();
        let (report, _) = crate::document::analyze(doc.kind, &text, doc.path.as_deref(), false);
        let issue = report.and_then(|r| {
            r.issues.into_iter().filter(|i| i.fix.is_some()).find(|i| match &message {
                Some(m) => &i.message == m,
                None => i.range.start <= cursor && cursor <= i.range.end,
            })
        });
        let Some(fix) = issue.and_then(|i| i.fix) else {
            self.notify_info("No quick fix here.", window, cx);
            return;
        };
        let fixed = fix.apply(&text);
        if let Some(doc) = self.active_doc() {
            crate::find::replace_whole_text(doc, fixed, window, cx);
        }
        self.notify_info(format!("Fixed: {}. Undo with {}.", fix.label, crate::actions::keys("⌘Z")), window, cx);
    }

    /// Probe (`NOTEPADPRO_PROBE_UI=click:318,16|key:up|key:enter`): clicks
    /// (window coordinates) and keys, 300 ms apart, for the title bar and its
    /// menus; then print the theme mode (View ▸ Toggle Light / Dark checks
    /// that a menu action arrives).
    fn probe_ui(spec: String, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        // A step may end in `@ms`: the wait before it (300 ms otherwise).
        // `type:TEXT` types each character (75 ms apart); `wait` does nothing.
        let mut steps: Vec<(String, u64)> = Vec::new();
        for raw in spec.split('|').map(str::trim) {
            let (body, delay) = match raw.rsplit_once('@') {
                Some((b, d)) if d.parse::<u64>().is_ok() => (b, d.parse().unwrap_or(300)),
                _ => (raw, 300),
            };
            match body.strip_prefix("type:") {
                Some(text) => {
                    for (i, ch) in text.chars().enumerate() {
                        steps.push((format!("char:{ch}"), if i == 0 { delay } else { 75 }));
                    }
                }
                None => steps.push((body.to_string(), delay)),
            }
        }
        cx.spawn(async move |this, cx| {
            for (step, delay) in steps {
                cx.background_executor().timer(Duration::from_millis(delay)).await;
                let _ = handle.update(cx, |_, window, cx| {
                    if let Some((x, y)) = step.strip_prefix("click:").and_then(|xy| xy.split_once(',')) {
                        let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) else {
                            return;
                        };
                        let position = point(px(x), px(y));
                        window.dispatch_event(
                            PlatformInput::MouseDown(MouseDownEvent {
                                button: MouseButton::Left,
                                position,
                                modifiers: Modifiers::default(),
                                click_count: 1,
                                first_mouse: false,
                            }),
                            cx,
                        );
                        window.dispatch_event(
                            PlatformInput::MouseUp(MouseUpEvent {
                                button: MouseButton::Left,
                                position,
                                modifiers: Modifiers::default(),
                                click_count: 1,
                            }),
                            cx,
                        );
                    } else if let Some((x, y)) = step.strip_prefix("move:").and_then(|xy| xy.split_once(',')) {
                        let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) else {
                            return;
                        };
                        window.dispatch_event(
                            PlatformInput::MouseMove(MouseMoveEvent {
                                position: point(px(x), px(y)),
                                pressed_button: None,
                                modifiers: Modifiers::default(),
                            }),
                            cx,
                        );
                    } else if let Some(key) = step.strip_prefix("key:") {
                        let key: &'static str = Box::leak(key.to_string().into_boxed_str());
                        if let Ok(k) = Keystroke::parse(key) {
                            window.dispatch_keystroke(k, cx);
                        }
                    } else if let Some(ch) = step.strip_prefix("char:") {
                        // As typed: the character itself (`!`, `.`, capitals).
                        window.dispatch_keystroke(
                            Keystroke {
                                modifiers: Modifiers::default(),
                                key: ch.to_lowercase(),
                                key_char: Some(ch.to_string()),
                            },
                            cx,
                        );
                    }
                    // Wall-clock time, to line recordings up with the steps.
                    let ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis());
                    println!("ui {step} epoch_ms={ms}");
                });
            }
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let _ = this.update(cx, |this, cx| {
                println!("theme={}", if cx.theme().mode.is_dark() { "dark" } else { "light" });
                if std::env::var_os("NOTEPADPRO_PROBE_PRINT_SOURCES").is_some() {
                    println!("active={}", this.active_doc().map(|d| d.file_name()).unwrap_or_default());
                    if let Some((m, _, _)) = &this.hover_issue {
                        println!("hover_card={m:?}");
                    }
                }
                Self::probe_finish(cx);
            });
        })
        .detach();
    }

    /// End of a probe run: quit, or with `NOTEPADPRO_PROBE_HOLD_MS` print
    /// `holding` and stay open that long so retained memory can be read.
    pub(crate) fn probe_finish(cx: &mut Context<Self>) {
        static FINISHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if FINISHED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        match std::env::var("NOTEPADPRO_PROBE_HOLD_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            Some(ms) => {
                println!("holding");
                use std::io::Write;
                let _ = std::io::stdout().flush();
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(ms))
                        .await;
                    cx.update(|cx| {
                        // Was the keyboard ever ours? (macOS; see `keyboard_state`.)
                        if let Some(main) = cx.try_global::<crate::MainWindow>() {
                            let _ = main.handle.update(cx, |_, window, _| {
                                let k = crate::keyboard_state(window);
                                if !k.is_empty() {
                                    println!("at_exit {k}");
                                }
                            });
                        }
                        cx.quit()
                    });
                })
                .detach();
            }
            None => cx.quit(),
        }
    }
}

/// `NOTEPADPRO_PROBE_FRAMES`: redraw `left` more frames, then print the
/// average frame time since `start` and quit.
fn probe_frames(left: u32, start: std::time::Instant, total: u32, window: &mut Window) {
    if left == 0 {
        println!("frame_ms={:.2}", start.elapsed().as_secs_f64() * 1000. / total as f64);
        return;
    }
    window.refresh();
    window.on_next_frame(move |window, _| probe_frames(left - 1, start, total, window));
}

/// Is the window the one the user works in? Background work slows down
/// otherwise. Probe runs never take focus, so they count as in front unless
/// `NOTEPADPRO_PROBE_BACKGROUND` asks to measure the background pace.
pub(crate) fn in_front(window: &Window) -> bool {
    window.is_window_active() || (probe_mode() && std::env::var_os("NOTEPADPRO_PROBE_BACKGROUND").is_none())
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
            // in the large-file viewer (see `probe_search_done`).
            // NOTEPADPRO_PROBE_EDIT=1: once ready, type one character and
            // time until the health check, folds and keys are redone (see
            // `probe_analysis_done`).
            let search = std::env::var("NOTEPADPRO_PROBE_SEARCH").ok();
            let log_id = self.active_log().map(|l| l.id);
            if ready && !DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
                // NOTEPADPRO_PROBE_PANEL=health|keys|history|iis: show that panel (screenshots).
                if let Ok(p) = std::env::var("NOTEPADPRO_PROBE_PANEL") {
                    let panel = match p.as_str() {
                        "keys" => Panel::Keys,
                        "history" => Panel::History,
                        "iis" => Panel::Iis,
                        "tree" => Panel::Tree,
                        "preview" => {
                            // NOTEPADPRO_PROBE_PREVIEW_FULL: the preview alone.
                            self.preview_full = std::env::var_os("NOTEPADPRO_PROBE_PREVIEW_FULL").is_some();
                            Panel::Preview
                        }
                        _ => Panel::Health,
                    };
                    self.set_panel(Some(panel), cx);
                    // NOTEPADPRO_PROBE_SOURCES: the Keys panel's "Across files" view.
                    if std::env::var_os("NOTEPADPRO_PROBE_SOURCES").is_some() {
                        self.keys_sources = true;
                    }
                }
                // NOTEPADPRO_PROBE_PRINT_SOURCES: print the active file's
                // problems, hover notes and cross-file rows.
                if std::env::var_os("NOTEPADPRO_PROBE_PRINT_SOURCES").is_some() {
                    crate::sources_ui::probe_print(self);
                }
                let keyboard = crate::keyboard_state(window);
                if !keyboard.is_empty() {
                    println!("{keyboard}");
                }
                println!("startup_ms={:.0}", FIRST.get().copied().unwrap_or(0.));
                println!("ready_ms={:.0}", ms());
                println!(
                    "view={}",
                    if log_id.is_some() { "viewer" } else { "editor" }
                );
                if let (Some(n), Some(TabItem::Doc(d))) = (
                    std::env::var("NOTEPADPRO_PROBE_TYPE")
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok()),
                    self.tabs.get(self.active),
                ) {
                    let editor = d.editor.clone();
                    editor.update(cx, |s, cx| s.set_selected_range(1..1, cx));
                    // NOTEPADPRO_PROBE_TYPE_DELAY_MS: wait first (to attach a
                    // sampler before the first keystroke).
                    let delay = std::env::var("NOTEPADPRO_PROBE_TYPE_DELAY_MS")
                        .ok()
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                    if delay == 0 {
                        probe_type(editor, n, n, std::time::Instant::now(), window, cx);
                    } else {
                        let handle = window.window_handle();
                        cx.spawn(async move |_, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(delay))
                                .await;
                            let _ = handle.update(cx, |_, window, cx| {
                                probe_type(editor, n, n, std::time::Instant::now(), window, cx);
                            });
                        })
                        .detach();
                    }
                }
                // NOTEPADPRO_PROBE_GLOW=N: type N letters the way keys do
                // (so the typing glow shows), one every 110 ms.
                if let (Some(n), Some(TabItem::Doc(d))) = (
                    std::env::var("NOTEPADPRO_PROBE_GLOW")
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok()),
                    self.tabs.get(self.active),
                ) {
                    let editor = d.editor.clone();
                    let handle = window.window_handle();
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(Duration::from_millis(800)).await;
                        for i in 0..n {
                            let letter = "Crispy typing "[i % 14..].chars().next().unwrap_or('x');
                            let _ = handle.update(cx, |_, window, cx| {
                                editor.update(cx, |s, cx| {
                                    use gpui_kit::EntityInputHandler as _;
                                    s.replace_text_in_range(None, &letter.to_string(), window, cx);
                                });
                            });
                            cx.background_executor().timer(Duration::from_millis(110)).await;
                        }
                        println!("glow_typed={n}");
                    })
                    .detach();
                }
                // NOTEPADPRO_PROBE_FOLDS=LINE: once analysed, type a letter
                // and then Enter at the end of LINE (0-based) and print the
                // editor's fold range count before, after each, and once
                // re-analysed.
                if let (Some(line), Some(TabItem::Doc(d))) = (
                    std::env::var("NOTEPADPRO_PROBE_FOLDS")
                        .ok()
                        .and_then(|v| v.parse::<usize>().ok()),
                    self.tabs.get(self.active),
                ) {
                    let editor = d.editor.clone();
                    let handle = window.window_handle();
                    cx.spawn(async move |_, cx| {
                        let wait = cx.background_executor().clone();
                        wait.timer(Duration::from_millis(1500)).await;
                        let mut counts = Vec::new();
                        let count = |cx: &mut AsyncApp| {
                            cx.update(|cx| editor.read(cx).fold_candidates().len())
                        };
                        counts.push(count(cx));
                        for text in ["x", "\n"] {
                            let _ = handle.update(cx, |_, window, cx| {
                                editor.update(cx, |s, cx| {
                                    use gpui_kit::EntityInputHandler as _;
                                    use gpui_kit::component::input::RopeExt as _;
                                    let end = s.text().line_end_offset(line);
                                    s.replace_text_in_range(Some(end..end), text, window, cx);
                                });
                            });
                            counts.push(count(cx));
                        }
                        wait.timer(Duration::from_millis(1500)).await;
                        counts.push(count(cx));
                        println!("folds={counts:?}");
                    })
                    .detach();
                }
                // NOTEPADPRO_PROBE_CARET=TEXT: put the caret on TEXT in the
                // active file (the path bar follows it).
                if let (Ok(needle), Some(TabItem::Doc(d))) =
                    (std::env::var("NOTEPADPRO_PROBE_CARET"), self.tabs.get(self.active))
                {
                    let text = d.text(cx);
                    if let Some(at) = text.find(&needle) {
                        d.editor.update(cx, |s, cx| s.set_selected_range(at + 1..at + 1, cx));
                    }
                }
                if std::env::var_os("NOTEPADPRO_PROBE_LAUNCHER").is_some() {
                    self.open_launcher(window, cx);
                }
                if std::env::var_os("NOTEPADPRO_PROBE_CHEATS").is_some() {
                    self.webconfig_cheatsheet(window, cx);
                }
                if let Ok(spec) = std::env::var("NOTEPADPRO_PROBE_COMPARE") {
                    self.probe_compare(&spec, window, cx);
                }
                if std::env::var_os("NOTEPADPRO_PROBE_BIDI").is_some() {
                    crate::probe_bidi::run(window, cx);
                }
                if let (Ok(spec), Some(TabItem::Doc(d))) = (
                    std::env::var("NOTEPADPRO_PROBE_CLICKS"),
                    self.tabs.get(self.active),
                ) {
                    // After the first layout has settled.
                    let editor = d.editor.clone();
                    cx.spawn_in(window, async move |_, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(800))
                            .await;
                        let _ = cx.update(|window, cx| {
                            crate::probe_bidi::clicks(editor, &spec, window, cx)
                        });
                    })
                    .detach();
                }
                let edit = std::env::var_os("NOTEPADPRO_PROBE_EDIT").is_some();
                // NOTEPADPRO_PROBE_FRAMES=N: 1 s after ready, draw N frames
                // back to back and print the average time per frame (what
                // every keystroke and scroll pays).
                if let Some(n) = std::env::var("NOTEPADPRO_PROBE_FRAMES").ok().and_then(|n| n.parse::<u32>().ok()) {
                    cx.spawn_in(window, async move |_, cx| {
                        cx.background_executor().timer(Duration::from_millis(1000)).await;
                        let _ = cx.update(|window, _| probe_frames(n, std::time::Instant::now(), n, window));
                    })
                    .detach();
                }
                if let (true, Some(TabItem::Doc(_))) = (edit, self.tabs.get(self.active)) {
                    // Type 1 s after ready: a keystroke during the app's own
                    // startup work (first frames, fonts) is slower and would
                    // be measuring startup, not typing.
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(1000))
                            .await;
                        let _ = this.update_in(cx, |this, window, cx| this.probe_edit(window, cx));
                    })
                    .detach();
                } else if let (true, Some(id)) = (crate::logview::probe_follow(), log_id) {
                    // NOTEPADPRO_PROBE_FOLLOW=1 (with HOLD_MS): turn Follow on in
                    // the large-file viewer; `log_tick` then prints what it sees
                    // while another program appends to or rotates the log.
                    if let Some(v) = self.log_mut(id) {
                        v.follow = true;
                        println!("follow=on lines={}", v.rows());
                    }
                    Self::probe_finish(cx);
                } else if let (Some(p), Some(id)) = (&search, log_id) {
                    PROBE_SEARCH_AT.get_or_init(ms);
                    self.probe_log_search(id, p, window, cx);
                } else if let (Ok(spec), None) =
                    (std::env::var("NOTEPADPRO_PROBE_UI"), std::env::var_os("NOTEPADPRO_PROBE_IIS"))
                {
                    Self::probe_ui(spec, window, cx);
                } else if let Ok(spec) = std::env::var("NOTEPADPRO_PROBE_FIND_FOLDER") {
                    // "folder|query": run Find in Folder, print the summary when done.
                    let (folder, query) = spec.split_once('|').unwrap_or((spec.as_str(), ""));
                    self.open_folder_search(Some(PathBuf::from(folder)), window, cx);
                    self.probe_folder_search(query.to_string(), window, cx);
                } else if let Ok(spec) = std::env::var("NOTEPADPRO_PROBE_SERVICES") {
                    // The Services tab (demo data): `name[:diagnose|:run|:new]`.
                    self.probe_services(spec, window, cx);
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(900)).await;
                        let _ = this.update(cx, |_, cx| Self::probe_finish(cx));
                    })
                    .detach();
                } else if std::env::var_os("NOTEPADPRO_PROBE_IIS").is_some() {
                    // Open the IIS tab (demo data) and select a pool, for screenshots.
                    self.open_iis_manager(window, cx);
                    if let Ok(pool) = std::env::var("NOTEPADPRO_PROBE_IIS") {
                        cx.spawn_in(window, async move |this, cx| {
                            cx.background_executor().timer(Duration::from_millis(300)).await;
                            let _ = this.update_in(cx, |this, window, cx| {
                                let demo = this.iis_view_mut().is_some_and(|v| v.source.is_demo());
                                // Pools view unless NOTEPADPRO_PROBE_IIS_VIEW=sites (with
                                // _SITE=<name>, _FOLDERS=1). Probe runs never save settings.
                                let sites = std::env::var("NOTEPADPRO_PROBE_IIS_VIEW").is_ok_and(|v| v == "sites");
                                this.settings.iis_by_pool = !sites;
                                this.settings.iis_show_folders = std::env::var_os("NOTEPADPRO_PROBE_IIS_FOLDERS").is_some();
                                if let Ok(g) = std::env::var("NOTEPADPRO_PROBE_IIS_GROUP") {
                                    this.settings.iis_group = g;
                                }
                                if let Some(v) = this.iis_view_mut() {
                                    v.selected = Some(pool.clone());
                                    if let Ok(site) = std::env::var("NOTEPADPRO_PROBE_IIS_SITE") {
                                        v.selected_site = Some(site);
                                    }
                                    // _APP=<appcmd id, e.g. Api/>: open its panel.
                                    if let Ok(app) = std::env::var("NOTEPADPRO_PROBE_IIS_APP") {
                                        v.selected_app = Some(app);
                                    }
                                }
                                // _HISTORY=1: read the selected pool's events (the panel's
                                // Recent events button); _REPORT=<app id>: copy the report.
                                this.iis_sample_now(cx);
                                if std::env::var_os("NOTEPADPRO_PROBE_IIS_HISTORY").is_some() {
                                    this.iis_pool_history(pool.clone(), cx);
                                }
                                if let Ok(app) = std::env::var("NOTEPADPRO_PROBE_IIS_REPORT") {
                                    this.iis_security_report(app, window, cx);
                                }
                                // NOTEPADPRO_PROBE_IIS_STOP=1: stop it, without asking, so
                                // only on demo data (never a real server's pool).
                                if std::env::var_os("NOTEPADPRO_PROBE_IIS_STOP").is_some() {
                                    if demo {
                                        this.iis_run(np_iis_manager::Action::StopPool, pool.clone(), window, cx);
                                    } else {
                                        println!("iis_stop=refused (not demo data)");
                                    }
                                }
                                // NOTEPADPRO_PROBE_IIS_EDIT=settings|neversleep|newpool|newsite|
                                // move:<pool>|folder|preload: open that dialog (nothing is
                                // applied without its Apply button);
                                // NOTEPADPRO_PROBE_IIS_REVIEW=1 goes on to the review.
                                if let Ok(what) = std::env::var("NOTEPADPRO_PROBE_IIS_EDIT") {
                                    this.probe_iis_edit(&what, &pool, window, cx);
                                }
                                cx.notify();
                            });
                            if std::env::var_os("NOTEPADPRO_PROBE_IIS_REVIEW").is_some() {
                                cx.background_executor().timer(Duration::from_millis(200)).await;
                                let _ = cx.update(|_, cx| crate::iis_edit::probe_review(cx));
                            }
                            // NOTEPADPRO_PROBE_UI: clicks and keys once the tab is up.
                            let ui = std::env::var("NOTEPADPRO_PROBE_UI").ok();
                            let _ = this.update_in(cx, |_, window, cx| match ui {
                                Some(spec) => Self::probe_ui(spec, window, cx),
                                None => Self::probe_finish(cx),
                            });
                        })
                        .detach();
                    } else {
                        Self::probe_finish(cx);
                    }
                } else if let Ok(spec) = std::env::var("NOTEPADPRO_PROBE_NLOG") {
                    // Edit ▸ NLog Targets… (see nlog_ui::probe_drive).
                    self.edit_nlog_targets(window, cx);
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(400)).await;
                        let _ = cx.update(|window, cx| crate::nlog_ui::probe_drive(&spec, window, cx));
                        cx.background_executor().timer(Duration::from_millis(300)).await;
                        let _ = this.update(cx, |this, cx| {
                            if let Some(d) = this.active_doc() {
                                let t = d.text(cx);
                                let disk = std::fs::read_to_string(d.path.clone().unwrap_or_default()).unwrap_or_default();
                                println!("nlog_changed={}", t != disk);
                                for l in t.lines().filter(|l| !disk.contains(*l)) {
                                    println!("nlog_new_line {}", l.trim());
                                }
                            }
                            Self::probe_finish(cx);
                        });
                    })
                    .detach();
                } else if let Ok(path) = std::env::var("NOTEPADPRO_PROBE_CONNSTR") {
                    // Open the connection-string editor (see connstr_ui::probe_drive).
                    // `add:<saved name>`: add one from the library instead.
                    if path == "library" {
                        self.saved_connections(window, cx);
                    } else if let Some(name) = path.strip_prefix("add:") {
                        let saved = crate::connstr_ui::load_library()
                            .into_iter()
                            .find(|s| s.name == name);
                        self.add_connection_string(saved, window, cx);
                    } else {
                        self.edit_connection_string((!path.is_empty()).then_some(path), window, cx);
                    }
                    cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(400)).await;
                        // Outside any workspace update, as typing and clicks would be.
                        let _ = cx.update(crate::connstr_ui::probe_type);
                        cx.background_executor().timer(Duration::from_millis(200)).await;
                        let text = cx.update(crate::connstr_ui::probe_drive);
                        println!("conn_text={:?}", text.ok().flatten());
                        cx.background_executor().timer(Duration::from_millis(200)).await;
                        let _ = this.update_in(cx, |this, window, cx| {
                            if std::env::var_os("NOTEPADPRO_PROBE_CONNSTR_APPLY").is_some()
                                && let Some(id) = this.active_doc().map(|d| d.id)
                            {
                                if let Some(d) = this.doc_mut(id) {
                                    d.recompute_dirty(cx);
                                }
                                let ok = this.save_id(id, false, window, cx);
                                println!("saved ok={ok}");
                            }
                            Self::probe_finish(cx);
                        });
                    })
                    .detach();
                } else if std::env::var_os("NOTEPADPRO_PROBE_SAVE").is_some() {
                    self.probe_save(window, cx);
                } else if let Some(n) = std::env::var("NOTEPADPRO_PROBE_CYCLES")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                {
                    self.probe_cycles(n, window, cx);
                } else {
                    Self::probe_finish(cx);
                }
            } else if !ready {
                // Look again in 50 ms (finishing indexing or analysis repaints anyway).
                // Not every frame: asking for 120 frames a second grows the window's
                // drawable pool, which would make the probe inflate what it measures.
                static POLLING: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !POLLING.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                        POLLING.store(false, std::sync::atomic::Ordering::SeqCst);
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }
        }
        self.sync_wrap(window, cx);
        self.rebuild_editors(window, cx);
        self.sync_folds(cx);
        crate::json_snippets::sync(self, window, cx);
        self.sync_keys(cx);
        self.alert_deletions(window, cx);
        // The go-to bar is transient: clicking elsewhere dismisses it.
        if self.goto.visible && !self.goto.input.focus_handle(cx).is_focused(window) {
            self.goto.visible = false;
        }
        // The title bar's menus send their action to whatever had focus when
        // they opened; with nothing focused (an IIS or search tab after a
        // click on plain text) it would reach no handler, so keep focus here.
        if self.menu_bar.is_some() && window.focused(cx).is_none() {
            self.focus_handle.focus(window, cx);
        }
        let theme = cx.theme().clone();
        // File panels need a file tab; the IIS check and Changes stand on their
        // own (the IIS tab's "Check log folders" opens the IIS check).
        let show_panel = self
            .settings
            .panel
            .filter(|p| self.active_doc().is_some() || matches!(p, Panel::Iis | Panel::Changes));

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
            .on_action(cx.listener(|this, _: &ToggleTypingGlow, window, cx| {
                this.settings.typing_glow = !this.settings.typing_glow;
                this.settings.save();
                cx.set_global(gpui_base::input::TypingGlow(this.settings.typing_glow));
                let msg = match (this.settings.typing_glow, cx.reduce_motion()) {
                    (true, false) => "Typing glow on",
                    (true, true) => {
                        "Typing glow on, but it won't show: animations are turned off in the system settings"
                    }
                    (false, _) => "Typing glow off",
                };
                this.notify_info(msg, window, cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePathBarKeys, window, cx| {
                this.settings.path_bar_keys = !this.settings.path_bar_keys;
                this.settings.save();
                if this.settings.path_bar_keys {
                    let ids: Vec<u64> = this
                        .tabs
                        .iter()
                        .filter_map(|t| match t {
                            TabItem::Doc(d) => Some(d.id),
                            _ => None,
                        })
                        .collect();
                    for id in ids {
                        this.schedule_analyze(id, false, cx);
                    }
                } else {
                    // Off: the outlines are not kept either.
                    for t in &mut this.tabs {
                        if let TabItem::Doc(d) = t {
                            d.outline = None;
                        }
                    }
                }
                let msg = if this.settings.path_bar_keys { "Path bar shows the key at the caret" } else { "Path bar shows the file only" };
                this.notify_info(msg, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleJsonSnippets, window, cx| {
                this.settings.json_snippets = !this.settings.json_snippets;
                this.settings.save();
                let msg = if this.settings.json_snippets {
                    "JSON Tab snippets on: Tab after a comma starts the next key, Tab in a key jumps to its value"
                } else {
                    "JSON Tab snippets off: Tab indents"
                };
                this.notify_info(msg, window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenLauncher, window, cx| this.open_launcher(window, cx)))
            .on_action(cx.listener(|this, _: &ShowAbout, window, cx| this.about_dialog(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleReadOnly, window, cx| {
                this.settings.read_only = !this.settings.read_only;
                this.settings.save();
                let msg = if this.settings.read_only {
                    "Read-Only Mode on: IIS pools, sites and Windows services can be looked at, not started, stopped, changed or deployed to"
                } else {
                    "Read-Only Mode off: changes ask first, as before"
                };
                this.notify_info(msg, window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShowWebConfigCommands, window, cx| {
                this.webconfig_cheatsheet(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleWebConfigCommands, window, cx| {
                this.settings.webconfig_commands = !this.settings.webconfig_commands;
                this.settings.save();
                let msg = if this.settings.webconfig_commands {
                    "web.config commands on: type . on a line of its own for the list (.put, .https, .spa, …)"
                } else {
                    "web.config commands off"
                };
                this.notify_info(msg, window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(
                cx.listener(|this, _: &ShowHealth, _, cx| this.toggle_panel(Panel::Health, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowKeys, _, cx| this.toggle_panel(Panel::Keys, cx)))
            .on_action(cx.listener(|this, _: &ShowTree, _, cx| this.toggle_panel(Panel::Tree, cx)))
            .on_action(cx.listener(|this, _: &ShowPreview, _, cx| this.toggle_panel(Panel::Preview, cx)))
            .on_action(cx.listener(|this, _: &CopyViewAsImage, window, cx| this.copy_view_image(window, cx)))
            .on_action(
                cx.listener(|this, _: &ShowHistory, _, cx| this.toggle_panel(Panel::History, cx)),
            )
            // Log folders are checked in the IIS tab, under each application.
            .on_action(cx.listener(|this, _: &ShowIis, window, cx| this.open_iis_manager(window, cx)))
            .on_action(cx.listener(|this, _: &OpenIisManager, window, cx| this.open_iis_manager(window, cx)))
            .on_action(cx.listener(|this, _: &OpenServices, window, cx| this.open_services(window, cx)))
            .on_action(cx.listener(|this, _: &FindInFolder, window, cx| this.open_folder_search(None, window, cx)))
            .on_action(cx.listener(|this, _: &EditNlogTargets, window, cx| this.edit_nlog_targets(window, cx)))
            .on_action(cx.listener(|this, _: &EditConnectionString, window, cx| {
                this.edit_connection_string(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &AddConnectionString, window, cx| {
                this.add_connection_string(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &QuickFix, window, cx| this.apply_quick_fix(None, window, cx)))
            .on_action(cx.listener(|this, _: &SavedConnections, window, cx| {
                this.saved_connections(window, cx)
            }))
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
            .on_action(cx.listener(|this, _: &CompareSectionWith, window, cx| {
                this.compare_section_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectBlockForCompare, window, cx| {
                this.pick_block(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CompareWithSelectedBlock, window, cx| {
                this.compare_with_picked(window, cx)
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
            .children(self.render_title_bar(cx))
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
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child({
                                        let at = self.view_bounds.clone();
                                        canvas(move |b, _, _| at.set(b), |_, _, _, _| {}).absolute().size_full()
                                    })
                                    .child(
                                        div()
                                            .relative()
                                            .flex_1()
                                            .min_w_0()
                                            .h_full()
                                            // Preview only: the editor stays, hidden.
                                            .when(show_panel == Some(Panel::Preview) && self.preview_full, |el| el.hidden())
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

/// Questions `write_doc_checked` still has to ask before saving.
#[derive(Clone, Copy)]
struct SaveChecks {
    /// The file changed on disk since the tab read it.
    disk: bool,
    /// The text holds U+FFFD for bytes that were invalid.
    lossy: bool,
}

impl SaveChecks {
    const ALL: Self = Self { disk: true, lossy: true };
}

/// A version History could not take yet (see `Workspace::history_retry`).
struct PendingSnapshot {
    path: PathBuf,
    bytes: Vec<u8>,
    reason: Reason,
    label: Option<String>,
}

const RETRY_MAX: usize = 16;
const RETRY_MAX_BYTES: usize = 64 << 20;

/// History was held by another window for the whole wait.
fn history_busy(e: &np_history::HistoryError) -> bool {
    matches!(e, np_history::HistoryError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
}
