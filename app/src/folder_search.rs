//! Find in Folder: a tab that searches every text file under a folder with
//! ripgrep's libraries (`np-grep`), at background priority on at most 4
//! threads, with live progress and Stop. Closing the tab stops the search.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::*;
use np_grep::{FileHits, Options, Progress, Summary};

use crate::workspace::{TabItem, Workspace};

/// A search in progress.
pub struct Running {
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    started: Instant,
}

/// One line of the results list.
#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Hit(usize, usize),
}

pub struct SearchView {
    pub id: u64,
    pub query: Entity<InputState>,
    pub folder: Entity<InputState>,
    pub include: Entity<InputState>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    running: Option<Running>,
    /// Folder of the last search (results show paths relative to it).
    root: PathBuf,
    results: Rc<Vec<FileHits>>,
    rows: Rc<Vec<Row>>,
    summary: Option<Summary>,
    error: Option<String>,
    threads: usize,
    _poll: Task<()>,
    _subs: Vec<Subscription>,
}

impl Drop for SearchView {
    /// Closing the tab stops its search.
    fn drop(&mut self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn rows_for(results: &[FileHits]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (f, file) in results.iter().enumerate() {
        rows.push(Row::File(f));
        rows.extend((0..file.hits.len()).map(|h| Row::Hit(f, h)));
    }
    rows
}

impl Workspace {
    fn search_view_mut(&mut self) -> Option<&mut SearchView> {
        self.tabs.iter_mut().find_map(|t| match t {
            TabItem::Search(v) => Some(v),
            _ => None,
        })
    }

    /// Open Find in Folder (or bring it to the front), searching `folder`, or
    /// the current file's folder, or the first folder in the sidebar.
    pub(crate) fn open_folder_search(
        &mut self,
        folder: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = folder
            .or_else(|| self.active_doc().and_then(|d| d.path.as_deref()?.parent().map(PathBuf::from)))
            .or_else(|| self.folders.first().map(|f| f.root.clone()));
        // Text selected in the editor becomes the query.
        let selected = self.active_doc().map(|d| {
            let s = d.editor.read(cx);
            let r = s.selected_range();
            s.text().slice(r).to_string()
        });
        let selected = selected.filter(|s| !s.is_empty() && !s.contains('\n') && s.len() < 200);

        if let Some(ix) = self.tabs.iter().position(|t| matches!(t, TabItem::Search(_))) {
            if let TabItem::Search(v) = &self.tabs[ix] {
                let (q, f) = (v.query.clone(), v.folder.clone());
                if let Some(folder) = folder {
                    f.update(cx, |s, cx| s.set_value(folder.display().to_string(), window, cx));
                }
                if let Some(text) = selected {
                    q.update(cx, |s, cx| s.set_value(text, window, cx));
                }
                q.update(cx, |s, cx| s.focus(window, cx));
            }
            self.activate(ix, window, cx);
            return;
        }

        let mut input = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let query = input("Search for…", cx);
        let folder_input = input("Folder", cx);
        let include = input("Files, e.g. *.config, *.json", cx);
        if let Some(folder) = &folder {
            folder_input.update(cx, |s, cx| s.set_value(folder.display().to_string(), window, cx));
        }
        if let Some(text) = selected {
            query.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        // Enter in any field starts the search.
        let subs = [&query, &folder_input, &include]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.folder_search_start(window, cx);
                    }
                })
            })
            .collect();
        let id = self.alloc_id();
        let view = SearchView {
            id,
            query: query.clone(),
            folder: folder_input,
            include,
            regex: false,
            case_sensitive: false,
            whole_word: false,
            running: None,
            root: PathBuf::new(),
            results: Rc::new(Vec::new()),
            rows: Rc::new(Vec::new()),
            summary: None,
            error: None,
            threads: np_grep::default_threads(),
            _poll: Task::ready(()),
            _subs: subs,
        };
        self.tabs.push(TabItem::Search(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
        query.update(cx, |s, cx| s.focus(window, cx));
    }

    pub(crate) fn folder_search_start(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.search_view_mut() else { return };
        if let Some(r) = v.running.take() {
            r.cancel.store(true, Ordering::Relaxed);
        }
        let root = PathBuf::from(v.folder.read(cx).value().trim().to_string());
        let mut opts = Options::new(
            root.clone(),
            np_search::Query {
                pattern: v.query.read(cx).value().to_string(),
                regex: v.regex,
                case_sensitive: v.case_sensitive,
                whole_word: v.whole_word,
            },
        );
        opts.include = v
            .include
            .read(cx)
            .value()
            .split([',', ';', ' '])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        v.threads = opts.threads;
        v.root = root;
        v.results = Rc::new(Vec::new());
        v.rows = Rc::new(Vec::new());
        v.summary = None;
        v.error = None;

        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let found: Arc<Mutex<Vec<FileHits>>> = Arc::default();
        let done: Arc<Mutex<Option<Result<Summary, String>>>> = Arc::default();
        {
            let (cancel, progress, found, done) = (cancel.clone(), progress.clone(), found.clone(), done.clone());
            // Its own thread: the app's worker pool stays free, and the search
            // threads lower their own priority.
            let spawned = std::thread::Builder::new().name("find-in-folder".into()).spawn(move || {
                let r = np_grep::search(&opts, &cancel, &progress, &|f| {
                    if let Ok(mut q) = found.lock() {
                        q.push(f);
                    }
                });
                if let Ok(mut d) = done.lock() {
                    *d = Some(r);
                }
            });
            if let Err(e) = spawned {
                v.error = Some(e.to_string());
                cx.notify();
                return;
            }
        }
        v.running = Some(Running {
            cancel,
            progress,
            started: Instant::now(),
        });
        let id = v.id;
        // Bring new results in at most 10 times a second.
        v._poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let finished = done.lock().ok().and_then(|mut d| d.take());
                let batch: Vec<FileHits> = found.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
                let keep_going = this.update(cx, |this, cx| {
                    let Some(v) = this.search_view_mut().filter(|v| v.id == id) else {
                        return false;
                    };
                    if !batch.is_empty() {
                        Rc::make_mut(&mut v.results).extend(batch);
                        v.rows = Rc::new(rows_for(&v.results));
                    }
                    if let Some(result) = finished {
                        v.running = None;
                        match result {
                            Ok(summary) => {
                                // Final order: by path.
                                Rc::make_mut(&mut v.results).sort_by(|a, b| a.path.cmp(&b.path));
                                v.rows = Rc::new(rows_for(&v.results));
                                v.summary = Some(summary);
                            }
                            Err(e) => v.error = Some(e),
                        }
                        cx.notify();
                        return false;
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
        });
        cx.notify();
    }

    /// Probe: search for `query`, print the result line when done, then finish.
    pub(crate) fn probe_folder_search(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.search_view_mut() {
            let input = v.query.clone();
            input.update(cx, |s, cx| s.set_value(query, window, cx));
        }
        self.folder_search_start(window, cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let done = this
                    .update(cx, |this, _| {
                        let v = this.search_view_mut()?;
                        if v.running.is_some() {
                            return None;
                        }
                        Some(match (&v.summary, &v.error) {
                            (Some(s), _) => format!(
                                "find_folder hits={} files_with_hits={} files={} skipped={} ms={} threads={}",
                                s.hits,
                                s.files_with_hits,
                                s.files,
                                s.skipped,
                                s.elapsed.as_millis(),
                                s.threads
                            ),
                            (_, Some(e)) => format!("find_folder error={e}"),
                            _ => "find_folder none".into(),
                        })
                    })
                    .ok()
                    .flatten();
                if let Some(line) = done {
                    println!("{line}");
                    let _ = this.update(cx, |_, cx| Workspace::probe_finish(cx));
                    break;
                }
            }
        })
        .detach();
    }

    fn folder_search_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.search_view_mut().and_then(|v| v.running.as_ref()) {
            r.cancel.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    fn folder_search_toggle(&mut self, which: u8, cx: &mut Context<Self>) {
        if let Some(v) = self.search_view_mut() {
            match which {
                0 => v.case_sensitive = !v.case_sensitive,
                1 => v.whole_word = !v.whole_word,
                _ => v.regex = !v.regex,
            }
        }
        cx.notify();
    }

    fn folder_search_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Search This Folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(v) = this.search_view_mut() {
                    let input = v.folder.clone();
                    input.update(cx, |s, cx| s.set_value(dir.display().to_string(), window, cx));
                }
            });
        })
        .detach();
    }
}

fn number(n: u64) -> String {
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

/// The tab's content.
pub fn render_folder_search(v: &SearchView, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let toggle = |id: &'static str, label: &'static str, tip: &'static str, on: bool, which: u8, cx: &mut Context<Workspace>| {
        Button::new(id)
            .label(label)
            .small()
            .ghost()
            .selected(on)
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, _, cx| this.folder_search_toggle(which, cx)))
    };
    let running = v.running.is_some();
    let go = if running {
        Button::new("fs-stop")
            .icon(IconName::Square)
            .label("Stop")
            .small()
            .on_click(cx.listener(|this, _, _, cx| this.folder_search_stop(cx)))
    } else {
        Button::new("fs-go")
            .icon(IconName::Search)
            .label("Search")
            .small()
            .primary()
            .on_click(cx.listener(|this, _, window, cx| this.folder_search_start(window, cx)))
    };

    let status: String = if let Some(r) = &v.running {
        let p = &r.progress;
        format!(
            "Searching… {} files · {} hits · {:.1} s",
            number(p.files.load(Ordering::Relaxed)),
            number(p.hits.load(Ordering::Relaxed)),
            r.started.elapsed().as_secs_f32()
        )
    } else if let Some(e) = &v.error {
        e.clone()
    } else if let Some(s) = &v.summary {
        let mut t = format!(
            "{} hits in {} files · {} files searched in {:.2} s",
            number(s.hits),
            number(s.files_with_hits),
            number(s.files),
            s.elapsed.as_secs_f32()
        );
        if s.skipped > 0 {
            t.push_str(&format!(" · {} skipped (over 64 MB or unreadable)", number(s.skipped)));
        }
        if s.truncated {
            t.push_str(" · stopped at 5,000 hits: narrow the search");
        }
        if s.cancelled {
            t.push_str(" · stopped");
        }
        t
    } else {
        String::new()
    };
    let status_color = if v.error.is_some() { theme.danger } else { theme.muted_foreground };

    let header = v_flex()
        .flex_shrink_0()
        .px_4()
        .py_3()
        .gap_2()
        .border_b_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::Search).small().text_color(theme.muted_foreground))
                .child(div().flex_1().child(Input::new(&v.query).small().cleanable(true)))
                .child(toggle("fs-case", "Aa", "Match case", v.case_sensitive, 0, cx))
                .child(toggle("fs-word", "ab", "Whole word", v.whole_word, 1, cx))
                .child(toggle("fs-regex", ".*", "Regular expression", v.regex, 2, cx))
                .child(go),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .pl(px(22.))
                .child(div().flex_1().child(Input::new(&v.folder).small()))
                .child(
                    Button::new("fs-browse")
                        .icon(IconName::FolderOpen)
                        .small()
                        .ghost()
                        .tooltip("Choose folder…")
                        .on_click(cx.listener(|this, _, window, cx| this.folder_search_browse(window, cx))),
                )
                .child(div().w(px(300.)).child(Input::new(&v.include).small())),
        )
        .child(
            h_flex()
                .pl(px(22.))
                .gap_2()
                .text_xs()
                .child(div().flex_1().text_color(status_color).child(status))
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(format!("Low priority · {} threads", v.threads)),
                ),
        );

    let body: AnyElement = if v.rows.is_empty() {
        let text = if running {
            ""
        } else if v.summary.is_some() {
            "No matches."
        } else {
            "Searches every text file under the folder. Binary files, .git and node_modules are skipped."
        };
        div()
            .p_6()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(text)
            .into_any_element()
    } else {
        let rows = v.rows.clone();
        let files = v.results.clone();
        let root = v.root.clone();
        let view = cx.entity();
        let highlight = HighlightStyle {
            background_color: Some(theme.warning.opacity(0.28)),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        uniform_list("fs-results", rows.len(), move |range, _, _| {
            range
                .map(|i| match rows[i] {
                    Row::File(f) => {
                        let file = &files[f];
                        h_flex()
                            .id(("fs-file", i))
                            .h(px(26.))
                            .px_4()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(IconName::File).xsmall().text_color(theme.muted_foreground))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(np_grep::relative(&root, &file.path).into_owned()),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .rounded(px(8.))
                                    .bg(theme.muted)
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(file.hits.len().to_string()),
                            )
                            .into_any_element()
                    }
                    Row::Hit(f, h) => {
                        let file = &files[f];
                        let hit = &file.hits[h];
                        let (path, line) = (file.path.clone(), hit.line);
                        let view = view.clone();
                        let ranges: Vec<(Range<usize>, HighlightStyle)> =
                            hit.ranges.iter().map(|r| (r.clone(), highlight)).collect();
                        h_flex()
                            .id(("fs-hit", i))
                            .h(px(24.))
                            .pl(px(40.))
                            .pr_4()
                            .gap_3()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.sidebar_accent))
                            .on_click(move |_, window, cx| {
                                let path = path.clone();
                                view.update(cx, |this, cx| {
                                    this.open_at(path, line.saturating_sub(1) as usize, window, cx)
                                });
                            })
                            .child(
                                div()
                                    .w(px(48.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.muted_foreground)
                                    .child(line.to_string()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(StyledText::new(hit.text.clone()).with_highlights(ranges)),
                            )
                            .into_any_element()
                    }
                })
                .collect()
        })
        .size_full()
        .into_any_element()
    };

    v_flex()
        .size_full()
        .child(header)
        .child(div().flex_1().min_h_0().child(body))
        .into_any_element()
}
