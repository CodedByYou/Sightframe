//! A compare tab: two sides (open tabs, a file, or a snapshot), optionally
//! narrowed to one section, with ignore rules. Key-level changes on top, the
//! line diff below. Sides that are open tabs stay live and can receive values.
//!
//! Comparing blocks: *Compare Section With…* narrows a compare to the section
//! at the caret (the innermost JSON object or XML element), found again by
//! path in the other file. Two blocks picked by hand (*Select Block for
//! Compare*, then *Compare with Selected Block*) compare as the same section
//! when both are whole sections with the same path, and otherwise as plain
//! text, without the key list.

use gpui_kit::component::diff::{Diff, DiffFile, DiffLinePosition, DiffMode, DiffSide, DiffSpanHighlight, DiffState};
use gpui_kit::*;
use np_core::FileKind;
use np_diff::{Change, StructuralError, Structure};
use regex::Regex;

use crate::settings::Settings;
use crate::workspace::{TabItem, Workspace};
use gpui_kit::component::{WindowExt as _, v_flex};

/// Changed byte ranges in an old and a new value.
pub type WordRuns = (Vec<std::ops::Range<usize>>, Vec<std::ops::Range<usize>>);

/// A block picked with *Select Block for Compare*, waiting for its other side.
#[derive(Clone, Debug)]
pub struct PickedBlock {
    pub doc: u64,
    pub title: String,
    /// The file name and lines, for messages.
    pub short: String,
    pub text: String,
    /// The section it is, when it is exactly one whole section.
    pub section: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Side {
    pub title: String,
    /// The open tab this side shows, if any. Such sides follow edits and can
    /// receive copied values.
    pub doc: Option<u64>,
    pub text: String,
}

pub struct CompareView {
    pub id: u64,
    pub file_name: String,
    pub kind: FileKind,
    pub left: Side,
    pub right: Side,
    /// Narrow everything to this section (`ConnectionStrings`,
    /// `configuration/appSettings`).
    pub section: Option<String>,
    pub sections: Vec<String>,
    pub diff: Option<Entity<DiffState>>,
    pub identical: bool,
    pub parse_error: Option<String>,
    pub changes: Option<Vec<Change>>,
    pub structure_error: Option<String>,
    pub added: usize,
    pub removed: usize,
    pub hidden_lines: usize,
    pub split: bool,
    pub show_ignored: bool,
    /// Two blocks of text, not files: no key list and no copying.
    pub text_only: bool,
    /// The section is missing from a side: what to tell the user instead of
    /// showing a diff.
    pub missing: Option<String>,
    /// Changed words in edited lines, painted strongly over the line colour.
    pub words: Vec<np_diff::WordChange>,
    /// The diff's file path, which line positions refer to.
    pub diff_path: Option<SharedString>,
    /// Long lines wrap instead of scrolling sideways.
    pub wrap: bool,
    /// Changed words in the old and new value of each changed setting, by
    /// path (raw values; not shown for masked ones).
    pub value_runs: std::collections::HashMap<String, WordRuns>,
}

impl CompareView {
    pub fn new(
        id: u64,
        file_name: &str,
        kind: FileKind,
        left: Side,
        right: Side,
        settings: &Settings,
        cx: &mut App,
    ) -> Self {
        Self::new_with(id, file_name, kind, left, right, None, false, settings, cx)
    }

    /// Like `new`, narrowed to `section`, or comparing two blocks of text
    /// (`text_only`).
    #[allow(clippy::too_many_arguments)]
    pub fn new_with(
        id: u64,
        file_name: &str,
        kind: FileKind,
        left: Side,
        right: Side,
        section: Option<String>,
        text_only: bool,
        settings: &Settings,
        cx: &mut App,
    ) -> Self {
        let mut view = Self {
            id,
            file_name: file_name.to_string(),
            kind,
            left,
            right,
            section,
            sections: Vec::new(),
            diff: None,
            identical: false,
            parse_error: None,
            changes: None,
            structure_error: None,
            added: 0,
            removed: 0,
            hidden_lines: 0,
            split: true,
            show_ignored: false,
            text_only,
            missing: None,
            words: Vec::new(),
            diff_path: None,
            wrap: true,
            value_runs: Default::default(),
        };
        view.recompute(settings, cx);
        view
    }

    fn in_section(&self, path: &str) -> bool {
        let Some(section) = &self.section else {
            return true;
        };
        let sep = if self.kind == FileKind::Xml { '/' } else { ':' };
        let (p, s) = (path.to_lowercase(), section.to_lowercase());
        p == s || p.starts_with(&format!("{s}{sep}"))
    }

    /// One side's text restricted to the current section, or `None` when the
    /// side has no such section.
    fn scoped(&self, text: &str) -> Option<String> {
        let Some(section) = &self.section else {
            return Some(text.to_string());
        };
        let range = match self.kind {
            FileKind::Json => np_formats::json::block_span(text, section),
            FileKind::Xml => np_formats::xml::element_span(text, section),
            FileKind::Yaml | FileKind::Other => return Some(text.to_string()),
        }?;
        Some(block_text(text, range))
    }

    pub fn recompute(&mut self, settings: &Settings, cx: &mut App) {
        let list = |t: &str| match self.kind {
            FileKind::Json => np_formats::json::sections(t),
            FileKind::Xml => np_formats::xml::sections(t),
            FileKind::Yaml | FileKind::Other => Vec::new(),
        };
        let mut sections = list(&self.left.text);
        for s in list(&self.right.text) {
            if !sections.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
                sections.push(s);
            }
        }
        self.sections = sections;

        let (l, r) = (self.scoped(&self.left.text), self.scoped(&self.right.text));
        self.missing = match (&l, &r, &self.section) {
            (None, None, Some(s)) => Some(format!("Neither side has {s}.")),
            (None, _, Some(s)) => Some(format!("{s} is not in {}.", self.left.title)),
            (_, None, Some(s)) => Some(format!("{s} is not in {}.", self.right.title)),
            _ => None,
        };
        let (mut l, mut r) = (l.unwrap_or_default(), r.unwrap_or_default());
        let rules: Vec<Regex> = settings
            .ignore_lines
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        let mut hidden = 0;
        if !rules.is_empty() {
            let mut strip = |t: &str| {
                t.split('\n')
                    .filter(|line| {
                        let hide = rules.iter().any(|re| re.is_match(line));
                        hidden += usize::from(hide);
                        !hide
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            l = strip(&l);
            r = strip(&r);
        }
        self.hidden_lines = hidden;

        self.identical = l == r;
        let line = np_diff::line_diff(&l, &r);
        self.added = line.added;
        self.removed = line.removed;
        self.parse_error = None;
        self.words.clear();
        let files = match np_diff::full_context_patch_and_words(&l, &r, &self.file_name) {
            None => Vec::new(),
            Some((patch, words)) => match DiffFile::parse(&patch) {
                Ok(files) => {
                    self.words = words;
                    let lang = np_core::highlight_language(
                        Some(std::path::Path::new(&self.file_name)),
                        self.kind,
                    );
                    files
                        .into_iter()
                        .map(|f| f.with_language(lang.to_string()))
                        .collect()
                }
                Err(e) => {
                    self.parse_error = Some(format!("{e:?}"));
                    Vec::new()
                }
            },
        };
        self.diff_path = files.first().map(|f| f.path().clone());
        match &self.diff {
            Some(d) => d.update(cx, |d, cx| d.set_files(files, cx)),
            None => {
                let mode = if self.split {
                    DiffMode::Split
                } else {
                    DiffMode::Unified
                };
                self.diff = Some(cx.new(|cx| {
                    DiffState::new(files, cx)
                        .with_mode(mode)
                        .with_context_lines(Some(4))
                        // Changed words come from `words` (which leave
                        // indentation alone), not the view's own fainter marks.
                        .with_inline_unit(None)
                }))
            }
        }

        let structure = match self.kind {
            _ if self.text_only => None,
            FileKind::Json => Some(Structure::Json),
            FileKind::Xml => Some(Structure::Xml),
            FileKind::Yaml => Some(Structure::Yaml),
            FileKind::Other => None,
        };
        self.changes = None;
        self.value_runs.clear();
        self.structure_error = None;
        if let Some(structure) = structure {
            match np_diff::structural_diff(structure, &self.left.text, &self.right.text) {
                Ok(changes) => {
                    let changes: Vec<Change> = changes.into_iter().filter(|c| self.in_section(c.path())).collect();
                    for c in changes.iter().take(400) {
                        if let Change::Changed { path, old, new, .. } = c {
                            self.value_runs.insert(path.clone(), np_diff::changed_runs(old, new));
                        }
                    }
                    self.changes = Some(changes);
                }
                Err(StructuralError::Left(i)) => {
                    self.structure_error = Some(format!(
                        "Left side does not parse (line {}): {}",
                        i.line + 1,
                        i.message
                    ))
                }
                Err(StructuralError::Right(i)) => {
                    self.structure_error = Some(format!(
                        "Right side does not parse (line {}): {}",
                        i.line + 1,
                        i.message
                    ))
                }
            }
        }
    }

    pub fn set_split(&mut self, split: bool, cx: &mut App) {
        self.split = split;
        if let Some(diff) = &self.diff {
            diff.update(cx, |d, cx| {
                d.set_mode(
                    if split {
                        DiffMode::Split
                    } else {
                        DiffMode::Unified
                    },
                    cx,
                )
            });
        }
    }

    pub fn diff_element(&self, cx: &App) -> Option<Diff> {
        use gpui_kit::component::ActiveTheme as _;
        let theme = cx.theme();
        // Stronger than the view's own word tint, so `false` → `true` stands
        // out on a long line.
        let (removed, added) = (theme.danger.opacity(0.45), theme.success.opacity(0.45));
        let spans: Vec<DiffSpanHighlight> = match &self.diff_path {
            Some(path) => self
                .words
                .iter()
                .flat_map(|w| {
                    let left = w.left.iter().map(move |r| {
                        DiffSpanHighlight::new(DiffLinePosition::new(path.clone(), DiffSide::Original, w.left_line + 1), r.clone())
                            .with_background(removed)
                    });
                    let right = w.right.iter().map(move |r| {
                        DiffSpanHighlight::new(DiffLinePosition::new(path.clone(), DiffSide::Modified, w.right_line + 1), r.clone())
                            .with_background(added)
                    });
                    left.chain(right).collect::<Vec<_>>()
                })
                .collect(),
            None => Vec::new(),
        };
        self.diff.as_ref().map(|d| {
            Diff::new(d)
                .line_number(true)
                .syntax_highlight(true)
                .soft_wrap(self.wrap)
                .span_highlights(spans)
        })
    }
}

/// The text of a block at `range`, from the start of its line when only
/// indentation comes before it, with the indentation its lines share removed:
/// the same section at different depths in two files then lines up.
pub fn block_text(text: &str, range: std::ops::Range<usize>) -> String {
    let line_start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let whole_line = text[line_start..range.start].trim().is_empty();
    let start = if whole_line { line_start } else { range.start };
    // Ends with a newline, like a file, so the diff has no "No newline at
    // end of file" note.
    dedent(&text[start..range.end], !whole_line) + "\n"
}

/// Remove the indentation shared by the non-blank lines of `block`.
/// `first_is_partial`: the first line starts mid-line, so its own
/// indentation does not count.
fn dedent(block: &str, first_is_partial: bool) -> String {
    let lines: Vec<&str> = block.split('\n').collect();
    let indent = |l: &str| l.len() - l.trim_start_matches([' ', '\t']).len();
    let common = lines
        .iter()
        .enumerate()
        .filter(|(i, l)| !(first_is_partial && *i == 0) && !l.trim().is_empty())
        .map(|(_, l)| indent(l))
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if first_is_partial && i == 0 {
                l.to_string()
            } else {
                l.get(common.min(indent(l))..).unwrap_or("").to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A selection without the whitespace around it: a selection through the end
/// of a line, or from the end of the previous one, picks the same block as
/// one that stops at the text.
fn trim_selection(text: &str, sel: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let t = &text[sel.clone()];
    let start = sel.start + (t.len() - t.trim_start().len());
    start..start + t.trim().len()
}

/// The section a selection or caret stands for: the innermost JSON object
/// (or array) or XML element holding it, as a path (`""` for the whole file)
/// and its block range, and whether the selection is exactly that block
/// (ignoring surrounding whitespace and a trailing comma).
pub fn section_at(kind: FileKind, text: &str, selection: std::ops::Range<usize>) -> Option<(String, std::ops::Range<usize>, bool)> {
    let sel = &text[selection.clone()];
    let lead = sel.len() - sel.trim_start().len();
    let trimmed = sel.trim().trim_end_matches(',').trim_end();
    let tight = selection.start + lead..selection.start + lead + trimmed.len();
    let (path, block) = match kind {
        FileKind::Json => np_formats::json::block_at(text, tight.clone()),
        FileKind::Xml => np_formats::xml::element_at(text, tight.clone()),
        FileKind::Yaml | FileKind::Other => None,
    }?;
    let exact = selection.is_empty() || block == tight;
    Some((path, block, exact))
}

impl Workspace {
    /// NOTEPADPRO_PROBE_COMPARE, with two files open (first tab A, active tab
    /// B): `section:NEEDLE` compares the section at NEEDLE in B with A;
    /// `block:A1..A2|B1..B2` picks A from A1 to the end of A2, then compares
    /// it with B1..B2 in B. Prints what the compare tab shows.
    pub(crate) fn probe_compare(&mut self, spec: &str, window: &mut Window, cx: &mut Context<Self>) {
        let docs: Vec<u64> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) => Some(d.id),
                _ => None,
            })
            .collect();
        let (Some(&a), Some(b)) = (docs.first(), self.active_doc().map(|d| d.id)) else {
            println!("compare=needs two files");
            return;
        };
        let text = |id: u64, cx: &App| self.doc(id).map(|d| d.text(cx)).unwrap_or_default();
        let span = |t: &str, spec: &str| -> Option<std::ops::Range<usize>> {
            let (s, e) = spec.split_once("..")?;
            let start = t.find(s)?;
            let end = start + t[start..].find(e)? + e.len();
            Some(start..end)
        };
        // `…;nowrap`: turn Wrap off afterwards.
        let (spec, nowrap) = match spec.strip_suffix(";nowrap") {
            Some(s) => (s, true),
            None => (spec, false),
        };
        if let Some(needle) = spec.strip_prefix("dialog:") {
            // The Compare Section With… dialog, as the menu opens it.
            let tb = text(b, cx);
            let Some(at) = tb.find(needle) else {
                println!("compare=needle not found");
                return;
            };
            if let Some(d) = self.doc(b) {
                d.editor.update(cx, |s, cx| s.set_selected_range(at..at, cx));
            }
            self.compare_section_dialog(window, cx);
            println!("compare=dialog");
            Self::probe_finish(cx);
            return;
        }
        if let Some(needle) = spec.strip_prefix("section:") {
            let tb = text(b, cx);
            let Some(at) = tb.find(needle) else {
                println!("compare=needle not found");
                return;
            };
            let kind = self.doc(b).map(|d| d.kind).unwrap_or(FileKind::Other);
            let path = section_at(kind, &tb, at..at).map(|(p, _, _)| p);
            self.compare_docs_section(a, b, path, window, cx);
        } else if let Some((sa, sb)) = spec.strip_prefix("block:").and_then(|s| s.split_once('|')) {
            let (Some(ra), Some(rb)) = (span(&text(a, cx), sa), span(&text(b, cx), sb)) else {
                println!("compare=needle not found");
                return;
            };
            self.pick_block_in(a, ra, window, cx);
            self.compare_picked_with(b, rb, window, cx);
        }
        if nowrap && let Some(TabItem::Compare(c)) = self.tabs.last_mut() {
            c.wrap = false;
        }
        if let Some(TabItem::Compare(c)) = self.tabs.last() {
            let keys: Vec<&str> = c.changes.iter().flatten().map(|ch| ch.path()).collect();
            println!(
                "compare section={:?} text_only={} identical={} added={} removed={} keys={keys:?} missing={:?} left={:?} right={:?}",
                c.section, c.text_only, c.identical, c.added, c.removed, c.missing, c.left.title, c.right.title
            );
        }
        Self::probe_finish(cx);
    }
}

/// `title`, or `title` with the lines a block covers.
fn lines_title(title: &str, text: &str, range: &std::ops::Range<usize>) -> String {
    let first = text[..range.start].matches('\n').count() + 1;
    let last = first + text[range.clone()].trim_end().matches('\n').count();
    if first == last {
        format!("{title}, line {first}")
    } else {
        format!("{title}, lines {first}\u{2013}{last}")
    }
}

impl Workspace {
    /// The active document's id, kind, text and selection.
    fn active_selection(&self, cx: &App) -> Option<(u64, FileKind, String, std::ops::Range<usize>)> {
        let d = self.active_doc()?;
        Some((d.id, d.kind, d.text(cx), d.editor.read(cx).selected_range()))
    }

    /// *Compare Section With…*: pick another tab or file and compare the
    /// section at the caret (or around the selection) with the same section
    /// there.
    pub(crate) fn compare_section_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::Sizable as _;
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        let Some((current, kind, text, sel)) = self.active_selection(cx) else {
            return;
        };
        let Some((path, _, _)) = section_at(kind, &text, sel) else {
            self.notify_info(
                "Put the caret inside a JSON object or an XML element first (the file has to parse).",
                window,
                cx,
            );
            return;
        };
        let others: Vec<(u64, String)> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                TabItem::Doc(d) if d.id != current && d.kind == kind => Some((
                    d.id,
                    d.path
                        .as_deref()
                        .map(np_core::display_path)
                        .unwrap_or_else(|| d.file_name()),
                )),
                _ => None,
            })
            .collect();
        let label = if path.is_empty() { "the whole file".to_string() } else { path.clone() };
        let ws = cx.entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let mut list = v_flex().gap_1();
            for (id, title) in &others {
                let (id, ws, path) = (*id, ws.clone(), path.clone());
                list = list.child(
                    Button::new(("cmp-sec", id as usize))
                        .ghost()
                        .small()
                        .label(title.clone())
                        .on_click(move |_, window, cx| {
                            ws.update(cx, |this, cx| {
                                this.compare_docs_section(id, current, Some(path.clone()), window, cx)
                            });
                            window.close_dialog(cx);
                        }),
                );
            }
            let (ws, path) = (ws.clone(), path.clone());
            list = list.child(
                Button::new("cmp-sec-file")
                    .ghost()
                    .small()
                    .label("Other file\u{2026}")
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        ws.update(cx, |this, cx| this.compare_section_with_file(current, path.clone(), window, cx));
                    }),
            );
            dialog.title(format!("Compare {label} with\u{2026}")).child(list)
        });
    }

    fn compare_section_with_file(&mut self, current: u64, path: String, window: &mut Window, cx: &mut Context<Self>) {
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
            let Some(file) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(other) = this.open_path(file, window, cx) {
                    this.compare_docs_section(other, current, Some(path), window, cx);
                }
            });
        })
        .detach();
    }

    /// Open two files as tabs (both editable) and compare them, `left`
    /// first. Pick a section in the compare tab's section bar.
    pub(crate) fn compare_paths(&mut self, left: std::path::PathBuf, right: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(r) = self.open_path(right, window, cx) else { return };
        let Some(l) = self.open_path(left, window, cx) else { return };
        self.compare_docs_section(l, r, None, window, cx);
    }

    /// Compare two open documents, narrowed to `section` (`None` or `""`:
    /// the whole file).
    pub(crate) fn compare_docs_section(
        &mut self,
        left_id: u64,
        right_id: u64,
        section: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(l), Some(r)) = (self.side_of(left_id, cx), self.side_of(right_id, cx)) else {
            return;
        };
        let Some(d) = self.doc(right_id) else { return };
        let (name, kind) = (d.file_name(), d.kind);
        let section = section.filter(|s| !s.is_empty());
        self.push_compare(&name, kind, l, r, section, false, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_compare(
        &mut self,
        name: &str,
        kind: FileKind,
        left: Side,
        right: Side,
        section: Option<String>,
        text_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.alloc_id();
        let view = CompareView::new_with(id, name, kind, left, right, section, text_only, &self.settings, cx);
        if view.missing.is_none() && view.identical {
            let what = match &view.section {
                Some(s) => format!("No differences: {s} is identical on both sides."),
                None => "No differences: both sides are identical.".to_string(),
            };
            self.notify_info(what, window, cx);
        }
        self.tabs.push(TabItem::Compare(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
    }

    /// The block a selection in `doc` stands for: the selected text (or the
    /// section at the caret when nothing is selected), its title, and the
    /// section it is when it is exactly one.
    fn block_of(&self, doc: u64, sel: std::ops::Range<usize>, cx: &App) -> Option<PickedBlock> {
        let d = self.doc(doc)?;
        let (kind, text) = (d.kind, d.text(cx));
        let title = self.side_of(doc, cx)?.title;
        let sel = trim_selection(&text, sel);
        let section = section_at(kind, &text, sel.clone());
        let (range, section) = match (sel.is_empty(), section) {
            (true, Some((path, block, _))) => (block, Some(path)),
            (true, None) => return None,
            (false, Some((path, _, true))) => (sel, Some(path)),
            (false, _) => (sel, None),
        };
        Some(PickedBlock {
            doc,
            short: lines_title(&d.file_name(), &text, &range),
            title: lines_title(&title, &text, &range),
            text: block_text(&text, range),
            section: section.filter(|s| !s.is_empty()),
        })
    }

    /// *Select Block for Compare*.
    pub(crate) fn pick_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((doc, _, _, sel)) = self.active_selection(cx) else {
            return;
        };
        self.pick_block_in(doc, sel, window, cx);
    }

    pub(crate) fn pick_block_in(&mut self, doc: u64, sel: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        match self.block_of(doc, sel, cx) {
            Some(b) => {
                self.notify_info(
                    format!(
                        "Picked {}. Now select the other block, in this file or another, and choose Compare with Selected Block.",
                        b.short
                    ),
                    window,
                    cx,
                );
                self.compare_block = Some(b);
                cx.notify();
            }
            None => self.notify_info(
                "Select the lines to compare, or put the caret inside a JSON object or an XML element.",
                window,
                cx,
            ),
        }
    }

    /// *Compare with Selected Block*.
    pub(crate) fn compare_with_picked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((doc, _, _, sel)) = self.active_selection(cx) else {
            return;
        };
        self.compare_picked_with(doc, sel, window, cx);
    }

    pub(crate) fn compare_picked_with(&mut self, doc: u64, sel: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picked) = self.compare_block.clone() else {
            self.notify_info("Choose Select Block for Compare on the first block first.", window, cx);
            return;
        };
        let Some(here) = self.block_of(doc, sel, cx) else {
            self.notify_info(
                "Select the lines to compare, or put the caret inside a JSON object or an XML element.",
                window,
                cx,
            );
            return;
        };
        // The same whole section on both sides: a live section compare, with
        // the key list and copying.
        if let (Some(a), Some(b)) = (&picked.section, &here.section)
            && a.eq_ignore_ascii_case(b)
            && self.doc(picked.doc).is_some()
            && picked.doc != doc
        {
            self.compare_docs_section(picked.doc, doc, Some(b.clone()), window, cx);
            return;
        }
        let Some(d) = self.doc(doc) else { return };
        let (name, kind) = (d.file_name(), d.kind);
        let left = Side { title: picked.title, doc: None, text: picked.text };
        let right = Side { title: here.title, doc: None, text: here.text };
        self.push_compare(&name, kind, left, right, None, true, window, cx);
    }
}

/// Copy the value at `path` from `from` into `to`, returning the new text of
/// `to`. JSON copies the raw value (types and nesting kept); XML copies the
/// attribute or text value.
pub fn copy_value(kind: FileKind, from: &str, to: &str, path: &str) -> Result<String, String> {
    match kind {
        FileKind::Json => {
            let entries = np_formats::json::flatten(from).map_err(|i| i.message)?;
            let e = entries
                .iter()
                .rev()
                .find(|e| e.path.eq_ignore_ascii_case(path))
                .ok_or_else(|| format!("{path} is not on the source side"))?;
            np_formats::json::set_value(to, path, &e.raw)
        }
        FileKind::Xml => {
            let entries = np_formats::xml::flatten(from).map_err(|i| i.message)?;
            let e = entries
                .iter()
                .find(|e| e.path == path)
                .ok_or_else(|| format!("{path} is not on the source side"))?;
            np_formats::xml::set_value(to, path, &e.value)
        }
        FileKind::Yaml | FileKind::Other => {
            Err("Copying values works for JSON and XML (YAML is compared, not edited)".into())
        }
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would bring gpui's own `test` macro into scope.
    use super::{block_text, copy_value, section_at, trim_selection};
    use np_core::FileKind;

    #[test]
    fn a_block_lines_up_whatever_its_depth() {
        let a = "{\n  \"Logging\": {\n    \"Level\": 1\n  }\n}";
        let b = "{\n  \"App\": {\n    \"Logging\": {\n      \"Level\": 2\n    }\n  }\n}";
        let ra = np_formats::json::block_span(a, "Logging").unwrap();
        let rb = np_formats::json::block_span(b, "App:Logging").unwrap();
        assert_eq!(block_text(a, ra), "\"Logging\": {\n  \"Level\": 1\n}\n");
        assert_eq!(block_text(b, rb), "\"Logging\": {\n  \"Level\": 2\n}\n");
        // A block that starts mid-line keeps its first line as it is.
        let c = "{ \"X\": {\n      \"Y\": 1\n    } }";
        let rc = np_formats::json::block_span(c, "X").unwrap();
        assert_eq!(block_text(c, rc), "\"X\": {\n  \"Y\": 1\n}\n");
    }

    #[test]
    fn a_selection_is_exact_only_when_it_is_the_whole_block() {
        let x = "<configuration>\n  <appSettings>\n    <add key=\"A\" value=\"1\" />\n  </appSettings>\n</configuration>";
        let start = x.find("<appSettings>").unwrap();
        let end = x.find("</appSettings>").unwrap() + "</appSettings>".len();
        let (path, _, exact) = section_at(FileKind::Xml, x, start - 2..end + 1).unwrap();
        assert_eq!(path, "configuration/appSettings");
        assert!(exact, "surrounding whitespace does not count");
        let (_, _, exact) = section_at(FileKind::Xml, x, start..end - 3).unwrap();
        assert!(!exact, "part of the section");
        let j = "{\n  \"A\": { \"b\": 1 },\n  \"C\": 2\n}";
        let s = j.find("\"A\"").unwrap();
        let e = j.find("},").unwrap() + 2;
        let (path, _, exact) = section_at(FileKind::Json, j, s..e).unwrap();
        assert_eq!((path.as_str(), exact), ("A", true), "a trailing comma does not count");
    }

    #[test]
    fn whitespace_around_a_picked_block_does_not_count() {
        let t = "a\n  <x>\n    <y />\n  </x>\nb\n";
        let tight = t.find("<x>").unwrap()..t.find("</x>").unwrap() + 4;
        // From the end of the line before, through the end of the last line.
        let loose = t.find("a\n").unwrap() + 1..tight.end + 1;
        assert_eq!(trim_selection(t, loose.clone()), tight);
        assert_eq!(block_text(t, trim_selection(t, loose)), block_text(t, tight));
    }

    #[test]
    fn copy_json_value_across() {
        let x = r#"{ "ConnectionStrings": { "Default": "Server=x" }, "Ports": [1, 2] }"#;
        let y = "{\n  \"ConnectionStrings\": {\n    \"Default\": \"Server=y\"\n  }\n}";
        let out = copy_value(FileKind::Json, x, y, "ConnectionStrings:Default").unwrap();
        assert!(out.contains("\"Default\": \"Server=x\""));
        // `Ports` does not exist on the target: array items can't be created.
        assert!(copy_value(FileKind::Json, x, y, "Ports:0").is_err());
    }
}
