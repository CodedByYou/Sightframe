//! Large-file mode: a read-only viewer for huge logs and text files that never
//! loads the file. Lines come from `np_bigfile` on demand; only the visible
//! rows are rendered. Search runs on all cores in the background; follow mode
//! tails a file that is still being written (IIS stdout logs).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_bigfile::{BigFile, Change};

use crate::workspace::{TabItem, Workspace};

/// Files bigger than this open in the large-file viewer instead of the
/// editor (which keeps per-line layout for the whole file).
/// Probe run with `NOTEPADPRO_PROBE_FOLLOW` set: print each change the log
/// watcher sees, and the line count once the file is read again.
pub(crate) fn probe_follow() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some()
            && std::env::var_os("NOTEPADPRO_PROBE_FOLLOW").is_some()
    })
}

pub const LARGE_FILE_BYTES: u64 = 48 * 1024 * 1024;
/// "Edit in editor" is offered up to this size (~1.3 GB of memory).
pub const EDIT_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
/// `.log` files open in the viewer from this size (they are read, not edited).
pub const LARGE_LOG_BYTES: u64 = 8 * 1024 * 1024;
/// Search stops collecting after this many matching lines.
const MAX_HITS: usize = 5_000_000;
/// Hits whose match, far along a long line, gets a window of text around
/// it (each reads that line up to the match, in the background).
const MATCH_WINDOWS: usize = 200;
/// Bytes shown ahead of such a match (so it is near the row's start) and
/// after it.
const MATCH_BEFORE: usize = 80;
const MATCH_AFTER: usize = 2000;
/// Lines copied to an editor tab by "Open lines in editor".
const EXTRACT_LINES: usize = 20_000;

pub const ERRORS_PATTERN: &str = r"\b(ERR|ERROR|FATAL|CRIT|CRITICAL|FAIL|FAILED)\b|Exception|\[E\]";
pub const WARNINGS_PATTERN: &str = r"\b(WRN|WARN|WARNING)\b|\[W\]";

fn looks_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut head = vec![0u8; 8192];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let head = &head[..n];
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return false; // UTF-16 text
    }
    head.contains(&0)
}

/// A line longer than this goes to the viewer: the editor lays out (and
/// colours) a visible line whole, every frame, so one 40 MB line of minified
/// JSON took 2.5 GB there. The viewer shows its first 16 KB.
pub const LONG_LINE_BYTES: u64 = 1 << 20;

pub fn should_open_as_large(path: &Path, len: u64) -> bool {
    let is_log = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("log") || e.eq_ignore_ascii_case("txt"));
    len > LARGE_FILE_BYTES || (is_log && len > LARGE_LOG_BYTES) || (len > LONG_LINE_BYTES && has_long_line(path))
}

/// Whether the file has a line longer than [`LONG_LINE_BYTES`]: read in
/// 1 MB pieces, stopping at the first such line.
fn has_long_line(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut buf = vec![0u8; 1 << 20];
    let mut run: u64 = 0;
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        let mut last = 0;
        for (i, _) in buf[..n].iter().enumerate().filter(|(_, b)| **b == b'\n') {
            if run + (i - last) as u64 > LONG_LINE_BYTES {
                return true;
            }
            run = 0;
            last = i + 1;
        }
        run += (n - last) as u64;
        if run > LONG_LINE_BYTES {
            return true;
        }
    }
}

pub struct LogView {
    pub id: u64,
    pub path: PathBuf,
    pub file: Arc<BigFile>,
    pub follow: bool,
    pub find: Entity<InputState>,
    pub goto: Entity<InputState>,
    pub regex: bool,
    pub case_sensitive: bool,
    /// Matching line numbers of the last search (sorted).
    pub hits: Arc<Vec<u64>>,
    /// For hits on lines longer than a row shows, with the match past what
    /// is shown: the text around the match, shown instead.
    pub windows: Arc<std::collections::HashMap<u64, String>>,
    pub hit_cursor: Option<usize>,
    pub only_matching: bool,
    pub searching: bool,
    pub search_error: Option<String>,
    pub cancel: Arc<AtomicBool>,
    pub scanned: Arc<AtomicU64>,
    pub selected: Option<u64>,
    pub bookmarks: Vec<u64>,
    pub scroll: UniformListScrollHandle,
    pub indexing: bool,
    pub generation: u64,
    /// Pattern of the last search run (to tell "next hit" from "new search").
    pub last: Option<String>,
    search_task: Task<()>,
    index_task: Task<()>,
    _subs: Vec<Subscription>,
}

impl LogView {
    pub(crate) fn rows(&self) -> usize {
        if self.only_matching {
            self.hits.len()
        } else {
            self.file.line_count() as usize
        }
    }

    /// The list row showing `line` (in "only matching" mode, its hit index).
    fn row_of(&self, line: u64) -> usize {
        if self.only_matching {
            self.hits.binary_search(&line).unwrap_or_else(|i| i)
        } else {
            line as usize
        }
    }
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.2} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.),
        n => format!("{n} B"),
    }
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Workspace {
    pub(crate) fn log_mut(&mut self, id: u64) -> Option<&mut LogView> {
        self.tabs.iter_mut().find_map(|t| match t {
            TabItem::Log(l) if l.id == id => Some(l),
            _ => None,
        })
    }

    pub(crate) fn active_log(&self) -> Option<&LogView> {
        match self.tabs.get(self.active) {
            Some(TabItem::Log(l)) => Some(l),
            _ => None,
        }
    }

    /// Open `path` in the large-file viewer.
    pub(crate) fn open_log_view(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if looks_binary(&path) {
            self.notify_error(
                format!("{} looks like a binary file.", path.display()),
                window,
                cx,
            );
            return None;
        }
        let file = match BigFile::open(&path) {
            Ok(f) => Arc::new(f),
            Err(e) => {
                self.notify_error(format!("{}: {e}", path.display()), window, cx);
                return None;
            }
        };
        let id = self.alloc_id();
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Search this file (Enter)"));
        let goto = cx.new(|cx| InputState::new(window, cx).placeholder("Line or 50%"));
        let subs = vec![
            cx.subscribe_in(
                &find,
                window,
                move |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { shift, .. } = ev {
                        this.log_enter(id, !*shift, window, cx);
                    }
                },
            ),
            cx.subscribe_in(&goto, window, move |this, input, ev: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    let text = input.read(cx).value().to_string();
                    this.log_goto(id, &text, cx);
                }
            }),
        ];
        let view = LogView {
            id,
            path: path.clone(),
            file,
            follow: false,
            find,
            goto,
            regex: false,
            case_sensitive: false,
            hits: Arc::new(Vec::new()),
            windows: Arc::new(std::collections::HashMap::new()),
            hit_cursor: None,
            only_matching: false,
            searching: false,
            search_error: None,
            cancel: Arc::new(AtomicBool::new(false)),
            scanned: Arc::new(AtomicU64::new(0)),
            selected: None,
            bookmarks: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            indexing: false,
            generation: 0,
            last: None,
            search_task: Task::ready(()),
            index_task: Task::ready(()),
            _subs: subs,
        };
        if !crate::workspace::probe_mode() {
            self.settings.remember_recent(&path);
            self.settings.save();
        }
        self.tabs.push(TabItem::Log(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
        self.start_indexing(id, cx);
        Some(id)
    }

    /// Build (or extend) the line index in the background, repainting as
    /// lines become available so scrolling works immediately.
    fn start_indexing(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(view) = self.log_mut(id) else { return };
        if view.indexing {
            return;
        }
        view.indexing = true;
        let file = view.file.clone();
        view.index_task = cx.spawn(async move |this, cx| {
            // Repaint the line count at most every 100 ms, and once at the end.
            let mut painted = std::time::Instant::now();
            loop {
                let f = file.clone();
                let more = cx
                    .background_spawn(async move { f.index_more(32 << 20).unwrap_or(false) })
                    .await;
                let repaint = !more || painted.elapsed() >= Duration::from_millis(100);
                let alive = this.update(cx, |this, cx| {
                    if let Some(v) = this.log_mut(id)
                        && !more
                    {
                        v.indexing = false;
                        if probe_follow() {
                            let first = v.file.read_lines(0, 1).ok().and_then(|l| l.into_iter().next());
                            println!("log_indexed lines={} first={:?}", v.rows(), first.unwrap_or_default());
                        }
                        if v.follow {
                            let last = v.rows().saturating_sub(1);
                            v.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
                        }
                    }
                    if repaint {
                        cx.notify();
                    }
                });
                if repaint {
                    painted = std::time::Instant::now();
                }
                if alive.is_err() || !more {
                    break;
                }
            }
        });
    }

    /// Watcher tick (every 1.5 s): notice growth (follow) or rotation of open logs.
    pub(crate) fn log_tick(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Log(l) => Some(l.id),
                _ => None,
            })
            .collect();
        for id in ids {
            let Some(view) = self.log_mut(id) else {
                continue;
            };
            let change = view.file.refresh();
            if probe_follow() && !matches!(change, Ok(Change::Unchanged)) {
                println!("log_change={change:?}");
            }
            match change {
                Ok(Change::Grew) => self.start_indexing(id, cx),
                Ok(Change::Reset) => {
                    if let Some(v) = self.log_mut(id) {
                        // Rotated or truncated: old hits and bookmarks no longer apply.
                        v.cancel.store(true, Ordering::Relaxed);
                        v.searching = false;
                        v.only_matching = false;
                        v.hits = Arc::new(Vec::new());
                        v.windows = Arc::new(std::collections::HashMap::new());
                        v.hit_cursor = None;
                        v.bookmarks.clear();
                        v.selected = None;
                        v.generation = v.file.generation();
                    }
                    self.start_indexing(id, cx);
                }
                _ => {}
            }
        }
    }

    fn log_query(&self, id: u64, cx: &App) -> Option<np_search::Query> {
        let v = self.tabs.iter().find_map(|t| match t {
            TabItem::Log(l) if l.id == id => Some(l),
            _ => None,
        })?;
        Some(np_search::Query {
            pattern: v.find.read(cx).value().to_string(),
            regex: v.regex,
            case_sensitive: v.case_sensitive,
            whole_word: false,
        })
    }

    /// Enter in the search box: run the search, or go to the next hit.
    fn log_enter(&mut self, id: u64, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let has_hits = self
            .log_mut(id)
            .is_some_and(|v| !v.hits.is_empty() && !v.searching);
        if has_hits
            && self.log_mut(id).is_some_and(|v| v.search_error.is_none())
            && !self.log_search_stale(id, cx)
        {
            self.log_step(id, forward, cx);
        } else {
            self.run_log_search(id, window, cx);
        }
    }

    fn log_search_stale(&mut self, id: u64, cx: &App) -> bool {
        let q = self.log_query(id, cx).map(|q| q.pattern);
        self.log_mut(id).is_some_and(|v| v.last_pattern() != q)
    }

    pub(crate) fn run_log_search(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(query) = self.log_query(id, cx) else {
            return;
        };
        let Some(view) = self.log_mut(id) else { return };
        view.cancel.store(true, Ordering::Relaxed);
        if query.pattern.is_empty() {
            view.hits = Arc::new(Vec::new());
            view.windows = Arc::new(std::collections::HashMap::new());
            view.only_matching = false;
            view.search_error = None;
            view.set_last_pattern(None);
            cx.notify();
            return;
        }
        let re = match query.compile_bytes() {
            Ok(re) => re,
            Err(e) => {
                view.search_error = Some(e);
                cx.notify();
                return;
            }
        };
        let _ = window;
        let cancel = Arc::new(AtomicBool::new(false));
        let scanned = Arc::new(AtomicU64::new(0));
        view.cancel = cancel.clone();
        view.scanned = scanned.clone();
        view.searching = true;
        view.search_error = None;
        view.set_last_pattern(Some(query.pattern.clone()));
        let file = view.file.clone();
        view.search_task = cx.spawn(async move |this, cx| {
            // Repaint the progress bar while searching.
            let ticker = {
                let this = this.clone();
                let cancel = cancel.clone();
                cx.spawn(async move |cx| {
                    while !cancel.load(Ordering::Relaxed) {
                        cx.background_executor()
                            .timer(Duration::from_millis(120))
                            .await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                })
            };
            let c = cancel.clone();
            let (hits, windows) = cx
                .background_spawn(async move {
                    let hits = file.search_regex(&re, MAX_HITS, &c, &scanned);
                    // Where the match is, for the first hits on long lines.
                    let mut windows = std::collections::HashMap::new();
                    if let Ok(h) = &hits {
                        for &line in h.iter().take(MATCH_WINDOWS) {
                            if let Ok(Some(w)) = file.match_window(line, &re, MATCH_BEFORE, MATCH_AFTER, &c) {
                                windows.insert(line, w);
                            }
                        }
                    }
                    (hits, windows)
                })
                .await;
            cancel.store(true, Ordering::Relaxed); // stops the ticker
            drop(ticker);
            let _ = this.update(cx, |this, cx| {
                let Some(v) = this.log_mut(id) else { return };
                if !Arc::ptr_eq(&v.cancel, &cancel) {
                    return; // a newer search replaced this one
                }
                // Finished, or stopped with Stop: show what was found.
                v.searching = false;
                v.windows = Arc::new(windows);
                match hits {
                    Ok(h) => {
                        let from = v.selected.unwrap_or(0);
                        v.hit_cursor = (!h.is_empty())
                            .then(|| h.partition_point(|&l| l < from).min(h.len() - 1));
                        v.hits = Arc::new(h);
                        if let Some(i) = v.hit_cursor {
                            let line = v.hits[i];
                            v.selected = Some(line);
                            let row = v.row_of(line);
                            v.scroll.scroll_to_item(row, ScrollStrategy::Center);
                        }
                    }
                    Err(e) => v.search_error = Some(e.to_string()),
                }
                let found = v.hits.len();
                if crate::workspace::probe_mode() {
                    this.probe_search_done(found, cx);
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    pub(crate) fn log_step(&mut self, id: u64, forward: bool, cx: &mut Context<Self>) {
        let Some(v) = self.log_mut(id) else { return };
        if v.hits.is_empty() {
            return;
        }
        let n = v.hits.len();
        let next = match v.hit_cursor {
            None => 0,
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
        };
        v.hit_cursor = Some(next);
        let line = v.hits[next];
        v.selected = Some(line);
        let row = v.row_of(line);
        v.scroll.scroll_to_item(row, ScrollStrategy::Center);
        cx.notify();
    }

    /// "123" (line), "45%" (position) or "end".
    pub(crate) fn log_goto(&mut self, id: u64, text: &str, cx: &mut Context<Self>) {
        let Some(v) = self.log_mut(id) else { return };
        let total = v.file.line_count();
        let t = text.trim();
        let line = if t.eq_ignore_ascii_case("end") {
            total.saturating_sub(1)
        } else if let Some(p) = t.strip_suffix('%') {
            let pct: f64 = p.trim().parse().unwrap_or(0.);
            ((total as f64) * pct.clamp(0., 100.) / 100.) as u64
        } else {
            t.replace(',', "").parse::<u64>().unwrap_or(1).max(1) - 1
        };
        let line = line.min(total.saturating_sub(1));
        v.only_matching = false;
        v.selected = Some(line);
        v.scroll
            .scroll_to_item(line as usize, ScrollStrategy::Center);
        cx.notify();
    }

    /// Benchmark hook: search for `pattern` (a regex).
    pub(crate) fn probe_log_search(
        &mut self,
        id: u64,
        pattern: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.log_quick_filter(id, pattern, window, cx);
    }

    fn log_quick_filter(
        &mut self,
        id: u64,
        pattern: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = self.log_mut(id) else { return };
        v.regex = true;
        v.case_sensitive = false;
        v.only_matching = true;
        let find = v.find.clone();
        let p = pattern.to_string();
        find.update(cx, |s, cx| s.set_value(p, window, cx));
        self.run_log_search(id, window, cx);
    }

    /// Replace the viewer tab with the whole file in the editor.
    fn log_edit(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.log_mut(id).map(|v| v.path.clone()) else {
            return;
        };
        if let Some(v) = self.log_mut(id) {
            v.cancel.store(true, Ordering::Relaxed);
        }
        let Some(doc) = self.open_path_as(path, true, window, cx) else {
            return;
        };
        // The editor tab takes the viewer's place in the tab bar.
        if let (Some(lix), Some(dix)) = (self.index_of(id), self.index_of(doc)) {
            self.tabs.swap(lix, dix);
            self.active = lix;
        }
        self.close_tab_id(id, window, cx);
    }

    /// Copy lines around the selection into a normal editor tab, for
    /// editing, formatting or comparing.
    fn log_extract(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.log_mut(id) else { return };
        let total = v.file.line_count();
        let center = v.selected.unwrap_or(0);
        let start = center
            .saturating_sub(EXTRACT_LINES as u64 / 2)
            .min(total.saturating_sub(EXTRACT_LINES as u64));
        let file = v.file.clone();
        let name = v
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match file.read_lines(start, EXTRACT_LINES) {
            Ok(lines) => {
                let n = lines.len();
                let text = lines.join("\n");
                self.new_file(window, cx);
                if let Some(doc) = self.active_doc() {
                    let editor = doc.editor.clone();
                    editor.update(cx, |s, cx| s.set_value(text, window, cx));
                }
                self.notify_info(
                    format!(
                        "Copied lines {}–{} of {name} into a new tab.",
                        start + 1,
                        start + n as u64
                    ),
                    window,
                    cx,
                );
            }
            Err(e) => self.notify_error(e.to_string(), window, cx),
        }
    }
}

impl LogView {
    fn last_pattern(&self) -> Option<String> {
        self.last.clone()
    }
    fn set_last_pattern(&mut self, p: Option<String>) {
        self.last = p;
    }
}

pub fn render_log(
    ws: &Workspace,
    v: &LogView,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let muted = theme.muted_foreground;
    let id = v.id;
    let total_lines = v.file.line_count();
    let (indexed, len) = v.file.progress();
    let pct = if len == 0 {
        100.
    } else {
        indexed as f64 * 100. / len as f64
    };
    let font = ws.editor_font_size(cx);
    let row_h = (font.as_f32() * 1.55).round();

    let toggle = |id: &'static str, label: &'static str, tip: &'static str, on: bool| {
        Button::new(id)
            .label(label)
            .xsmall()
            .ghost()
            .selected(on)
            .tooltip(tip)
    };

    let info = h_flex()
        .px_3()
        .py_1p5()
        .gap_3()
        .items_center()
        .text_xs()
        .text_color(muted)
        .border_b_1()
        .border_color(theme.border)
        .bg(theme.tab_bar)
        .child(
            div()
                .px_1p5()
                .rounded(px(4.))
                .bg(theme.secondary)
                .text_color(theme.foreground)
                .child("Large file · read-only"),
        )
        .child(human(len))
        .child(v.file.encoding().label())
        .child(if v.indexing {
            format!(
                "{} lines so far · indexing {pct:.0}%",
                thousands(total_lines)
            )
        } else {
            format!("{} lines", thousands(total_lines))
        })
        .child(div().flex_1())
        .child(
            toggle(
                "log-follow",
                "Follow",
                "Keep showing new lines as they are written (like tail -f)",
                v.follow,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(v) = this.log_mut(id) {
                    v.follow = !v.follow;
                    if v.follow {
                        let last = v.rows().saturating_sub(1);
                        v.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
                    }
                }
                cx.notify();
            })),
        )
        .child(
            Button::new("log-bookmark")
                .icon(IconName::Star)
                .xsmall()
                .ghost()
                .tooltip("Bookmark the selected line")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(v) = this.log_mut(id)
                        && let Some(line) = v.selected
                    {
                        match v.bookmarks.binary_search(&line) {
                            Ok(i) => {
                                v.bookmarks.remove(i);
                            }
                            Err(i) => v.bookmarks.insert(i, line),
                        }
                    }
                    cx.notify();
                })),
        )
        .child(
            Button::new("log-copy")
                .icon(IconName::Copy)
                .xsmall()
                .ghost()
                .tooltip("Copy the selected line")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(v) = this.log_mut(id)
                        && let Some(line) = v.selected
                        && let Ok(l) = v.file.read_lines(line, 1)
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(l.join("\n")));
                    }
                })),
        )
        .when(v.file.len() <= EDIT_LIMIT_BYTES, |bar| {
            let mb = (v.file.len() * 20) >> 20;
            bar.child(
                Button::new("log-edit")
                    .label("Edit in editor")
                    .xsmall()
                    .ghost()
                    .tooltip(format!(
                        "Load the whole file into the editor to change it (uses about {mb} MB of memory)"
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| this.log_edit(id, window, cx))),
            )
        })
        .child(
            Button::new("log-extract")
                .label("Open lines in editor")
                .xsmall()
                .ghost()
                .tooltip(format!(
                    "Copy up to {} lines around the selection into a normal tab",
                    thousands(EXTRACT_LINES as u64)
                ))
                .on_click(cx.listener(move |this, _, window, cx| this.log_extract(id, window, cx))),
        );

    let status = if let Some(e) = &v.search_error {
        div().text_color(theme.danger).child(e.clone())
    } else if v.searching {
        let done = v.scanned.load(Ordering::Relaxed) as f64 * 100. / (len.max(1)) as f64;
        div().child(format!(
            "searching {done:.0}% · {} so far",
            thousands(v.hits.len() as u64)
        ))
    } else if v.last_pattern().is_some() {
        let n = v.hits.len();
        let pos = v
            .hit_cursor
            .map(|i| format!("{} of ", thousands(i as u64 + 1)))
            .unwrap_or_default();
        div().child(if n >= MAX_HITS {
            format!("{pos}{}+ lines", thousands(n as u64))
        } else {
            format!("{pos}{} lines", thousands(n as u64))
        })
    } else {
        div()
    };

    let search = h_flex()
        .px_3()
        .py_1p5()
        .gap_1()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(div().w(px(320.)).child(Input::new(&v.find).small()))
        .child(
            toggle("log-case", "Aa", "Match case", v.case_sensitive).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(v) = this.log_mut(id) {
                        v.case_sensitive = !v.case_sensitive;
                        v.set_last_pattern(None);
                    }
                    cx.notify();
                },
            )),
        )
        .child(
            toggle("log-regex", ".*", "Regular expression", v.regex).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(v) = this.log_mut(id) {
                        v.regex = !v.regex;
                        v.set_last_pattern(None);
                    }
                    cx.notify();
                },
            )),
        )
        .child(
            Button::new("log-search")
                .label(if v.searching { "Stop" } else { "Search" })
                .xsmall()
                .on_click(cx.listener(move |this, _, window, cx| {
                    let searching = this.log_mut(id).is_some_and(|v| v.searching);
                    if searching {
                        if let Some(v) = this.log_mut(id) {
                            // Keep what was found so far.
                            v.cancel.store(true, Ordering::Relaxed);
                            v.searching = false;
                        }
                        cx.notify();
                    } else {
                        this.run_log_search(id, window, cx);
                    }
                })),
        )
        .child(
            Button::new("log-errors")
                .label("Errors")
                .xsmall()
                .ghost()
                .tooltip("Lines with ERR / ERROR / FATAL / Exception / FAIL")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.log_quick_filter(id, ERRORS_PATTERN, window, cx)
                })),
        )
        .child(
            Button::new("log-warnings")
                .label("Warnings")
                .xsmall()
                .ghost()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.log_quick_filter(id, WARNINGS_PATTERN, window, cx)
                })),
        )
        .child(
            toggle(
                "log-only",
                "Only matching",
                "Show just the matching lines",
                v.only_matching,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(v) = this.log_mut(id) {
                    v.only_matching = !v.only_matching;
                    if let Some(line) = v.selected {
                        let row = v.row_of(line);
                        v.scroll.scroll_to_item(row, ScrollStrategy::Center);
                    }
                }
                cx.notify();
            })),
        )
        .child(
            div()
                .min_w(px(150.))
                .px_1()
                .text_xs()
                .text_color(muted)
                .child(status),
        )
        .child(
            Button::new("log-prev")
                .icon(IconName::ChevronUp)
                .xsmall()
                .ghost()
                .tooltip("Previous match (⇧Enter)")
                .on_click(cx.listener(move |this, _, _, cx| this.log_step(id, false, cx))),
        )
        .child(
            Button::new("log-next")
                .icon(IconName::ChevronDown)
                .xsmall()
                .ghost()
                .tooltip("Next match (Enter)")
                .on_click(cx.listener(move |this, _, _, cx| this.log_step(id, true, cx))),
        )
        .child(div().flex_1())
        .child(div().w(px(120.)).child(Input::new(&v.goto).small()))
        .child(
            Button::new("log-end")
                .label("End")
                .xsmall()
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| this.log_goto(id, "end", cx))),
        );

    // Bookmarks bar, only when there are some.
    let bookmarks = (!v.bookmarks.is_empty()).then(|| {
        let mut row = h_flex()
            .id("log-bookmarks")
            .px_3()
            .py_1()
            .gap_1()
            .items_center()
            .overflow_x_scroll()
            .border_b_1()
            .border_color(theme.border)
            .child(div().text_xs().text_color(muted).child("★"));
        for (i, line) in v.bookmarks.iter().enumerate() {
            let target = (line + 1).to_string();
            row = row.child(
                Button::new(("bm", i))
                    .label(thousands(line + 1))
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(move |this, _, _, cx| this.log_goto(id, &target, cx))),
            );
        }
        row
    });

    // The rows: only the visible ones are read from disk.
    let rows = v.rows();
    let file = v.file.clone();
    let hits = v.hits.clone();
    let windows = v.windows.clone();
    let only = v.only_matching;
    let selected = v.selected;
    let digits = total_lines.max(1).to_string().len();
    let gutter = px(digits as f32 * font.as_f32() * 0.62 + 18.);
    let weak = cx.entity().downgrade();
    let mono = theme.mono_font_family.clone();
    let colors = (
        theme.danger,
        theme.warning,
        theme.muted_foreground,
        theme.foreground,
        theme.selection,
        theme.yellow,
    );
    let list = uniform_list("log-lines", rows, move |range, _, _| {
        let (danger, warning, muted, fg, sel_bg, hit_bg) = colors;
        let lines: Vec<(u64, String)> = if only {
            range
                .clone()
                .filter_map(|i| hits.get(i).copied())
                .map(|l| {
                    (
                        l,
                        file.read_lines(l, 1)
                            .ok()
                            .and_then(|v| v.into_iter().next())
                            .unwrap_or_default(),
                    )
                })
                .collect()
        } else {
            let start = range.start as u64;
            let text = file.read_lines(start, range.len()).unwrap_or_default();
            text.into_iter()
                .enumerate()
                .map(|(k, t)| (start + k as u64, t))
                .collect()
        };
        lines
            .into_iter()
            .map(|(line, text)| {
                // A hit far along a long line: show the text around it.
                let text = windows.get(&line).cloned().unwrap_or(text);
                let level = {
                    let up = text.get(..text.len().min(200)).unwrap_or("");
                    if up.contains("ERR")
                        || up.contains("FATAL")
                        || up.contains("Exception")
                        || up.contains("FAIL")
                    {
                        Some(danger)
                    } else if up.contains("WRN") || up.contains("WARN") {
                        Some(warning)
                    } else {
                        None
                    }
                };
                let is_hit = !only && hits.binary_search(&line).is_ok();
                let weak = weak.clone();
                h_flex()
                    .id(("log-row", line as usize))
                    .w_full()
                    .h(px(row_h))
                    .items_center()
                    .cursor_pointer()
                    .when(selected == Some(line), |el| el.bg(sel_bg))
                    .when(is_hit && selected != Some(line), |el| {
                        el.bg(hit_bg.opacity(0.18))
                    })
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(v) = this.log_mut(id) {
                                v.selected = Some(line);
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .w(gutter)
                            .flex_shrink_0()
                            .pr_3()
                            .text_right()
                            .text_color(muted)
                            .child((line + 1).to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(level.unwrap_or(fg))
                            .child(text),
                    )
            })
            .collect::<Vec<_>>()
    })
    .track_scroll(&v.scroll)
    .size_full()
    .font_family(mono)
    .text_size(font);

    // No per-frame repaint while indexing or searching: both repaint on their own at most
    // every ~100 ms. Asking for every frame (120 a second) made macOS grow the window's
    // drawable pool to its maximum and keep it (~50 MB more than the editor).
    let _ = window;

    v_flex()
        .size_full()
        .child(info)
        .child(search)
        .children(bookmarks)
        .child(div().flex_1().min_h_0().child(if rows == 0 && v.indexing {
            div()
                .p_4()
                .text_sm()
                .text_color(muted)
                .child("Reading…")
                .into_any_element()
        } else if rows == 0 && only && v.searching {
            div()
                .p_4()
                .text_sm()
                .text_color(muted)
                .child("Searching…")
                .into_any_element()
        } else if rows == 0 && only {
            div()
                .p_4()
                .text_sm()
                .text_color(muted)
                .child("No matching lines.")
                .into_any_element()
        } else {
            list.into_any_element()
        }))
        .into_any_element()
}

#[cfg(test)]
mod long_line_tests {
    #[test]
    fn a_long_line_opens_in_the_viewer() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("min.json");
        std::fs::write(&one, format!("[{}1]", "1,".repeat(700_000))).unwrap();
        assert!(super::should_open_as_large(&one, std::fs::metadata(&one).unwrap().len()));
        let lines = dir.path().join("lines.json");
        std::fs::write(&lines, format!("[{}1]", "1,\n".repeat(700_000))).unwrap();
        assert!(!super::should_open_as_large(&lines, std::fs::metadata(&lines).unwrap().len()));
    }
}
