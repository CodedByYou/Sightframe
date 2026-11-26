//! Structured-file tooling for config files.
//!
//! * [`json`]: a lenient parser in the spirit of .NET's configuration loader
//!   (comments and trailing commas are fine), a comment-preserving formatter,
//!   duplicate-key detection (case-insensitive, as .NET binds keys), and a
//!   flattener that produces `Logging:LogLevel:Default` style key paths.
//! * [`xml`]: well-formedness checks with line/column, a formatter that keeps
//!   comments, CDATA, the declaration and attribute order, web.config lints
//!   (duplicate `appSettings` keys and connection-string names), and a
//!   flattener keyed by `key`/`name` attributes.

pub mod config_sources;
pub mod connstr;
pub mod endpoints;
pub mod webconfig;
pub mod webconfig_cmd;
pub mod explain;
pub mod json;
pub mod json_stream;
pub mod json_tab;
pub mod layers;
pub mod nlog;
pub mod nlog_edit;
pub mod outline;
pub mod runtime;
pub mod xml;
pub mod yaml;

mod lines;

pub use lines::LineIndex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    #[default]
    Info,
    Warning,
    Error,
}

/// A problem found in a document. `line` and `column` are zero-based; the UI
/// shows them one-based.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub line: usize,
    pub column: usize,
    /// Byte range in the source, for highlighting: the whole token, key or
    /// tag at fault.
    pub range: std::ops::Range<usize>,
    pub message: String,
    /// Where in the document: `Logging:LogLevel:Default` (JSON, YAML, as .NET
    /// names configuration keys) or `configuration › appSettings` (XML).
    pub path: Option<String>,
    /// A second place that explains the problem, e.g. where an unclosed
    /// `{` or `<handlers>` was opened.
    pub related: Option<Box<Related>>,
    /// A change that fixes it, when there is a safe mechanical one.
    pub fix: Option<Box<Fix>>,
}

/// A quick fix: what it does, and the edits (byte ranges of the analysed
/// text, not overlapping) that do it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fix {
    /// "Add <remove name=\"WebDAV\" /> to <handlers>".
    pub label: String,
    pub edits: Vec<Edit>,
}

/// Replace `range` with `text` (an insertion when the range is empty).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub range: std::ops::Range<usize>,
    pub text: String,
}

impl Fix {
    /// `text` with the edits applied.
    pub fn apply(&self, text: &str) -> String {
        let mut edits = self.edits.clone();
        edits.sort_by_key(|e| std::cmp::Reverse(e.range.start));
        let mut out = text.to_string();
        for e in edits {
            if e.range.end <= out.len() && out.is_char_boundary(e.range.start) && out.is_char_boundary(e.range.end) {
                out.replace_range(e.range.clone(), &e.text);
            }
        }
        out
    }
}

/// A second location for an [`Issue`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Related {
    pub line: usize,
    pub column: usize,
    pub range: std::ops::Range<usize>,
    /// Short label: "opened here", "file ends here".
    pub message: String,
}

/// One leaf of a flattened document: a configuration key path and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Path as written in the file, e.g. `ConnectionStrings:Default`.
    pub path: String,
    /// Display value (strings unquoted).
    pub value: String,
    /// Zero-based line where the value starts.
    pub line: usize,
    /// The value exactly as written in the source (JSON: with quotes;
    /// XML: escaped attribute or text content).
    pub raw: String,
    /// Byte range of `raw` in the source, for in-place edits.
    pub span: std::ops::Range<usize>,
}

/// Summary of a health check.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub issues: Vec<Issue>,
}

impl Report {
    pub fn errors(&self) -> usize {
        self.count(Severity::Error)
    }
    pub fn warnings(&self) -> usize {
        self.count(Severity::Warning)
    }
    pub fn is_healthy(&self) -> bool {
        self.errors() == 0
    }
    fn count(&self, s: Severity) -> usize {
        self.issues.iter().filter(|i| i.severity == s).count()
    }
}
