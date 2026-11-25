//! YAML (`serilog.yaml`, `docker-compose.yml`, Kubernetes manifests, …):
//! syntax errors with line/column, duplicate keys, and flattening to key
//! paths (`Serilog.MinimumLevel.Default`, `services.api.ports[0]`).
//!
//! YAML is deliberately not reformatted: re-emitting it drops comments and
//! can change meaning (quoting, anchors), which is not acceptable for
//! production configs.

use std::collections::HashMap;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::Marker;

use crate::{Entry, Issue, Report, Severity};

enum Frame {
    Map {
        path: String,
        /// Keys seen so far → line of first occurrence.
        seen: HashMap<String, usize>,
        /// Key waiting for its value.
        key: Option<String>,
        empty: bool,
        line: usize,
    },
    Seq {
        path: String,
        index: usize,
        line: usize,
    },
}

struct Builder {
    stack: Vec<Frame>,
    out: Vec<Entry>,
    issues: Vec<(Severity, usize, usize, String)>,
    /// Build the key list (`flatten`); the health check only needs the
    /// open maps' keys, not a path string per value.
    collect: bool,
}

fn join(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_string()
    } else {
        format!("{parent}.{key}")
    }
}

impl Builder {
    /// Path for the next value at the current position, consuming the
    /// pending map key or advancing the sequence index.
    fn next_value_path(&mut self) -> String {
        match self.stack.last_mut() {
            None => String::new(),
            Some(Frame::Map {
                path, key, empty, ..
            }) => {
                *empty = false;
                let k = key.take().unwrap_or_default();
                join(path, &k)
            }
            Some(Frame::Seq { path, index, .. }) => {
                let p = format!("{path}[{index}]");
                *index += 1;
                p
            }
        }
    }

    /// Like `next_value_path` for a value that is not recorded: consume
    /// the pending key or advance the index without building a path.
    fn skip_value(&mut self) {
        match self.stack.last_mut() {
            None => {}
            Some(Frame::Map { key, empty, .. }) => {
                *empty = false;
                *key = None;
            }
            Some(Frame::Seq { index, .. }) => *index += 1,
        }
    }

    fn expecting_key(&self) -> bool {
        matches!(self.stack.last(), Some(Frame::Map { key: None, .. }))
    }
}

/// yaml-rust2 markers are 0-based lines (1-based in some versions); we
/// normalise to 0-based via the reported index when possible.
fn line_col(m: &Marker) -> (usize, usize) {
    (m.line().saturating_sub(1), m.col())
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        let (line, col) = line_col(&mark);
        match ev {
            Event::Scalar(value, ..) if self.expecting_key() => {
                if let Some(Frame::Map {
                    seen, key, path, ..
                }) = self.stack.last_mut()
                {
                    if let Some(first) = seen.get(&value) {
                        let shown = join(path, &value);
                        self.issues.push((
                            Severity::Warning,
                            line,
                            col,
                            format!(
                                "Duplicate key \"{shown}\" (first on line {}): most parsers keep the last value, some reject the file",
                                first + 1
                            ),
                        ));
                    } else {
                        seen.insert(value.clone(), line);
                    }
                    *key = Some(value);
                }
            }
            Event::Scalar(..) if !self.collect => self.skip_value(),
            Event::Alias(_) if !self.collect => self.skip_value(),
            Event::Scalar(value, ..) => {
                let path = self.next_value_path();
                self.out.push(Entry {
                    path,
                    raw: value.clone(),
                    value,
                    line,
                    span: 0..0,
                });
            }
            Event::Alias(_) => {
                let path = self.next_value_path();
                self.out.push(Entry {
                    path,
                    value: "(alias)".into(),
                    raw: "(alias)".into(),
                    line,
                    span: 0..0,
                });
            }
            Event::MappingStart(..) => {
                let path = self.next_value_path();
                self.stack.push(Frame::Map {
                    path,
                    seen: HashMap::new(),
                    key: None,
                    empty: true,
                    line,
                });
            }
            Event::SequenceStart(..) => {
                let path = self.next_value_path();
                self.stack.push(Frame::Seq {
                    path,
                    index: 0,
                    line,
                });
            }
            Event::MappingEnd => {
                if let Some(Frame::Map {
                    path,
                    empty: true,
                    line,
                    ..
                }) = self.stack.pop()
                    && !path.is_empty()
                    && self.collect
                {
                    self.out.push(Entry {
                        path,
                        value: "{}".into(),
                        raw: "{}".into(),
                        line,
                        span: 0..0,
                    });
                }
            }
            Event::SequenceEnd => {
                if let Some(Frame::Seq {
                    path,
                    index: 0,
                    line,
                }) = self.stack.pop()
                    && self.collect
                {
                    self.out.push(Entry {
                        path,
                        value: "[]".into(),
                        raw: "[]".into(),
                        line,
                        span: 0..0,
                    });
                }
            }
            _ => {}
        }
    }
}

fn run(src: &str) -> (Builder, Option<(usize, usize, String)>) {
    run_chars(src.chars(), true)
}

fn run_chars(
    chars: impl Iterator<Item = char>,
    collect: bool,
) -> (Builder, Option<(usize, usize, String)>) {
    let mut b = Builder {
        stack: Vec::new(),
        out: Vec::new(),
        issues: Vec::new(),
        collect,
    };
    let mut parser = Parser::new(chars);
    let err = parser.load(&mut b, true).err().map(|e| {
        let (line, col) = line_col(e.marker());
        (line, col, e.info().to_string())
    });
    (b, err)
}

fn to_issue(_src: &str, severity: Severity, line: usize, column: usize, message: String) -> Issue {
    Issue {
        severity,
        line,
        column,
        range: 0..0,
        message,
        ..Default::default()
    }
}

/// Health check: syntax errors and duplicate keys.
pub fn check(src: &str) -> Report {
    let (b, err) = run(src);
    let mut issues: Vec<Issue> = b
        .issues
        .into_iter()
        .map(|(s, l, c, m)| to_issue(src, s, l, c, m))
        .collect();
    if let Some((line, col, msg)) = err {
        issues.insert(
            0,
            to_issue(src, Severity::Error, line, col, capitalise(&msg)),
        );
    }
    if src.contains('\t')
        && let Some(line) = src
            .lines()
            .position(|l| l.trim_start_matches(' ').starts_with('\t'))
    {
        issues.push(to_issue(
            src,
            Severity::Warning,
            line,
            0,
            "Tab used for indentation: YAML only allows spaces".into(),
        ));
    }
    Report { issues }
}

/// Flatten into dotted key paths. Fails on syntax errors.
pub fn flatten(src: &str) -> Result<Vec<Entry>, Issue> {
    let (b, err) = run(src);
    match err {
        Some((line, col, msg)) => Err(to_issue(src, Severity::Error, line, col, capitalise(&msg))),
        None => Ok(b.out),
    }
}

/// Indentation-based fold ranges: a line followed by more-indented lines.
pub fn fold_ranges(src: &str) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = src.lines().collect();
    let rows = src.split('\n').count();
    let indent = |l: &str| -> Option<usize> {
        let t = l.trim_start();
        (!t.is_empty() && !t.starts_with('#')).then(|| l.len() - t.len())
    };
    let mut out = Vec::new();
    for i in 0..lines.len() {
        let Some(base) = indent(lines[i]) else {
            continue;
        };
        let mut last = i;
        for (j, l) in lines.iter().enumerate().skip(i + 1) {
            match indent(l) {
                Some(n) if n > base => last = j,
                // A list item at the same indent belongs to the key above.
                Some(n)
                    if n == base
                        && l.trim_start().starts_with("- ")
                        && lines[i].trim_end().ends_with(':') =>
                {
                    last = j
                }
                Some(_) => break,
                None => {}
            }
        }
        if last > i {
            // Editors keep a fold's first and last line visible (made for
            // closing braces). YAML blocks have no closing line, so end the
            // range on the line after the block.
            out.push((i, (last + 1).min(rows - 1)));
        }
    }
    out
}

/// What one streamed check finds.
#[derive(Debug, Default)]
pub struct Streamed {
    pub report: Report,
    pub folds: Vec<(usize, usize)>,
}

/// Health check and fold ranges of YAML text given as consecutive chunks
/// (for example a rope's chunks), without copying it: the parser reads the
/// characters as they come and does not build the key list, and the folds
/// come from one pass over the lines. Same result as [`check`] and
/// [`fold_ranges`] (see the equivalence tests).
pub fn check_chunks<'a, I>(chunks: I) -> Streamed
where
    I: Iterator<Item = &'a str> + Clone,
{
    let (b, err) = run_chars(chunks.clone().flat_map(str::chars), false);
    let mut issues: Vec<Issue> = b
        .issues
        .into_iter()
        .map(|(s, l, c, m)| to_issue("", s, l, c, m))
        .collect();
    if let Some((line, col, msg)) = err {
        issues.insert(
            0,
            to_issue("", Severity::Error, line, col, capitalise(&msg)),
        );
    }
    let (folds, tab_line) = folds_streaming(chunks);
    if let Some(line) = tab_line {
        issues.push(to_issue(
            "",
            Severity::Warning,
            line,
            0,
            "Tab used for indentation: YAML only allows spaces".into(),
        ));
    }
    Streamed {
        report: Report { issues },
        folds,
    }
}

/// [`fold_ranges`] in one pass, plus the first line indented with a tab.
fn folds_streaming<'a>(
    chunks: impl Iterator<Item = &'a str>,
) -> (Vec<(usize, usize)>, Option<usize>) {
    // An open candidate: its line, indent, whether it ends with ':' and the
    // last line of its block so far. Same rules as `fold_ranges`.
    struct Open {
        line: usize,
        base: usize,
        colon: bool,
        last: usize,
        slot: usize,
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut tab_line = None;
    let mut line_no = 0usize;
    let mut buf = String::new();
    let mut newlines = 0usize;
    let mut handle = |l: &str, i: usize, open: &mut Vec<Open>, out: &mut Vec<(usize, usize)>| {
        if tab_line.is_none() && l.trim_start_matches(' ').starts_with('\t') {
            tab_line = Some(i);
        }
        let t = l.trim_start();
        if t.is_empty() || t.starts_with('#') {
            return;
        }
        let n = l.len() - t.len();
        let dash = t.starts_with("- ");
        open.retain_mut(|o| {
            if n > o.base || (n == o.base && dash && o.colon) {
                o.last = i;
                true
            } else {
                out[o.slot].1 = o.last;
                false
            }
        });
        out.push((i, i));
        open.push(Open {
            line: i,
            base: n,
            colon: l.trim_end().ends_with(':'),
            last: i,
            slot: out.len() - 1,
        });
    };
    for chunk in chunks {
        let mut rest = chunk;
        while let Some(nl) = rest.find('\n') {
            buf.push_str(&rest[..nl]);
            let line = buf.strip_suffix('\r').unwrap_or(&buf).to_string();
            handle(&line, line_no, &mut open, &mut out);
            buf.clear();
            line_no += 1;
            newlines += 1;
            rest = &rest[nl + 1..];
        }
        buf.push_str(rest);
    }
    if !buf.is_empty() {
        let line = buf.strip_suffix('\r').unwrap_or(&buf).to_string();
        handle(&line, line_no, &mut open, &mut out);
    }
    for o in open {
        out[o.slot].1 = o.last;
        let _ = o.line;
    }
    let rows = newlines + 1;
    let folds = out
        .into_iter()
        .filter(|&(a, b)| b > a)
        .map(|(a, b)| (a, (b + 1).min(rows - 1)))
        .collect();
    (folds, tab_line)
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERILOG: &str = "# logging\nSerilog:\n  MinimumLevel:\n    Default: Information\n    Override:\n      Microsoft: Warning\n  WriteTo:\n    - Name: File\n      Args:\n        path: logs/api-.log\n  Enrich: []\n";

    #[test]
    fn flattens_paths() {
        let e = flatten(SERILOG).unwrap();
        let get = |p: &str| {
            e.iter()
                .find(|x| x.path == p)
                .map(|x| (x.value.clone(), x.line))
        };
        assert_eq!(
            get("Serilog.MinimumLevel.Default"),
            Some(("Information".into(), 3))
        );
        assert_eq!(
            get("Serilog.WriteTo[0].Args.path").map(|x| x.0).as_deref(),
            Some("logs/api-.log")
        );
        assert_eq!(get("Serilog.Enrich").map(|x| x.0).as_deref(), Some("[]"));
        assert!(
            check(SERILOG).issues.is_empty(),
            "{:?}",
            check(SERILOG).issues
        );
    }

    #[test]
    fn syntax_errors_have_lines() {
        let r = check("a: 1\nb: [1, 2\nc: 3\n");
        assert_eq!(r.errors(), 1, "{:?}", r.issues);
        let r = check("a:\n  b: 1\n c: 2\n");
        assert_eq!(r.errors(), 1, "{:?}", r.issues);
        assert!(
            r.issues[0].line >= 1 && r.issues[0].line <= 2,
            "{:?}",
            r.issues
        );
    }

    #[test]
    fn yaml_folds() {
        let f = fold_ranges(SERILOG);
        // Ranges end on the line after the block (first/last stay visible).
        assert!(f.contains(&(1, 11)), "{f:?}"); // Serilog:
        assert!(f.contains(&(2, 6)), "{f:?}"); // MinimumLevel:
    }

    /// Same issues and folds as `check` / `fold_ranges`, whatever the
    /// chunking.
    fn same_streamed(src: &str) {
        let want = check(src);
        let want_folds = fold_ranges(src);
        for size in [1usize, 2, 3, 7, 64, usize::MAX] {
            let mut chunks = Vec::new();
            let mut i = 0;
            while i < src.len() {
                let mut j = if size == usize::MAX {
                    src.len()
                } else {
                    (i + size).min(src.len())
                };
                while !src.is_char_boundary(j) {
                    j += 1;
                }
                chunks.push(&src[i..j]);
                i = j;
            }
            let got = check_chunks(chunks.iter().copied());
            assert_eq!(
                format!("{:?}", got.report.issues),
                format!("{:?}", want.issues),
                "issues (chunk {size}) for {src:?}"
            );
            assert_eq!(got.folds, want_folds, "folds (chunk {size}) for {src:?}");
        }
    }

    #[test]
    fn streamed_matches_tree_functions() {
        for src in [
            SERILOG,
            "a: 1\nb: 2\na: 3\n",
            "x:\n  a: 1\ny:\n  a: 2\n",
            "a: 1\nb: [1, 2\nc: 3\n",
            "a:\n  b: 1\n c: 2\n",
            "list:\n- a\n- b\n-  c: 1\n   d: 2\nnext: 3",
            "a:\r\n  b: 1\r\n\r\n  # note\r\n  c: 2\r\nz: 0\r\n",
            "k:\n\tbad: 1\n",
            "only: value",
            "",
            "# just a comment\n",
            "a:\n  - x\n  - y:\n      z: 1\n  - w\nb:\n  c: \"é ü\"\n",
        ] {
            same_streamed(src);
        }
        let mut big = String::from("services:\n");
        for i in 0..500 {
            big.push_str(&format!(
                "  api-{i}:\n    image: r/api:{i}\n    ports:\n      - \"{}:80\"\n    env:\n      A: {i}\n",
                8000 + i
            ));
        }
        same_streamed(&big);
    }

    #[test]
    fn duplicate_keys_and_tabs() {
        let r = check("a: 1\nb: 2\na: 3\n");
        assert_eq!(r.warnings(), 1, "{:?}", r.issues);
        assert_eq!(r.issues[0].line, 2);
        assert!(r.issues[0].message.contains("first on line 1"));
        // Same key under different parents is fine.
        assert!(check("x:\n  a: 1\ny:\n  a: 2\n").issues.is_empty());
    }
}
