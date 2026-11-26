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

/// XML and YAML documents this big get no syntax colouring (the tree-sitter
/// parse tree costs several times the file size); the language menu turns it
/// on. JSON has its own lazy colouring of the visible lines.
pub const LARGE_DOC_BYTES: usize = 8 << 20;

/// Files this big build their key list only while the Keys panel shows it
/// (see [`crate::opts::LAZY_KEYS`]); smaller ones always have it, for the
/// "Keys N" count in the status bar.
pub const LAZY_KEYS_BYTES: usize = 1 << 20;

/// Whether a document's key list is built.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keys {
    Off,
    Pending,
    Built,
}

pub struct Document {
    pub id: u64,
    pub path: Option<PathBuf>,
    pub editor: Entity<EditorState>,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub mixed_line_endings: bool,
    /// The file on disk mixes line endings. Once the user picks one
    /// (`mixed_line_endings` cleared), the tab is dirty until saved.
    pub disk_mixed: bool,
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
    /// Some bytes on disk were invalid for `encoding` and are shown as U+FFFD;
    /// saving asks first (it would write U+FFFD in their place).
    pub lossy: bool,
    pub soft_wrap: bool,
    /// The user picked the language; don't auto-detect any more.
    pub language_locked: bool,
    /// Large file: highlighting left off to save memory (see
    /// [`LARGE_DOC_BYTES`]); the language menu can turn it on.
    pub highlight_off: bool,
    pub keys: Keys,
    /// JSON coloured lazily by our own lexer (see `json_highlight`); holds
    /// the fold ranges it hands the editor.
    pub lazy_json: Option<crate::json_highlight::SharedFolds>,
    /// The editor must be recreated with this language: the lazy JSON
    /// highlighter replaced the library's default, which cannot be put back
    /// on an existing editor. Done by the workspace on its next render.
    pub rebuild_editor: Option<&'static str>,
    /// Counts finished analyses (health check, folds, keys): benchmarks
    /// wait for it after an edit.
    pub analyzed: u64,
    /// Our fold ranges (the editor's highlighter only knows `{ }`).
    pub folds: Vec<(usize, usize)>,
    /// `folds` is on the editor (set again after each analysis).
    pub folds_applied: bool,
    /// Every key or element and where it is, for the path bar (JSON and XML
    /// up to [`OUTLINE_MAX_BYTES`]; kept from the last analysis that parsed).
    pub outline: Option<std::sync::Arc<np_formats::outline::Outline>>,
    /// The connection strings among `entries` (key path, value span, line),
    /// worked out once per analysis: the gear and its hover only look here.
    pub conn_strings: std::rc::Rc<Vec<(String, std::ops::Range<usize>, usize)>>,
    /// Which Tab snippets and completions are on the editor
    /// (`json_snippets`): none, JSON keys, or web.config commands.
    pub snippets: crate::json_snippets::Mode,
    pub find_highlights: Option<RangeDecorationCollection>,
    /// Notes shown on hover but not in Health: what each NLog reference
    /// reads, masked (byte range, text). Set by `sources_ui`.
    pub hints: Vec<(std::ops::Range<usize>, String)>,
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
            disk_mixed: false,
            saved: Fingerprint::of_str(""),
            saved_encoding: TextEncoding::Utf8,
            saved_line_ending: LineEnding::native(),
            dirty: false,
            stamp: None,
            kind: FileKind::Other,
            report: None,
            entries: Vec::new(),
            conflict_on_disk: false,
            lossy: false,
            soft_wrap: false,
            language_locked: false,
            highlight_off: false,
            keys: Keys::Off,
            lazy_json: None,
            rebuild_editor: None,
            analyzed: 0,
            folds: Vec::new(),
            folds_applied: false,
            outline: None,
            conn_strings: Default::default(),
            snippets: crate::json_snippets::Mode::Off,
            find_highlights: None,
            hints: Vec::new(),
            analyze_task: Task::ready(()),
            _subscription: None,
        }
    }

    pub fn from_loaded(id: u64, file: LoadedFile, window: &mut Window, cx: &mut App) -> Self {
        let kind = np_core::detect_kind(Some(&file.path), &file.text);
        let large = file.text.len() >= LARGE_DOC_BYTES
            && kind != FileKind::Json
            && kind != FileKind::Other
            && crate::opts::on(crate::opts::PLAIN_LARGE);
        let lang = if large {
            "text"
        } else {
            np_core::highlight_language(Some(&file.path), kind)
        };
        let saved = Fingerprint::of_str(&file.text);
        let editor = make_editor(file.text, lang, window, cx);
        crate::probe_bidi::track_editor(&editor);
        let lazy_json =
            (kind == FileKind::Json && crate::opts::on(crate::opts::LEXER)).then(|| {
                let folds = crate::json_highlight::SharedFolds::default();
                let factory = crate::json_highlight::factory(folds.clone());
                editor.update(cx, |s, cx| s.set_highlighter_factory(factory, cx));
                folds
            });
        Self {
            id,
            path: Some(file.path),
            editor,
            encoding: file.encoding,
            line_ending: file.line_ending,
            mixed_line_endings: file.mixed_line_endings,
            disk_mixed: file.mixed_line_endings,
            saved,
            saved_encoding: file.encoding,
            saved_line_ending: file.line_ending,
            dirty: false,
            stamp: file.stamp,
            kind,
            report: None,
            entries: Vec::new(),
            conflict_on_disk: false,
            lossy: file.lossy,
            soft_wrap: false,
            language_locked: false,
            highlight_off: large,
            keys: Keys::Off,
            lazy_json,
            rebuild_editor: None,
            analyzed: 0,
            folds: Vec::new(),
            folds_applied: false,
            outline: None,
            conn_strings: Default::default(),
            snippets: crate::json_snippets::Mode::Off,
            find_highlights: None,
            hints: Vec::new(),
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
            || self.line_ending != self.saved_line_ending
            || (self.disk_mixed && !self.mixed_line_endings);
    }

    /// Re-detect the kind after Save As or a language change.
    pub fn refresh_kind(&mut self, cx: &mut App) {
        let text = self.text(cx);
        self.kind = np_core::detect_kind(self.path.as_deref(), &text);
        if self.highlight_off {
            return;
        }
        let lang = np_core::highlight_language(self.path.as_deref(), self.kind);
        self.switch_highlighter(lang, cx);
    }

    fn switch_highlighter(&mut self, lang: &'static str, cx: &mut App) {
        if self.lazy_json.is_some() && !lang.eq_ignore_ascii_case("json") {
            self.rebuild_editor = Some(lang);
            return;
        }
        self.editor
            .update(cx, |state, cx| state.set_highlighter(lang, cx));
    }

    /// Use `syntax` (a highlighter name) and treat the text as `kind`.
    pub fn set_language(&mut self, syntax: &'static str, kind: FileKind, cx: &mut App) {
        self.kind = kind;
        self.language_locked = true;
        self.highlight_off = false;
        self.switch_highlighter(syntax, cx);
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
        let hints = self.hints.clone();
        // Hints already shown inside an issue's card (by start offset).
        let mut merged: Vec<usize> = Vec::new();
        self.editor.update(cx, |state, cx| {
            let text = state.text().clone();
            if let Some(set) = state.diagnostics_mut() {
                set.clear();
                use gpui_kit::component::input::RopeExt as _;
                // The whole token, key or tag at fault (it may span lines);
                // at least one character.
                let span = |start: Position, end_offset: usize| {
                    let p = text.offset_to_position(end_offset.min(text.len()));
                    if (p.line, p.character) > (start.line, start.character) {
                        p
                    } else {
                        Position::new(start.line, start.character + 1)
                    }
                };
                // The set expects text order.
                let mut all: Vec<Diagnostic> = Vec::new();
                for issue in &issues {
                    let start = Position::new(issue.line as u32, issue.column as u32);
                    let severity = match issue.severity {
                        Severity::Error => DiagnosticSeverity::Error,
                        Severity::Warning => DiagnosticSeverity::Warning,
                        Severity::Info => DiagnosticSeverity::Info,
                    };
                    let mut message = match &issue.path {
                        Some(p) => format!("{}\nin {p}", issue.message),
                        None => issue.message.clone(),
                    };
                    // An NLog reference with a problem: the card under the
                    // pointer shows the problem first, then what it reads
                    // (one card per place). Not for a quick fix's issue,
                    // whose card finds its fix by the message.
                    if issue.fix.is_none() {
                        for (range, note) in hints.iter().filter(|(r, _)| r.start < issue.range.end && issue.range.start < r.end) {
                            message.push_str("\n\n");
                            message.push_str(note);
                            merged.push(range.start);
                        }
                    }
                    all.push(Diagnostic::new(start..span(start, issue.range.end), message).with_severity(severity));
                    // The place that explains it ("opened here"), as a hint.
                    if let Some(r) = &issue.related {
                        let start = Position::new(r.line as u32, r.column as u32);
                        let label = format!("{}: {}", r.message, issue.message);
                        all.push(
                            Diagnostic::new(start..span(start, r.range.end), label)
                                .with_severity(DiagnosticSeverity::Hint),
                        );
                    }
                }
                // What an NLog layout reads from other files (hover only).
                for (range, note) in &hints {
                    if range.end > text.len() || merged.contains(&range.start) {
                        continue;
                    }
                    let start = text.offset_to_position(range.start);
                    all.push(Diagnostic::new(start..span(start, range.end), note.clone()).with_severity(DiagnosticSeverity::Hint));
                }
                all.sort_by_key(|d| (d.range.start.line, d.range.start.character));
                set.extend(all);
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
            // Problems under the pointer are shown by the workspace's own card.
            .builtin_diagnostic_popover(false)
            .default_value(text)
    })
}

/// Pure analysis, run off the UI thread. For an environment file such as
/// `appsettings.Production.json` the base file is read from disk too, to point
/// out keys that exist only in the override (often a typo).
/// Line ranges the editor can fold: objects/arrays, elements, YAML blocks.
/// JSON analysis straight from the editor's rope, in one streaming pass for
/// the health check and folds (see `np_formats::json_stream`). The text is
/// only copied out when it has to be: for the key list (Keys panel open) and
/// for the layer hints of an environment file (`appsettings.Production.json`,
/// small by nature).
/// Files up to this size get an outline (the path bar's keys).
pub const OUTLINE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// The outline of a JSON or XML text, or `None` (other kinds, or it does not
/// parse).
pub fn outline(kind: FileKind, text: &str) -> Option<std::sync::Arc<np_formats::outline::Outline>> {
    match kind {
        FileKind::Json => np_formats::outline::json_while_typing(text),
        FileKind::Xml => np_formats::outline::xml(text),
        FileKind::Yaml | FileKind::Other => None,
    }
    .map(std::sync::Arc::new)
}

pub fn analyze_json_rope(
    rope: &gpui_kit::component::input::Rope,
    path: Option<&Path>,
    keys: bool,
) -> (Option<Report>, Vec<Entry>, Vec<(usize, usize)>) {
    let streamed = np_formats::json_stream::check_chunks(rope.chunks());
    let mut report = streamed.report;
    // Which object, key and token each problem is in (one more pass, only
    // when there are problems).
    np_formats::explain::json(&mut report, rope.chunks());
    let needs_text = keys || (report.is_healthy() && path.is_some_and(has_layers));
    let text = needs_text.then(|| rope.to_string());
    if report.is_healthy()
        && let (Some(p), Some(text)) = (path, &text)
    {
        report.issues.extend(layer_hints(p, text));
    }
    let entries = match (&text, keys) {
        (Some(text), true) => np_formats::json::flatten(text).unwrap_or_default(),
        _ => Vec::new(),
    };
    if let Some(text) = &text {
        connection_strings(&mut report, np_formats::connstr::Container::Json, text, &entries);
    }
    (Some(report), entries, streamed.folds)
}

/// YAML analysis straight from the editor's rope: one streamed pass for
/// the health check and folds (`np_formats::yaml::check_chunks`); the text
/// is only copied out for the key list (Keys panel open).
pub fn analyze_yaml_rope(
    rope: &gpui_kit::component::input::Rope,
    keys: bool,
) -> (Option<Report>, Vec<Entry>, Vec<(usize, usize)>) {
    let mut streamed = np_formats::yaml::check_chunks(rope.chunks());
    np_formats::explain::yaml(&mut streamed.report, rope.chunks());
    let entries = if keys {
        np_formats::yaml::flatten(&rope.to_string()).unwrap_or_default()
    } else {
        Vec::new()
    };
    (Some(streamed.report), entries, streamed.folds)
}

/// Problems inside connection strings (an unquoted `;` in a password, a
/// misspelt setting, `\\t` in a JSON server name), in text order with the
/// rest. Uses the key list, so only when it was built (small files, or the
/// Keys panel open).
fn connection_strings(
    report: &mut Report,
    container: np_formats::connstr::Container,
    text: &str,
    entries: &[Entry],
) {
    if entries.is_empty() || !report.is_healthy() {
        return;
    }
    report
        .issues
        .extend(np_formats::connstr::lint_entries(container, text, entries));
    report.issues.sort_by_key(|i| i.range.start);
}

/// An environment file with a base file next to it (`auth.Production.json`
/// beside `auth.json`).
fn has_layers(path: &Path) -> bool {
    matches!(np_formats::layers::layer_name(path), Some((_, Some(_))))
        && np_formats::layers::siblings(path).is_some()
}

pub fn fold_ranges(kind: FileKind, text: &str) -> Vec<(usize, usize)> {
    match kind {
        FileKind::Json => np_formats::json::fold_ranges(text),
        FileKind::Xml => np_formats::xml::fold_ranges(text),
        FileKind::Yaml => np_formats::yaml::fold_ranges(text),
        FileKind::Other => Vec::new(),
    }
}

/// `keys`: also flatten the key list (skipped for large files unless asked).
pub fn analyze(
    kind: FileKind,
    text: &str,
    path: Option<&Path>,
    keys: bool,
) -> (Option<Report>, Vec<Entry>) {
    let flat = |f: fn(&str) -> Result<Vec<Entry>, np_formats::Issue>| {
        if keys {
            f(text).unwrap_or_default()
        } else {
            Vec::new()
        }
    };
    match kind {
        FileKind::Json => {
            let mut report = np_formats::json::check(text);
            np_formats::explain::json(&mut report, [text]);
            if report.is_healthy()
                && let Some(p) = path
            {
                report.issues.extend(layer_hints(p, text));
            }
            let entries = flat(np_formats::json::flatten);
            connection_strings(&mut report, np_formats::connstr::Container::Json, text, &entries);
            (Some(report), entries)
        }
        FileKind::Xml => {
            let mut report = np_formats::xml::check(text);
            let entries = flat(np_formats::xml::flatten);
            connection_strings(&mut report, np_formats::connstr::Container::Xml, text, &entries);
            // PUT/DELETE allowed while WebDAV would take them (web.config only).
            let web_config = path
                .and_then(|p| p.file_name())
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("web.config"));
            if web_config && report.is_healthy() {
                report.issues.extend(np_formats::webconfig::webdav_issue(text, np_iis_manager::run::webdav_installed()));
                // Other reasons PUT/DELETE fail (handler verbs, request filtering).
                report.issues.extend(np_formats::webconfig::verb_issues(text));
                // The program it starts must be in its folder (anywhere).
                if let Some(dir) = path.and_then(Path::parent) {
                    report.issues.extend(np_formats::webconfig::file_issues(text, |rel| dir.join(rel).is_file()));
                }
                // What it needs from this server (modules, runtimes), on an IIS server.
                if let Some(facts) = np_iis_manager::run::server_facts() {
                    let runtimeconfig = path.and_then(Path::parent).and_then(|dir| {
                        std::fs::read_dir(dir)
                            .ok()?
                            .flatten()
                            .find(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".runtimeconfig.json"))
                            .and_then(|e| std::fs::read_to_string(e.path()).ok())
                    });
                    report.issues.extend(np_formats::webconfig::server_issues(text, facts, runtimeconfig.as_deref()));
                }
                report.issues.sort_by_key(|i| i.range.start);
            }
            // NLog.config (or an <nlog> section): what its layouts read from
            // the app's other config files, and its own common mistakes.
            let name = path.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
            if report.is_healthy()
                && np_formats::nlog::is_nlog(name.as_deref(), text)
                && let Some(dir) = path.and_then(Path::parent)
            {
                let sources = np_formats::config_sources::Sources::load_with(dir, |p| {
                    std::fs::read(p).ok().map(|b| np_core::decode(&b).text)
                });
                report.issues.extend(np_formats::nlog::check(text, &sources));
                report.issues.extend(nlog_folder_issues(text, &sources, dir));
                report.issues.sort_by_key(|i| i.range.start);
            }
            (Some(report), entries)
        }
        FileKind::Yaml => {
            let mut report = np_formats::yaml::check(text);
            np_formats::explain::yaml(&mut report, [text]);
            (Some(report), flat(np_formats::yaml::flatten))
        }
        FileKind::Other => (None, Vec::new()),
    }
}

/// NLog file targets (and the internal log) whose folder is missing or, on
/// the IIS server, not writable by the app pool: the same check as the IIS
/// panel's log folders (`np_iis`), pointed at the `fileName` attribute.
fn nlog_folder_issues(
    text: &str,
    sources: &np_formats::config_sources::Sources,
    dir: &Path,
) -> Vec<np_formats::Issue> {
    let Some(cfg) = np_formats::nlog::parse(text) else {
        return Vec::new();
    };
    // `${basedir}` is the app's folder (where web.config is), not this one.
    let root = sources.app_root.clone().unwrap_or_else(|| dir.to_path_buf());
    let index = np_formats::LineIndex::new(text);
    // On the server: the app pool's account, as the IIS panel finds it.
    let account = std::fs::read_to_string(np_iis::APPLICATION_HOST_CONFIG)
        .ok()
        .and_then(|apphost| np_iis::app_pool_for_site(&apphost, &root))
        .map(|p| p.account());
    let mut out = Vec::new();
    let mut seen: Vec<std::path::PathBuf> = Vec::new();
    for attr in np_formats::nlog::file_paths(&cfg) {
        // One hop through `<variable>`: `${var:logDir}/app.log`, `${logDir}/…`.
        let mut raw = attr.value.clone();
        for (name, el) in &cfg.variables {
            if let Some(v) = cfg.elements[*el].attr("value") {
                for form in [format!("${{var:{name}}}"), format!("${{{name}}}")] {
                    raw = raw.replace(&form, &v.value);
                }
            }
        }
        // A folder that starts with a layout (`${aspnet-appbasepath}/logs`,
        // an undeclared variable) is only known at run time: no check, rather
        // than checking the site root in its place.
        let plain = raw.replace("${basedir}", ".").replace("${baseDir}", ".");
        if let Some(at) = plain.find("${")
            && !plain[..at].contains(['/', '\\'])
        {
            continue;
        }
        let full = np_iis::resolve(&root, &raw);
        // The folder part before any layout (`logs/${shortdate}.log` → logs).
        let mut folder = full.parent().map(Path::to_path_buf).unwrap_or(full);
        while folder.to_string_lossy().contains("${") {
            if !folder.pop() {
                break;
            }
        }
        if folder.as_os_str().is_empty() || seen.contains(&folder) {
            continue;
        }
        seen.push(folder.clone());
        let (line, column) = index.position(attr.span.start);
        let issue = |severity, message: String| np_formats::Issue {
            severity,
            line,
            column,
            range: attr.span.clone(),
            message,
            ..Default::default()
        };
        // A Windows path checked on another OS says nothing.
        let foreign = !cfg!(windows) && folder.to_string_lossy().as_bytes().get(1) == Some(&b':');
        if foreign {
            continue;
        }
        if !folder.is_dir() {
            let who = account.clone().unwrap_or_else(|| "the app pool identity".into());
            out.push(issue(
                Severity::Info,
                format!(
                    "{} does not exist yet: NLog creates it only if {who} may create folders in {}. Create it and grant Modify to be sure (IIS panel → Log folders).",
                    folder.display(),
                    folder.parent().map(|p| p.display().to_string()).unwrap_or_default()
                ),
            ));
            continue;
        }
        let Some(account) = &account else { continue };
        let Ok(acl) = icacls_cached(&folder) else { continue };
        match np_iis::write_access(&np_iis::parse_icacls(&acl, &folder), account) {
            np_iis::Verdict::Writable { .. } => {}
            np_iis::Verdict::Denied { via } => out.push(issue(
                Severity::Warning,
                format!("{account} is denied write access to {} (via {via}): NLog drops every message for this target.", folder.display()),
            )),
            np_iis::Verdict::NotWritable => out.push(issue(
                Severity::Warning,
                format!(
                    "{account} cannot write to {}: NLog drops every message for this target. Fix: {}",
                    folder.display(),
                    np_iis::fix_commands(&folder, account).replace("\r\n", " & ")
                ),
            )),
        }
    }
    out
}

/// `icacls` output per folder, kept for a minute: the health check runs
/// after every pause in typing.
fn icacls_cached(folder: &Path) -> Result<String, String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    type Cache = HashMap<std::path::PathBuf, (Instant, Result<String, String>)>;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Ok(map) = cache.lock()
        && let Some((at, r)) = map.get(folder)
        && at.elapsed() < Duration::from_secs(60)
    {
        return r.clone();
    }
    let r = np_iis::run_icacls(folder).map_err(|e| e.to_string());
    if let Ok(mut map) = cache.lock() {
        map.insert(folder.to_path_buf(), (Instant::now(), r.clone()));
    }
    r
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
            ..Default::default()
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
