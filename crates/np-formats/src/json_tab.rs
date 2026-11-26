//! Tab as a small JSON snippet, for quick typing:
//!
//! * After a `,` or `{` that ends a line inside an object (or on a blank line
//!   inside one after either), Tab starts the next member: a new line with
//!   `"": ` and the caret between the quotes.
//! * Inside a key, Tab jumps to its value: after `": ` (adding `: ` when the
//!   key has no colon yet).
//!
//! Anywhere else it returns `None` and Tab indents as usual. Only the text
//! before the caret is scanned, so it works while the document is mid-edit
//! and does not parse.

use std::ops::Range;

/// Replace `range` with `text`, then put the caret at `caret` (an offset in
/// the text after the edit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabEdit {
    pub range: Range<usize>,
    pub text: String,
    pub caret: usize,
}

/// What Tab does at `selection` in `src`, or `None` to indent as usual.
pub fn tab_action(src: &str, selection: Range<usize>) -> Option<TabEdit> {
    if !selection.is_empty() || selection.end > src.len() || !src.is_char_boundary(selection.end) {
        return None;
    }
    let caret = selection.end;
    jump_to_value(src, caret).or_else(|| start_member(src, caret))
}

/// Inside the key of a member line (`"Na|me"` or `"Name|": 1`): move past `": `.
fn jump_to_value(src: &str, caret: usize) -> Option<TabEdit> {
    let line_start = src[..caret].rfind('\n').map_or(0, |i| i + 1);
    let line_end = src[caret..].find('\n').map_or(src.len(), |i| caret + i);
    let before = &src[line_start..caret];
    let lead = before.len() - before.trim_start().len();
    // The line starts with the key, and the caret is inside it: one quote
    // before the caret (no escapes in between).
    if !before[lead..].starts_with('"') || unescaped_quotes(&before[lead..]) != 1 {
        return None;
    }
    if !matches!(container_at(src, line_start), Some('{')) {
        return None;
    }
    let after = &src[caret..line_end];
    let close = closing_quote(after)?;
    let rest = &after[close + 1..];
    let gap = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    let at = caret + close + 1 + gap;
    if rest[gap..].starts_with(':') {
        // `": ` or `":`: land after the colon and one space.
        let after_colon = &src[at + 1..line_end];
        let space = after_colon.len() - after_colon.trim_start_matches([' ', '\t']).len();
        if space == 0 {
            return Some(TabEdit { range: at + 1..at + 1, text: " ".into(), caret: at + 2 });
        }
        return Some(TabEdit { range: caret..caret, text: String::new(), caret: at + 1 + space.min(1) });
    }
    // No colon yet: add one.
    let q = caret + close + 1;
    Some(TabEdit { range: q..q, text: ": ".into(), caret: q + 2 })
}

/// After `,` or `{` at the end of a line inside an object: a new member.
fn start_member(src: &str, caret: usize) -> Option<TabEdit> {
    let line_start = src[..caret].rfind('\n').map_or(0, |i| i + 1);
    let line_end = src[caret..].find('\n').map_or(src.len(), |i| caret + i);
    if !src[caret..line_end].trim().is_empty() {
        return None;
    }
    let before = &src[line_start..caret];
    let blank_line = before.trim().is_empty();
    // The last thing typed before the caret, across blank lines.
    let prev = src[..caret].trim_end();
    let last = prev.chars().last()?;
    if last != ',' && last != '{' {
        return None;
    }
    if container_at(src, caret) != Some('{') {
        return None;
    }
    if blank_line {
        return Some(TabEdit { range: caret..caret, text: "\"\": ".into(), caret: caret + 1 });
    }
    let line = &src[line_start..line_end];
    let indent = &line[..line.len() - line.trim_start().len()];
    let indent = if last == '{' { format!("{indent}{}", indent_unit(src)) } else { indent.to_string() };
    let text = format!("\n{indent}\"\": ");
    let at = caret + 1 + indent.len() + 1;
    // Drop spaces after the `,` that the caret sat beyond.
    Some(TabEdit { range: caret..caret, text, caret: at })
}

/// The innermost open `{` or `[` at `offset` (strings and comments skipped).
fn container_at(src: &str, offset: usize) -> Option<char> {
    let bytes = &src.as_bytes()[..offset];
    let mut stack = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'{' => stack.push('{'),
            b'[' => stack.push('['),
            b'}' | b']' => {
                stack.pop();
            }
            _ => {}
        }
        i += 1;
    }
    stack.pop()
}

/// The file's indentation step: a tab, or the smallest indentation of any
/// line (2 spaces when nothing is indented).
fn indent_unit(src: &str) -> String {
    let mut smallest: Option<usize> = None;
    for line in src.lines().take(2000) {
        let ws = &line[..line.len() - line.trim_start().len()];
        if ws.is_empty() || line.trim().is_empty() {
            continue;
        }
        if ws.starts_with('\t') {
            return "\t".into();
        }
        smallest = Some(smallest.map_or(ws.len(), |s| s.min(ws.len())));
    }
    " ".repeat(smallest.unwrap_or(2).clamp(1, 8))
}

fn unescaped_quotes(s: &str) -> usize {
    let b = s.as_bytes();
    (0..b.len()).filter(|&i| b[i] == b'"' && (i == 0 || b[i - 1] != b'\\')).count()
}

fn closing_quote(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    (0..b.len()).find(|&i| b[i] == b'"' && (i == 0 || b[i - 1] != b'\\'))
}

#[cfg(test)]
mod tests {
    use super::tab_action;

    /// Apply Tab at `|` and return the result with the caret as `|`.
    fn tab(with_caret: &str) -> Option<String> {
        let at = with_caret.find('|').unwrap();
        let src = with_caret.replacen('|', "", 1);
        let e = tab_action(&src, at..at)?;
        let mut out = src.clone();
        out.replace_range(e.range.clone(), &e.text);
        out.insert(e.caret, '|');
        Some(out)
    }

    #[test]
    fn after_a_comma_tab_starts_the_next_key() {
        assert_eq!(tab("{\n  \"a\": 1,|\n}").unwrap(), "{\n  \"a\": 1,\n  \"|\": \n}");
        // After a closing bracket too (the case from the screenshot).
        assert_eq!(tab("{\n  \"hi\": [\n    \"x\"\n  ],|\n}").unwrap(), "{\n  \"hi\": [\n    \"x\"\n  ],\n  \"|\": \n}");
        // After `{`: one step deeper, in the file's own indentation.
        assert_eq!(tab("{\n    \"a\": {|\n    }\n}").unwrap(), "{\n    \"a\": {\n        \"|\": \n    }\n}");
        // On a blank line after a comma (Enter, then Tab).
        assert_eq!(tab("{\n  \"a\": 1,\n  |\n}").unwrap(), "{\n  \"a\": 1,\n  \"|\": \n}");
    }

    #[test]
    fn tab_in_a_key_jumps_to_its_value() {
        assert_eq!(tab("{\n  \"Na|\": \n}").unwrap(), "{\n  \"Na\": |\n}");
        assert_eq!(tab("{\n  \"Name|\": 1\n}").unwrap(), "{\n  \"Name\": |1\n}");
        // No colon yet: one is added.
        assert_eq!(tab("{\n  \"Name|\"\n}").unwrap(), "{\n  \"Name\": |\n}");
        // `":` without a space gets one.
        assert_eq!(tab("{\n  \"Name|\":1\n}").unwrap(), "{\n  \"Name\": |1\n}");
    }

    #[test]
    fn elsewhere_tab_indents_as_usual() {
        assert_eq!(tab("{\n  \"a\": [\n    1,|\n  ]\n}"), None, "in an array: no key");
        assert_eq!(tab("{\n  \"a\": \"x|y\"\n}"), None, "in a value");
        assert_eq!(tab("{\n  \"a\": 1|\n}"), None, "no comma yet");
        assert_eq!(tab("{\n  \"a\": 1,| \"b\": 2\n}"), None, "text after the caret");
        assert_eq!(tab("{ \"s\": \"{,\",|\n}").map(|s| s.contains("\"|\"")), Some(true), "braces in strings are skipped");
    }
}
