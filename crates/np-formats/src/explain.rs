//! Say exactly where a problem is: the key path it sits under, the whole token
//! at fault, and for unclosed objects the place they were opened.
//!
//! Runs after a health check, over the same text given as chunks (a rope's
//! chunks), in one pass and without copying the text. Only the issues are
//! changed; a document without issues is not scanned.

use std::ops::Range;

use crate::{Related, Report, Severity};

/// A position while scanning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pos {
    offset: usize,
    line: usize,
    col: usize,
}

#[derive(Clone, Debug)]
struct Frame {
    array: bool,
    /// Its name in the path: the member key, or the index in a parent array.
    name: Option<String>,
    /// Items seen so far (arrays).
    index: usize,
    open: Pos,
    /// Indentation of the line the bracket is on.
    indent: usize,
}

/// A closing bracket indented like an outer level: the frame it closed was
/// probably left open and this bracket meant for its parent.
#[derive(Clone, Debug)]
struct Suspect {
    name: String,
    path: Vec<String>,
    open: Pos,
    close: Pos,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Str,
    Esc,
    Slash,
    LineComment,
    BlockComment,
    BlockStar,
    Scalar,
}

/// What the scan learned at an issue's offset.
#[derive(Clone, Debug, Default)]
struct Found {
    path: Vec<String>,
    /// The member whose value came last (for "missing comma").
    member: Option<String>,
    last_value_end: Option<Pos>,
    token_end: Option<usize>,
}

fn join(path: &[String]) -> Option<String> {
    (!path.is_empty()).then(|| path.join(":"))
}

/// Add paths, whole-token ranges, related places and clearer messages to a
/// JSON health report. `chunks` is the same text the report was made from.
pub fn json<'a>(report: &mut Report, chunks: impl IntoIterator<Item = &'a str>) {
    if report.issues.is_empty() {
        return;
    }
    // Issues by offset; answered in one pass.
    let mut order: Vec<usize> = (0..report.issues.len()).collect();
    order.sort_by_key(|&i| report.issues[i].range.start);
    let mut found: Vec<Found> = vec![Found::default(); report.issues.len()];
    let mut next_q = 0;
    // Issues whose token is being read (to widen their range to it).
    let mut widening: Vec<usize> = Vec::new();

    let mut stack: Vec<Frame> = Vec::new();
    let mut member: Option<String> = None;
    let mut key_buf = String::new();
    let mut last_str: Option<String> = None;
    let mut last_value_end: Option<Pos> = None;
    let mut suspect: Option<Suspect> = None;
    let mut mode = Mode::Normal;
    let mut pos = Pos::default();
    let mut indent = 0usize;
    let mut line_has_content = false;
    let mut last_content = Pos::default();

    let path_now = |stack: &[Frame], member: &Option<String>| -> Vec<String> {
        let mut p: Vec<String> = stack.iter().filter_map(|f| f.name.clone()).collect();
        match stack.last() {
            Some(f) if f.array => p.push(f.index.to_string()),
            Some(_) => p.extend(member.clone()),
            None => {}
        }
        p
    };

    for chunk in chunks {
        for &b in chunk.as_bytes() {
            // Issues starting here: record the context.
            while next_q < order.len() && report.issues[order[next_q]].range.start <= pos.offset {
                let i = order[next_q];
                found[i] = Found {
                    path: path_now(&stack, &member),
                    member: member.clone(),
                    last_value_end,
                    token_end: None,
                };
                if report.issues[i].range.start == pos.offset {
                    widening.push(i);
                }
                next_q += 1;
            }
            // Strings, comments and scalars consume their bytes; anything
            // else is structure.
            let mut consumed = true;
            match mode {
                Mode::Str => match b {
                    b'\\' => mode = Mode::Esc,
                    b'"' => {
                        mode = Mode::Normal;
                        last_str = Some(std::mem::take(&mut key_buf));
                        last_value_end = Some(Pos { offset: pos.offset + 1, ..pos });
                        for i in widening.drain(..) {
                            found[i].token_end = Some(pos.offset + 1);
                        }
                    }
                    b'\n' => {
                        // Unterminated: the string stops at the line end.
                        mode = Mode::Normal;
                        for i in widening.drain(..) {
                            found[i].token_end = Some(pos.offset);
                        }
                    }
                    _ => {
                        if key_buf.len() < 200 {
                            key_buf.push(b as char);
                        }
                    }
                },
                Mode::Esc => mode = Mode::Str,
                Mode::Slash => match b {
                    b'/' => mode = Mode::LineComment,
                    b'*' => mode = Mode::BlockComment,
                    _ => {
                        mode = Mode::Normal;
                        consumed = false;
                    }
                },
                Mode::LineComment => {
                    if b == b'\n' {
                        mode = Mode::Normal;
                    }
                }
                Mode::BlockComment | Mode::BlockStar => {
                    mode = match (mode, b) {
                        (Mode::BlockStar, b'/') => Mode::Normal,
                        (_, b'*') => Mode::BlockStar,
                        _ => Mode::BlockComment,
                    }
                }
                Mode::Scalar => {
                    if matches!(b, b',' | b'}' | b']' | b':' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'/') {
                        mode = Mode::Normal;
                        last_value_end = Some(pos);
                        for i in widening.drain(..) {
                            found[i].token_end = Some(pos.offset);
                        }
                        consumed = false;
                    }
                }
                Mode::Normal => consumed = false,
            }
            if !consumed {
                let first_on_line = !line_has_content;
                match b {
                    b'"' => {
                        mode = Mode::Str;
                        key_buf.clear();
                    }
                    b'/' => mode = Mode::Slash,
                    b'{' | b'[' => {
                        let name = match stack.last() {
                            Some(f) if f.array => Some(f.index.to_string()),
                            Some(_) => member.take(),
                            None => None,
                        };
                        stack.push(Frame {
                            array: b == b'[',
                            name,
                            index: 0,
                            open: pos,
                            indent,
                        });
                        member = None;
                        for i in widening.drain(..) {
                            found[i].token_end = Some(pos.offset + 1);
                        }
                    }
                    b'}' | b']' => {
                        if let Some(f) = stack.pop()
                            && first_on_line
                            && indent < f.indent
                            && suspect.is_none()
                        {
                            let mut path: Vec<String> = stack.iter().filter_map(|f| f.name.clone()).collect();
                            path.extend(f.name.clone());
                            suspect = Some(Suspect {
                                name: f.name.clone().unwrap_or_default(),
                                path,
                                open: f.open,
                                close: pos,
                            });
                        }
                        member = None;
                        last_value_end = Some(Pos { offset: pos.offset + 1, ..pos });
                        for i in widening.drain(..) {
                            found[i].token_end = Some(pos.offset + 1);
                        }
                    }
                    b':' => member = last_str.take(),
                    b',' => {
                        match stack.last_mut() {
                            Some(f) if f.array => f.index += 1,
                            _ => member = None,
                        }
                        for i in widening.drain(..) {
                            found[i].token_end = Some(pos.offset + 1);
                        }
                    }
                    b' ' | b'\t' | b'\r' | b'\n' => {}
                    _ => mode = Mode::Scalar,
                }
            }
            // Line bookkeeping.
            if b == b'\n' {
                pos.line += 1;
                pos.col = 0;
                indent = 0;
                line_has_content = false;
            } else {
                if (b & 0xC0) != 0x80 {
                    pos.col += 1;
                }
                if b == b' ' || b == b'\t' {
                    if !line_has_content {
                        indent += 1;
                    }
                } else if b != b'\r' {
                    line_has_content = true;
                    last_content = pos;
                }
            }
            pos.offset += 1;
        }
    }
    // Issues at or past the end of the text.
    while next_q < order.len() {
        let i = order[next_q];
        found[i] = Found {
            path: path_now(&stack, &member),
            member: member.clone(),
            last_value_end,
            token_end: None,
        };
        next_q += 1;
    }
    let total = pos.offset;
    let end_of_file = Pos { offset: total, ..pos };

    for (i, issue) in report.issues.iter_mut().enumerate() {
        let f = &found[i];
        issue.path = join(&f.path);
        if issue.message.contains("is not a JSON escape") {
            // Just the backslash and the letter after it.
            issue.range = issue.range.start..issue.range.start + 2;
        } else if let Some(end) = f.token_end.filter(|&e| e > issue.range.start) {
            issue.range = issue.range.start..end;
        }
        if issue.severity != Severity::Error {
            continue;
        }
        let at_end = issue.range.start >= total || issue.range.start > last_content.offset;
        if issue.message.starts_with("Missing `,` between") {
            let after = match &f.member {
                Some(k) => format!("the value of \"{k}\""),
                None => "the previous item".into(),
            };
            issue.message = format!("Missing `,` after {after}");
            if let Some(end) = f.last_value_end {
                issue.related = Some(Box::new(Related {
                    line: end.line,
                    column: end.col,
                    range: end.offset..end.offset,
                    message: "add `,` here".into(),
                }));
            }
        } else if at_end && !stack.is_empty() {
            // The file ends inside an object or array: name the one left open.
            let describe = |f: &Frame| {
                let what = if f.array { "array" } else { "object" };
                match &f.name {
                    Some(n) => format!("The {what} \"{n}\""),
                    None => format!("The top-level {what}"),
                }
            };
            let close = |f: &Frame| if f.array { "]" } else { "}" };
            match &suspect {
                Some(s) => {
                    issue.message = format!(
                        "The object \"{}\" (line {}) is probably missing its `}}`: the `}}` on line {} is indented like an outer level, so it closes the wrong object",
                        s.name,
                        s.open.line + 1,
                        s.close.line + 1
                    );
                    issue.line = s.open.line;
                    issue.column = s.open.col;
                    issue.range = s.open.offset..s.open.offset + 1;
                    issue.related = Some(Box::new(Related {
                        line: s.close.line,
                        column: s.close.col,
                        range: s.close.offset..s.close.offset + 1,
                        message: "this `}` belongs to an outer level".into(),
                    }));
                    issue.path = join(&s.path);
                    continue;
                }
                None => {
                    let top = stack.last().unwrap();
                    issue.message = format!(
                        "{} (line {}) is never closed: add `{}`",
                        describe(top),
                        top.open.line + 1,
                        close(top)
                    );
                    issue.line = top.open.line;
                    issue.column = top.open.col;
                    issue.range = top.open.offset..top.open.offset + 1;
                    issue.related = Some(Box::new(Related {
                        line: end_of_file.line,
                        column: end_of_file.col,
                        range: total..total,
                        message: "the file ends here".into(),
                    }));
                }
            }
            // The path is that of the open object.
            let depth = stack.len();
            let names: Vec<String> = stack.iter().take(depth).filter_map(|f| f.name.clone()).collect();
            issue.path = join(&names);
        }
    }
}

/// YAML: key paths from indentation, whole-line ranges, clearer messages.
/// Issues from the YAML checker carry lines but no byte ranges.
pub fn yaml<'a>(report: &mut Report, chunks: impl IntoIterator<Item = &'a str>) {
    if report.issues.is_empty() {
        return;
    }
    let last_line = report.issues.iter().map(|i| i.line).max().unwrap_or(0);
    // For each line up to the last issue: (start offset, content range, key path).
    let mut lines: Vec<(Range<usize>, Vec<String>)> = Vec::with_capacity(last_line + 1);
    let mut indents: Vec<usize> = Vec::with_capacity(last_line + 1);
    let mut cur = String::new();
    let mut offset = 0usize;
    let mut start = 0usize;
    // (indentation, path segment, is a list index)
    let mut stack: Vec<(usize, String, bool)> = Vec::new();
    let key_of = |item: &str| -> Option<String> {
        let (k, rest) = item.split_once(':')?;
        let quoted = k.starts_with('"') || k.starts_with('\'');
        (quoted || (!k.trim().is_empty() && !k.contains(' ')))
            .then_some(())
            .filter(|_| rest.is_empty() || rest.starts_with(' '))?;
        Some(k.trim().trim_matches('"').trim_matches('\'').to_string())
    };
    let mut finish = |line: &str, start: usize| -> (Range<usize>, Vec<String>) {
        let body = line.trim_end_matches('\r');
        let ind = body.len() - body.trim_start().len();
        let content = body.trim();
        let range = start + ind..start + ind + content.len();
        let segments = |stack: &Vec<(usize, String, bool)>| stack.iter().map(|(_, k, _)| k.clone()).collect();
        if content.is_empty() || content.starts_with('#') {
            return (range, segments(&stack));
        }
        let mut prev_index: Option<usize> = None;
        while let Some((i, seg, is_index)) = stack.last() {
            if *i < ind {
                break;
            }
            if *i == ind && *is_index {
                prev_index = seg.parse().ok();
            }
            stack.pop();
        }
        if let Some(item) = content.strip_prefix("- ").or((content == "-").then_some("")) {
            let index = prev_index.map_or(0, |p| p + 1);
            stack.push((ind, index.to_string(), true));
            if let Some(k) = key_of(item) {
                stack.push((ind + 2, k, false));
            }
        } else if let Some(k) = key_of(content) {
            stack.push((ind, k, false));
        }
        (range, segments(&stack))
    };
    'outer: for chunk in chunks {
        for ch in chunk.chars() {
            if ch == '\n' {
                indents.push(cur.len() - cur.trim_start().len());
                lines.push(finish(&cur, start));
                cur.clear();
                start = offset + 1;
                if lines.len() > last_line {
                    break 'outer;
                }
            } else if cur.len() < 4096 {
                cur.push(ch);
            }
            offset += ch.len_utf8();
        }
    }
    if lines.len() <= last_line {
        indents.push(cur.len() - cur.trim_start().len());
        lines.push(finish(&cur, start));
    }
    for issue in &mut report.issues {
        let Some((range, path)) = lines.get(issue.line) else { continue };
        issue.path = join(path);
        if issue.range.is_empty() {
            // Columns count characters; indentation is spaces.
            issue.column = indents[issue.line];
            issue.range = range.clone();
        }
        if issue.message.starts_with("Mapping values are not allowed") {
            issue.message = "Unexpected `:` on this line: its indentation does not fit the lines above, or a value containing `: ` needs quotes".into();
        } else if issue.message.starts_with("Did not find expected key")
            || issue.message.starts_with("Did not find expected")
        {
            issue.message = format!("{} (check the indentation of this line and the one above)", issue.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(src: &str) -> Report {
        let mut r = crate::json::check(src);
        // Odd chunk sizes: the scan must not depend on them.
        let chunks: Vec<&str> = {
            let mut v = Vec::new();
            let mut i = 0;
            while i < src.len() {
                let mut j = (i + 3).min(src.len());
                while !src.is_char_boundary(j) {
                    j += 1;
                }
                v.push(&src[i..j]);
                i = j;
            }
            v
        };
        json(&mut r, chunks);
        r
    }

    #[test]
    fn missing_comma_names_the_key_and_where_to_add_it() {
        let src = "{\n  \"Logging\": {\n    \"LogLevel\": {\n      \"Default\": \"Information\"\n      \"Microsoft\": \"Warning\"\n    }\n  }\n}\n";
        let r = check(src);
        let i = &r.issues[0];
        assert_eq!(i.message, "Missing `,` after the value of \"Default\"");
        assert_eq!(i.path.as_deref(), Some("Logging:LogLevel:Default"));
        assert_eq!(&src[i.range.clone()], "\"Microsoft\"");
        let rel = i.related.as_ref().unwrap();
        assert_eq!((rel.line, rel.message.as_str()), (3, "add `,` here"));
        assert_eq!(&src[rel.range.start - 1..rel.range.start], "\"");
    }

    #[test]
    fn unclosed_object_is_named_with_where_it_opened() {
        let src = "{\n  \"A\": {\n    \"B\": 1\n";
        let i = &check(src).issues[0];
        assert_eq!(i.message, "The object \"A\" (line 2) is never closed: add `}`");
        assert_eq!(i.line, 1);
        assert_eq!(&src[i.range.clone()], "{");
        assert_eq!(i.related.as_ref().unwrap().message, "the file ends here");
    }

    #[test]
    fn misplaced_brace_points_at_the_object_left_open() {
        let src = "{\n  \"ConnectionStrings\": {\n    \"Main\": \"x\"\n  ,\n  \"AllowedHosts\": \"*\"\n}\n";
        let i = &check(src).issues[0];
        assert!(i.message.starts_with("The object \"ConnectionStrings\" (line 2) is probably missing its `}`"), "{}", i.message);
        assert_eq!(i.line, 1);
        assert_eq!(i.related.as_ref().unwrap().line, 5);
    }

    #[test]
    fn bad_values_get_their_whole_token_and_path() {
        let src = "{\n  \"Kestrel\": { \"Endpoints\": [ { \"Port\": 80a } ] }\n}\n";
        let i = &check(src).issues[0];
        assert_eq!(&src[i.range.clone()], "80a");
        assert_eq!(i.path.as_deref(), Some("Kestrel:Endpoints:0:Port"));
        let src = "{ \"A\": { \"B\": 'x' } }";
        let i = &check(src).issues[0];
        assert_eq!(i.path.as_deref(), Some("A:B"));
    }

    #[test]
    fn warnings_get_paths_too() {
        let src = "{\n  \"Serilog\": { \"MinimumLevel\": \"Info\", \"minimumlevel\": \"Debug\" },\n}\n";
        let r = check(src);
        let dup = r.issues.iter().find(|i| i.severity == Severity::Warning).unwrap();
        assert_eq!(dup.path.as_deref(), Some("Serilog"));
        assert_eq!(&src[dup.range.clone()], "\"minimumlevel\"");
        // The trailing comma after the Serilog object is at the top level.
        let comma = r.issues.iter().find(|i| i.severity == Severity::Info).unwrap();
        assert_eq!(comma.path, None);
    }

    #[test]
    fn comments_and_strings_with_brackets_do_not_confuse_it() {
        let src = "{\n  // a { comment\n  /* and } this */\n  \"A\": \"{[\",\n  \"B\": {\n";
        let i = &check(src).issues[0];
        assert_eq!(i.message, "The object \"B\" (line 5) is never closed: add `}`");
    }

    #[test]
    fn yaml_paths_and_line_ranges() {
        let src = "Serilog:\n  MinimumLevel: Info\n  WriteTo:\n    - Name: File\n      Args:\n        path: x\n        path: y\n";
        let mut r = crate::yaml::check(src);
        yaml(&mut r, [src]);
        let dup = &r.issues[0];
        assert_eq!(dup.path.as_deref(), Some("Serilog:WriteTo:0:Args:path"));
        assert_eq!(&src[dup.range.clone()], "path: y");
        let src = "Serilog:\n  MinimumLevel: Info\n   WriteTo: x\n";
        let mut r = crate::yaml::check(src);
        yaml(&mut r, [src]);
        assert!(r.issues[0].message.contains("indentation"), "{}", r.issues[0].message);
        assert_eq!(&src[r.issues[0].range.clone()], "WriteTo: x");
        assert_eq!(r.issues[0].column, 3);
    }
}
