//! One open file: its editor, how it was stored on disk, and derived state
//! (dirty flag, health report, flattened keys).

use std::path::{Path, PathBuf};

use gpui_kit::component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::input::{EditorState, Position, RangeDecorationCollection, TabSize};
use gpui_kit::*;
use np_core::{DiskStamp, FileKind, LineEnding, LoadedFile, TextEncoding};
use np_formats::{Entry, Report, Severity};

/// Length plus a hash of a text, fed chunk by chunk so the editor's rope
/// never has to be copied into one string to compare it with the disk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fingerprint {
    len: usize,
    hash: u64,
}

impl Fingerprint {
    pub fn of_chunks<'a>(chunks: impl Iterator<Item = &'a str>) -> Self {
        use std::hash::Hasher;
        // SipHash with fixed keys: `write` is streaming, so chunk
        // boundaries do not change the result.
        let mut h = std::hash::DefaultHasher::new();
        let mut len = 0;
        for c in chunks {
            len += c.len();
            h.write(c.as_bytes());
        }
        Self {
            len,
            hash: h.finish(),
        }
    }

    pub fn of_str(s: &str) -> Self {
        Self::of_chunks(std::iter::once(s))
    }

    pub fn of_rope(rope: &gpui_kit::component::input::Rope) -> Self {
        Self::of_chunks(rope.chunks())
    }
}

pub struct Document {
    pub id: u64,
    pub path: Option<PathBuf>,
    pub editor: Entity<EditorState>,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub mixed_line_endings: bool,
    /// Length and hash of what is on disk (editor form), for dirty
    /// checks without keeping a second full copy of the text.
    pub saved: Fingerprint,
    pub saved_encoding: TextEncoding,
    pub saved_line_ending: LineEnding,
    pub dirty: bool,
    pub stamp: Option<DiskStamp>,
    pub kind: FileKind,
    pub report: Option<Report>,
    pub entries: Vec<Entry>,
    /// The file changed on disk while this tab had unsaved edits.
    pub conflict_on_disk: bool,
    pub soft_wrap: bool,
    /// The user picked the language; don't auto-detect any more.
    pub language_locked: bool,
    /// Our fold ranges (the editor's highlighter only knows `{ }`).
    pub folds: Vec<(usize, usize)>,
    pub find_highlights: Option<RangeDecorationCollection>,
    pub analyze_task: Task<()>,
    pub _subscription: Option<Subscription>,
}

impl Document {
    pub fn new_untitled(id: u64, window: &mut Window, cx: &mut App) -> Self {
        let editor = make_editor(String::new(), "text", window, cx);
        Self {
            id,
            path: None,
            editor,
            encoding: TextEncoding::Utf8,
            line_ending: LineEnding::native(),
            mixed_line_endings: false,
            saved: Fingerprint::of_str(""),
            saved_encoding: TextEncoding::Utf8,
            saved_line_ending: LineEnding::native(),
            dirty: false,
            stamp: None,
            kind: FileKind::Other,
            report: None,
            entries: Vec::new(),
            conflict_on_disk: false,
            soft_wrap: false,
            language_locked: false,
            folds: Vec::new(),
            find_highlights: None,
            analyze_task: Task::ready(()),
            _subscription: None,
        }
    }

    pub fn from_loaded(id: u64, file: LoadedFile, window: &mut Window, cx: &mut App) -> Self {
        let kind = np_core::detect_kind(Some(&file.path), &file.text);
        let lang = np_core::highlight_language(Some(&file.path), kind);
        let saved = Fingerprint::of_str(&file.text);
        let editor = make_editor(file.text, lang, window, cx);
        Self {
            id,
            path: Some(file.path),
            editor,
            encoding: file.encoding,
            line_ending: file.line_ending,
            mixed_line_endings: file.mixed_line_endings,
            saved,
            saved_encoding: file.encoding,
            saved_line_ending: file.line_ending,
            dirty: false,
            stamp: file.stamp,
            kind,
            report: None,
            entries: Vec::new(),
            conflict_on_disk: false,
            soft_wrap: false,
            language_locked: false,
            folds: Vec::new(),
            find_highlights: None,
            analyze_task: Task::ready(()),
            _subscription: None,
        }
    }

    pub fn file_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".into())
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text().to_string()
    }

    pub fn recompute_dirty(&mut self, cx: &App) {
        // Length first (free); hash only when the lengths agree.
        let text_changed = {
            let rope = self.editor.read(cx).text();
            rope.len() != self.saved.len || Fingerprint::of_rope(rope) != self.saved
        };
        self.dirty = text_changed
            || self.encoding != self.saved_encoding
            || self.line_ending != self.saved_line_ending;
    }

    /// Re-detect the kind after Save As or a language change.
    pub fn refresh_kind(&mut self, cx: &mut App) {
        let text = self.text(cx);
        self.kind = np_core::detect_kind(self.path.as_deref(), &text);
        let lang = np_core::highlight_language(self.path.as_deref(), self.kind);
        self.editor
            .update(cx, |state, cx| state.set_highlighter(lang, cx));
    }

    /// Use `syntax` (a highlighter name) and treat the text as `kind`.
    pub fn set_language(&mut self, syntax: &'static str, kind: FileKind, cx: &mut App) {
        self.kind = kind;
        self.language_locked = true;
        self.editor
            .update(cx, |state, cx| state.set_highlighter(syntax, cx));
    }

    /// Mark the current editor text as what is on disk.
    pub fn mark_saved(&mut self, text: &str, stamp: Option<DiskStamp>) {
        self.saved = Fingerprint::of_str(text);
        self.saved_encoding = self.encoding;
        self.saved_line_ending = self.line_ending;
        self.stamp = stamp;
        self.dirty = false;
        self.conflict_on_disk = false;
    }

    /// Push the health report into the editor's inline diagnostics.
    pub fn apply_diagnostics(&self, cx: &mut App) {
        let issues = self
            .report
            .as_ref()
            .map(|r| r.issues.clone())
            .unwrap_or_default();
        self.editor.update(cx, |state, cx| {
            let text = state.text().clone();
            if let Some(set) = state.diagnostics_mut() {
                set.clear();
                set.extend(issues.iter().map(|issue| {
                    let start = Position::new(issue.line as u32, issue.column as u32);
                    let end_offset = issue.range.end.min(text.len());
                    let end = {
                        use gpui_kit::component::input::RopeExt as _;
                        let p = text.offset_to_position(end_offset);
                        if p.line == start.line && p.character > start.character {
                            p
                        } else {
                            Position::new(start.line, start.character + 1)
                        }
                    };
                    let severity = match issue.severity {
                        Severity::Error => DiagnosticSeverity::Error,
                        Severity::Warning => DiagnosticSeverity::Warning,
                        Severity::Info => DiagnosticSeverity::Info,
                    };
                    Diagnostic::new(start..end, issue.message.clone()).with_severity(severity)
                }));
            }
            cx.notify();
        });
    }
}

pub fn make_editor(
    text: String,
    language: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<EditorState> {
    let language = language.to_string();
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language(language)
            .line_number(true)
            .indent_guides(true)
            .tab_size(TabSize {
                tab_size: 2,
                hard_tabs: false,
            })
            .soft_wrap(false)
            .default_value(text)
    })
}

/// Pure analysis, run off the UI thread. For an environment file such as
/// `appsettings.Production.json` the base file is read from disk too, to point
/// out keys that exist only in the override (often a typo).
/// Line ranges the editor can fold: objects/arrays, elements, YAML blocks.
pub fn fold_ranges(kind: FileKind, text: &str) -> Vec<(usize, usize)> {
    match kind {
        FileKind::Json => np_formats::json::fold_ranges(text),
        FileKind::Xml => np_formats::xml::fold_ranges(text),
        FileKind::Yaml => np_formats::yaml::fold_ranges(text),
        FileKind::Other => Vec::new(),
    }
}

pub fn analyze(kind: FileKind, text: &str, path: Option<&Path>) -> (Option<Report>, Vec<Entry>) {
    match kind {
        FileKind::Json => {
            let mut report = np_formats::json::check(text);
            if report.is_healthy()
                && let Some(p) = path
            {
                report.issues.extend(layer_hints(p, text));
            }
            (
                Some(report),
                np_formats::json::flatten(text).unwrap_or_default(),
            )
        }
        FileKind::Xml => (
            Some(np_formats::xml::check(text)),
            np_formats::xml::flatten(text).unwrap_or_default(),
        ),
        FileKind::Yaml => (
            Some(np_formats::yaml::check(text)),
            np_formats::yaml::flatten(text).unwrap_or_default(),
        ),
        FileKind::Other => (None, Vec::new()),
    }
}

fn layer_hints(path: &Path, text: &str) -> Vec<np_formats::Issue> {
    use np_formats::layers::{Layer, effective, layer_name, siblings};
    let Some((_, Some(env))) = layer_name(path) else {
        return Vec::new();
    };
    let Some((base, _)) = siblings(path) else {
        return Vec::new();
    };
    let Ok(base_text) = std::fs::read(&base).map(|b| np_core::decode(&b).text) else {
        return Vec::new();
    };
    let base_name = base
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let layers = [
        Layer {
            name: base_name.clone(),
            text: base_text,
        },
        Layer {
            name: env,
            text: text.to_string(),
        },
    ];
    let Ok(rows) = effective(&layers) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|r| r.only_in_override && r.source == 1)
        .map(|r| np_formats::Issue {
            severity: Severity::Info,
            line: r.line,
            column: 0,
            range: 0..0,
            message: format!(
                "\u{201c}{}\u{201d} is not in {base_name}: a new setting, or a typo?",
                r.path
            ),
        })
        .collect()
}

#[cfg(test)]
mod fingerprint_tests {
    use super::Fingerprint;
    use gpui_kit::component::input::Rope;

    #[test]
    fn rope_chunks_hash_like_the_whole_string() {
        let text: String = (0..20_000)
            .map(|i| format!("line {i} — ünïcödé {{\"k\": {i}}}\n"))
            .collect();
        let rope = Rope::from(text.as_str());
        assert!(rope.chunks().count() > 1, "test needs several chunks");
        assert_eq!(Fingerprint::of_rope(&rope), Fingerprint::of_str(&text));
        let mut edited = text.clone();
        edited.replace_range(10..11, "X");
        assert_ne!(Fingerprint::of_str(&edited), Fingerprint::of_str(&text));
        // Split points anywhere give the same result.
        let (a, b) = text.split_at(12_345);
        assert_eq!(
            Fingerprint::of_chunks([a, b].into_iter()),
            Fingerprint::of_str(&text)
        );
    }
}
