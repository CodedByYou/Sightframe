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

use crate::{Entry, Issue, LineIndex, Report, Severity};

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
    let mut b = Builder {
        stack: Vec::new(),
        out: Vec::new(),
        issues: Vec::new(),
    };
    let mut parser = Parser::new_from_str(src);
    let err = parser.load(&mut b, true).err().map(|e| {
        let (line, col) = line_col(e.marker());
        (line, col, e.info().to_string())
    });
    (b, err)
}

fn to_issue(src: &str, severity: Severity, line: usize, column: usize, message: String) -> Issue {
    let index = LineIndex::new(src);
    let _ = &index;
    Issue {
        severity,
        line,
        column,
        range: 0..0,
        message,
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
