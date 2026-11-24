//! Find and replace over a whole document.
//!
//! Literal or regex patterns, case sensitivity, whole words, and `$1` / `${name}`
//! capture references in regex replacements. `^` and `$` match at line breaks.

use std::ops::Range;

use regex::{NoExpand, Regex, RegexBuilder};

/// Stop collecting matches past this many, to keep the UI responsive on huge
/// files with a pattern like `.`.
pub const MAX_MATCHES: usize = 100_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub pattern: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
}

#[derive(Clone, Debug)]
pub struct Matcher {
    re: Regex,
    regex_mode: bool,
}

impl Query {
    pub fn compile(&self) -> Result<Matcher, String> {
        if self.pattern.is_empty() {
            return Err("Empty pattern".into());
        }
        let body = if self.regex {
            self.pattern.clone()
        } else {
            regex::escape(&self.pattern)
        };
        let body = if self.whole_word {
            format!(r"\b(?:{body})\b")
        } else {
            body
        };
        let re = RegexBuilder::new(&body)
            .case_insensitive(!self.case_sensitive)
            .multi_line(true)
            .size_limit(50 << 20)
            .build()
            .map_err(|e| match e {
                regex::Error::Syntax(s) => s.lines().last().unwrap_or("Invalid regex").to_string(),
                other => other.to_string(),
            })?;
        Ok(Matcher {
            re,
            regex_mode: self.regex,
        })
    }
    /// The same pattern for searching raw bytes (big files read in chunks,
    /// without decoding every line).
    pub fn compile_bytes(&self) -> Result<regex::bytes::Regex, String> {
        if self.pattern.is_empty() {
            return Err("Empty pattern".into());
        }
        let body = if self.regex {
            self.pattern.clone()
        } else {
            regex::escape(&self.pattern)
        };
        let body = if self.whole_word {
            format!(r"\b(?:{body})\b")
        } else {
            body
        };
        // Flags inline rather than on the builder, so they survive when the
        // pattern is rebuilt from `as_str()` (UTF-16 files search decoded text).
        let flags = if self.case_sensitive {
            "(?mR)"
        } else {
            "(?miR)"
        };
        regex::bytes::RegexBuilder::new(&format!("{flags}(?:{body})"))
            .size_limit(50 << 20)
            .build()
            .map_err(|e| match e {
                regex::Error::Syntax(s) => s.lines().last().unwrap_or("Invalid regex").to_string(),
                other => other.to_string(),
            })
    }
}

impl Matcher {
    pub fn find_all(&self, text: &str) -> Vec<Range<usize>> {
        self.re
            .find_iter(text)
            .filter(|m| !m.is_empty())
            .take(MAX_MATCHES)
            .map(|m| m.range())
            .collect()
    }

    /// The replacement text for the match at `range` (capture groups expanded
    /// in regex mode).
    pub fn replacement_for(&self, text: &str, range: Range<usize>, replacement: &str) -> String {
        if !self.regex_mode {
            return replacement.to_string();
        }
        let replacement = unescape_replacement(replacement);
        // Re-run at the match start so lookarounds and anchors see context.
        match self.re.captures_at(text, range.start) {
            Some(caps) if caps.get(0).map(|m| m.range()) == Some(range.clone()) => {
                let mut out = String::new();
                caps.expand(&replacement, &mut out);
                out
            }
            _ => replacement,
        }
    }

    /// Replace every match. Returns the new text and the number of replacements.
    pub fn replace_all(&self, text: &str, replacement: &str) -> (String, usize) {
        let count = self.re.find_iter(text).filter(|m| !m.is_empty()).count();
        if count == 0 {
            return (text.to_string(), 0);
        }
        let out = if self.regex_mode {
            let replacement = unescape_replacement(replacement);
            self.re.replace_all(text, replacement.as_str()).into_owned()
        } else {
            self.re
                .replace_all(text, NoExpand(replacement))
                .into_owned()
        };
        (out, count)
    }
}

/// In regex mode `\n` and `\t` in the replacement mean newline and tab.
fn unescape_replacement(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('n') => {
                    out.push('\n');
                    chars.next();
                }
                Some('t') => {
                    out.push('\t');
                    chars.next();
                }
                Some('\\') => {
                    out.push('\\');
                    chars.next();
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(p: &str) -> Query {
        Query {
            pattern: p.into(),
            ..Default::default()
        }
    }

    #[test]
    fn literal_is_case_insensitive_by_default() {
        let m = q("prod").compile().unwrap();
        assert_eq!(m.find_all("Prod prod PROD"), vec![0..4, 5..9, 10..14]);
        // Regex metacharacters are literal.
        let m = q("a.b").compile().unwrap();
        assert_eq!(m.find_all("a.b axb"), vec![0..3]);
        assert_eq!(m.replace_all("a.b", "$1").0, "$1");
    }

    #[test]
    fn whole_word_and_case() {
        let m = Query {
            pattern: "Env".into(),
            whole_word: true,
            case_sensitive: true,
            ..Default::default()
        }
        .compile()
        .unwrap();
        assert_eq!(m.find_all("Env Environment env Env"), vec![0..3, 20..23]);
    }

    #[test]
    fn regex_with_captures() {
        let m = Query {
            pattern: r#"Server=([^;]+);"#.into(),
            regex: true,
            ..Default::default()
        }
        .compile()
        .unwrap();
        let text = "Server=old-sql;Database=x;";
        let (out, n) = m.replace_all(text, "Server=new-sql;/*was $1*/");
        assert_eq!(n, 1);
        assert_eq!(out, "Server=new-sql;/*was old-sql*/Database=x;");
        assert_eq!(m.replacement_for(text, 0..15, "<$1>"), "<old-sql>");
    }

    #[test]
    fn multiline_anchors_and_escapes() {
        let m = Query {
            pattern: r"^\s+$".into(),
            regex: true,
            ..Default::default()
        }
        .compile()
        .unwrap();
        assert_eq!(m.find_all("a\n   \nb").len(), 1);
        let m = Query {
            pattern: ",".into(),
            regex: true,
            ..Default::default()
        }
        .compile()
        .unwrap();
        assert_eq!(m.replace_all("a,b", ",\\n").0, "a,\nb");
    }

    #[test]
    fn bad_regex_reports_error() {
        let err = Query {
            pattern: "(".into(),
            regex: true,
            ..Default::default()
        }
        .compile()
        .unwrap_err();
        assert!(!err.is_empty());
    }
}
