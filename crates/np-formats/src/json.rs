//! Lenient JSON for `appsettings*.json`, `launchSettings.json` and friends.
//!
//! .NET's JSON configuration provider accepts `//` and `/* */` comments and
//! trailing commas, so those are not errors here. Things that silently bite in
//! production are reported instead: duplicate keys (the last one wins, and .NET
//! compares keys case-insensitively) and outright syntax errors.

use std::ops::Range;

use crate::{Entry, Issue, LineIndex, Report, Severity};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tok {
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Colon,
    Comma,
    Str,
    Scalar,
    LineComment,
    BlockComment,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Tok,
    span: Range<usize>,
}

impl Token {
    fn is_comment(&self) -> bool {
        matches!(self.kind, Tok::LineComment | Tok::BlockComment)
    }
}

#[derive(Debug)]
pub struct SyntaxError {
    pub offset: usize,
    pub message: String,
}

/// A bad token as an error message quotes it: its start only when long, so a
/// key or password pasted without quotes is not repeated in a notice.
pub(crate) fn token_shown(raw: &str) -> String {
    if raw.chars().count() <= 16 {
        return raw.to_string();
    }
    format!("{}\u{2026}", raw.chars().take(6).collect::<String>())
}

fn lex(src: &str) -> Result<Vec<Token>, SyntaxError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        let simple = match c {
            b'{' => Some(Tok::LBrace),
            b'}' => Some(Tok::RBrace),
            b'[' => Some(Tok::LBracket),
            b']' => Some(Tok::RBracket),
            b':' => Some(Tok::Colon),
            b',' => Some(Tok::Comma),
            _ => None,
        };
        if let Some(kind) = simple {
            out.push(Token {
                kind,
                span: i..i + 1,
            });
            i += 1;
            continue;
        }
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            0xEF if b[i..].starts_with(&[0xEF, 0xBB, 0xBF]) => i += 3,
            b'"' => {
                i += 1;
                loop {
                    match b.get(i) {
                        None | Some(b'\n') => {
                            return Err(SyntaxError {
                                offset: start,
                                message: "Unterminated string".into(),
                            });
                        }
                        Some(b'\\') => {
                            if let Some(&e) = b.get(i + 1)
                                && !valid_escape(e)
                            {
                                return Err(SyntaxError {
                                    offset: i,
                                    message: bad_escape_message(e),
                                });
                            }
                            i += 2
                        }
                        Some(b'"') => {
                            i += 1;
                            break;
                        }
                        Some(_) => i += 1,
                    }
                }
                out.push(Token {
                    kind: Tok::Str,
                    span: start..i,
                });
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                let end = if i > start && b[i - 1] == b'\r' {
                    i - 1
                } else {
                    i
                };
                out.push(Token {
                    kind: Tok::LineComment,
                    span: start..end,
                });
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                match src[i + 2..].find("*/") {
                    Some(rel) => i = i + 2 + rel + 2,
                    None => {
                        return Err(SyntaxError {
                            offset: start,
                            message: "Unterminated /* comment".into(),
                        });
                    }
                }
                out.push(Token {
                    kind: Tok::BlockComment,
                    span: start..i,
                });
            }
            c if c == b'-' || c == b'+' || c == b'.' || c.is_ascii_alphanumeric() => {
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'+' | b'.'))
                {
                    i += 1;
                }
                let raw = &src[start..i];
                let valid = matches!(raw, "true" | "false" | "null") || is_json_number(raw);
                if !valid {
                    return Err(SyntaxError {
                        offset: start,
                        message: format!("Unexpected `{}` (strings need double quotes)", token_shown(raw)),
                    });
                }
                out.push(Token {
                    kind: Tok::Scalar,
                    span: start..i,
                });
            }
            b'\'' => {
                return Err(SyntaxError {
                    offset: start,
                    message: "Strings must use double quotes, not single quotes".into(),
                });
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('?');
                return Err(SyntaxError {
                    offset: start,
                    message: format!("Unexpected character `{ch}`"),
                });
            }
        }
    }
    Ok(out)
}

pub(crate) fn is_json_number(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, rest) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    if int.is_empty() || (int.len() > 1 && int.starts_with('0')) {
        return false;
    }
    let rest = match rest.strip_prefix('.') {
        Some(r) => {
            let n = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
            if n == 0 {
                return false;
            }
            &r[n..]
        }
        None => rest,
    };
    match rest.strip_prefix(['e', 'E']) {
        Some(r) => {
            let r = r.strip_prefix(['+', '-']).unwrap_or(r);
            !r.is_empty() && r.chars().all(|c| c.is_ascii_digit())
        }
        None => rest.is_empty(),
    }
}

/// A parsed value with its source span.
#[derive(Clone, Debug)]
pub enum Node {
    Object {
        members: Vec<Member>,
        span: Range<usize>,
    },
    Array {
        items: Vec<Node>,
        span: Range<usize>,
    },
    Scalar {
        raw: String,
        span: Range<usize>,
    },
}

#[derive(Clone, Debug)]
pub struct Member {
    pub key: String,
    pub key_span: Range<usize>,
    pub value: Node,
}

impl Node {
    pub fn span(&self) -> Range<usize> {
        match self {
            Node::Object { span, .. } | Node::Array { span, .. } | Node::Scalar { span, .. } => {
                span.clone()
            }
        }
    }
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    issues: Vec<(Severity, Range<usize>, String)>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn err_here(&self, message: impl Into<String>) -> SyntaxError {
        let offset = self
            .peek()
            .map(|t| t.span.start)
            .unwrap_or(self.src.trim_end().len());
        SyntaxError {
            offset,
            message: message.into(),
        }
    }

    fn expect(&mut self, kind: Tok, what: &str) -> Result<Token, SyntaxError> {
        match self.peek() {
            Some(t) if t.kind == kind => {
                let t = t.clone();
                self.pos += 1;
                Ok(t)
            }
            Some(t) => {
                let found = &self.src[t.span.clone()];
                Err(self.err_here(format!("Expected {what}, found `{found}`")))
            }
            None => Err(self.err_here(format!("Expected {what}, reached end of file"))),
        }
    }

    fn value(&mut self) -> Result<Node, SyntaxError> {
        let Some(t) = self.peek().cloned() else {
            return Err(self.err_here("Expected a value, reached end of file"));
        };
        match t.kind {
            Tok::LBrace => self.object(),
            Tok::LBracket => self.array(),
            Tok::Str | Tok::Scalar => {
                self.pos += 1;
                Ok(Node::Scalar {
                    raw: self.src[t.span.clone()].to_string(),
                    span: t.span,
                })
            }
            _ => Err(self.err_here(format!("Expected a value, found `{}`", &self.src[t.span]))),
        }
    }

    fn object(&mut self) -> Result<Node, SyntaxError> {
        let open = self.expect(Tok::LBrace, "`{`")?;
        let mut members: Vec<Member> = Vec::new();
        // Lowercased key → member index, for duplicate detection in O(1).
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        loop {
            if let Some(t) = self.peek()
                && t.kind == Tok::RBrace
            {
                let close = t.span.clone();
                self.pos += 1;
                return Ok(Node::Object {
                    members,
                    span: open.span.start..close.end,
                });
            }
            let key_tok = self.expect(Tok::Str, "a property name in double quotes or `}`")?;
            let key = unquote(&self.src[key_tok.span.clone()]);
            if let Some(prev) = seen.get(&key.to_lowercase()).map(|&i| &members[i]) {
                let (line, _) = LineIndex::new(self.src).position(prev.key_span.start);
                let msg = if prev.key == key {
                    format!(
                        "Duplicate key \"{key}\" (first on line {}): the last value wins",
                        line + 1
                    )
                } else {
                    format!(
                        "Key \"{key}\" clashes with \"{}\" on line {}: .NET configuration keys are case-insensitive, so the last value wins",
                        prev.key,
                        line + 1
                    )
                };
                self.issues
                    .push((Severity::Warning, key_tok.span.clone(), msg));
            }
            self.expect(Tok::Colon, "`:` after the property name")?;
            let value = self.value()?;
            seen.entry(key.to_lowercase()).or_insert(members.len());
            members.push(Member {
                key,
                key_span: key_tok.span,
                value,
            });
            match self.peek().map(|t| t.kind) {
                Some(Tok::Comma) => {
                    let comma = self.peek().unwrap().span.clone();
                    self.pos += 1;
                    if self.peek().map(|t| t.kind) == Some(Tok::RBrace) {
                        self.issues.push((
                            Severity::Info,
                            comma,
                            "Trailing comma (accepted by .NET, rejected by strict JSON)".into(),
                        ));
                    }
                }
                Some(Tok::RBrace) => {}
                Some(Tok::Str) => return Err(self.err_here("Missing `,` between properties")),
                _ => return Err(self.err_here("Expected `,` or `}`")),
            }
        }
    }

    fn array(&mut self) -> Result<Node, SyntaxError> {
        let open = self.expect(Tok::LBracket, "`[`")?;
        let mut items = Vec::new();
        loop {
            if let Some(t) = self.peek()
                && t.kind == Tok::RBracket
            {
                let close = t.span.clone();
                self.pos += 1;
                return Ok(Node::Array {
                    items,
                    span: open.span.start..close.end,
                });
            }
            items.push(self.value()?);
            match self.peek().map(|t| t.kind) {
                Some(Tok::Comma) => {
                    let comma = self.peek().unwrap().span.clone();
                    self.pos += 1;
                    if self.peek().map(|t| t.kind) == Some(Tok::RBracket) {
                        self.issues.push((
                            Severity::Info,
                            comma,
                            "Trailing comma (accepted by .NET, rejected by strict JSON)".into(),
                        ));
                    }
                }
                Some(Tok::RBracket) => {}
                Some(Tok::Str | Tok::Scalar | Tok::LBrace | Tok::LBracket) => {
                    return Err(self.err_here("Missing `,` between array items"));
                }
                _ => return Err(self.err_here("Expected `,` or `]`")),
            }
        }
    }
}

/// The byte after a `\\` in a JSON string that .NET's reader accepts.
pub(crate) fn valid_escape(b: u8) -> bool {
    matches!(b, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' | b'u')
}

pub(crate) fn bad_escape_message(b: u8) -> String {
    let c = if b.is_ascii_graphic() { (b as char).to_string() } else { format!("\\x{b:02x}") };
    format!(
        "`\\{c}` is not a JSON escape, so .NET cannot load this file. For a backslash (as in .\\SQLEXPRESS or a folder path) write two: `\\\\{c}`"
    )
}

pub(crate) fn unquote(raw: &str) -> String {
    let inner = &raw[1..raw.len().saturating_sub(1).max(1)];
    if !inner.contains('\\') {
        return inner.to_string();
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Parse into a tree. Warnings (duplicates, trailing commas) come back with it.
pub fn parse(src: &str) -> Result<(Node, Vec<Issue>), Issue> {
    let index = LineIndex::new(src);
    let to_issue = |e: SyntaxError| {
        let (line, column) = index.position(e.offset);
        Issue {
            severity: Severity::Error,
            line,
            column,
            range: e.offset..(e.offset + 1).min(src.len()),
            message: e.message,
            ..Default::default()
        }
    };
    let toks: Vec<Token> = lex(src)
        .map_err(to_issue)?
        .into_iter()
        .filter(|t| !t.is_comment())
        .collect();
    let mut p = Parser {
        src,
        toks,
        pos: 0,
        issues: Vec::new(),
    };
    if p.peek().is_none() {
        return Err(to_issue(SyntaxError {
            offset: 0,
            message: "The file is empty: expected `{` or `[`".into(),
        }));
    }
    let node = p.value().map_err(to_issue)?;
    if let Some(t) = p.peek() {
        return Err(to_issue(SyntaxError {
            offset: t.span.start,
            message: "Unexpected content after the end of the document".into(),
        }));
    }
    let issues = p
        .issues
        .into_iter()
        .map(|(severity, range, message)| {
            let (line, column) = index.position(range.start);
            Issue {
                severity,
                line,
                column,
                range,
                message,
                ..Default::default()
            }
        })
        .collect();
    Ok((node, issues))
}

/// Health check: syntax errors, duplicate keys and other gotchas.
pub fn check(src: &str) -> Report {
    match parse(src) {
        Ok((_, issues)) => Report { issues },
        Err(issue) => Report {
            issues: vec![issue],
        },
    }
}

/// Re-indent JSON, keeping comments, key order, number spelling and trailing
/// commas exactly as written.
pub fn format(src: &str, indent: &str) -> Result<String, Issue> {
    // Validate first so we never "format" a broken file into a different one.
    parse(src)?;
    let toks = lex(src).expect("validated above");

    let mut out = String::with_capacity(src.len() + src.len() / 4);
    let mut depth: usize = 0;
    let mut at_line_start = true;
    let mut pending_newline = false;
    let mut prev_end: Option<usize> = None;

    let write = |out: &mut String, at_line_start: &mut bool, depth: usize, s: &str| {
        if *at_line_start {
            for _ in 0..depth {
                out.push_str(indent);
            }
        }
        out.push_str(s);
        *at_line_start = false;
    };
    let newline = |out: &mut String, at_line_start: &mut bool| {
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('\n');
        *at_line_start = true;
    };

    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        let raw = &src[t.span.clone()];
        let same_line_as_prev = prev_end.is_some_and(|e| !src[e..t.span.start].contains('\n'));

        if t.is_comment() {
            if (pending_newline || !at_line_start) && same_line_as_prev {
                out.push(' ');
                out.push_str(raw);
                at_line_start = false;
            } else {
                if !at_line_start {
                    newline(&mut out, &mut at_line_start);
                }
                pending_newline = false;
                // Keep a blank line before a comment block if the source had one.
                if let Some(e) = prev_end
                    && src[e..t.span.start].matches('\n').count() > 1
                    && !out.ends_with("\n\n")
                {
                    out.push('\n');
                }
                write(&mut out, &mut at_line_start, depth, raw);
            }
            if t.kind == Tok::LineComment {
                pending_newline = true;
            }
            prev_end = Some(t.span.end);
            i += 1;
            continue;
        }

        if pending_newline {
            newline(&mut out, &mut at_line_start);
            pending_newline = false;
        }

        match t.kind {
            Tok::LBrace | Tok::LBracket => {
                let close = if t.kind == Tok::LBrace {
                    Tok::RBrace
                } else {
                    Tok::RBracket
                };
                if toks.get(i + 1).map(|n| n.kind) == Some(close) {
                    write(&mut out, &mut at_line_start, depth, raw);
                    out.push_str(&src[toks[i + 1].span.clone()]);
                    prev_end = Some(toks[i + 1].span.end);
                    i += 2;
                    continue;
                }
                write(&mut out, &mut at_line_start, depth, raw);
                depth += 1;
                pending_newline = true;
            }
            Tok::RBrace | Tok::RBracket => {
                depth = depth.saturating_sub(1);
                if !at_line_start {
                    newline(&mut out, &mut at_line_start);
                }
                write(&mut out, &mut at_line_start, depth, raw);
            }
            Tok::Comma => {
                write(&mut out, &mut at_line_start, depth, ",");
                pending_newline = true;
            }
            Tok::Colon => write(&mut out, &mut at_line_start, depth, ": "),
            Tok::Str | Tok::Scalar => write(&mut out, &mut at_line_start, depth, raw),
            Tok::LineComment | Tok::BlockComment => unreachable!(),
        }
        prev_end = Some(t.span.end);
        i += 1;
    }
    while out.ends_with([' ', '\n']) {
        out.pop();
    }
    if src.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Collapse to a single line. Comments are dropped.
pub fn minify(src: &str) -> Result<String, Issue> {
    parse(src)?;
    let toks = lex(src).expect("validated above");
    let mut out = String::with_capacity(src.len());
    for t in toks.iter().filter(|t| !t.is_comment()) {
        out.push_str(&src[t.span.clone()]);
    }
    Ok(out)
}

/// Flatten into .NET configuration key paths: `Logging:LogLevel:Default`,
/// `AllowedHosts`, `Serilog:WriteTo:0:Name`.
pub fn flatten(src: &str) -> Result<Vec<Entry>, Issue> {
    let (node, _) = parse(src)?;
    let index = LineIndex::new(src);
    let mut out = Vec::new();
    walk(&node, String::new(), src, &index, &mut out);
    Ok(out)
}

fn walk(node: &Node, path: String, src: &str, index: &LineIndex, out: &mut Vec<Entry>) {
    let join = |p: &str, k: &str| {
        if p.is_empty() {
            k.to_string()
        } else {
            format!("{p}:{k}")
        }
    };
    match node {
        Node::Object { members, span } => {
            if members.is_empty() {
                out.push(Entry {
                    path,
                    value: "{}".into(),
                    line: index.line(span.start),
                    raw: src[span.clone()].to_string(),
                    span: span.clone(),
                });
                return;
            }
            for m in members {
                walk(&m.value, join(&path, &m.key), src, index, out);
            }
        }
        Node::Array { items, span } => {
            if items.is_empty() {
                out.push(Entry {
                    path,
                    value: "[]".into(),
                    line: index.line(span.start),
                    raw: src[span.clone()].to_string(),
                    span: span.clone(),
                });
                return;
            }
            for (i, item) in items.iter().enumerate() {
                walk(item, join(&path, &i.to_string()), src, index, out);
            }
        }
        Node::Scalar { raw, span } => {
            let value = if raw.starts_with('"') {
                unquote(raw)
            } else {
                raw.clone()
            };
            out.push(Entry {
                path,
                value,
                line: index.line(span.start),
                raw: raw.clone(),
                span: span.clone(),
            });
        }
    }
}

/// Line ranges of objects and arrays that span several lines, for folding.
pub fn fold_ranges(src: &str) -> Vec<(usize, usize)> {
    let Ok((root, _)) = parse(src) else {
        return Vec::new();
    };
    let index = LineIndex::new(src);
    let mut out = Vec::new();
    fn visit(n: &Node, index: &LineIndex, out: &mut Vec<(usize, usize)>) {
        let (children, span): (Vec<&Node>, _) = match n {
            Node::Object { members, span } => (members.iter().map(|m| &m.value).collect(), span),
            Node::Array { items, span } => (items.iter().collect(), span),
            Node::Scalar { .. } => return,
        };
        let (a, b) = (
            index.line(span.start),
            index.line(span.end.saturating_sub(1)),
        );
        if b > a {
            out.push((a, b));
        }
        for c in children {
            visit(c, index, out);
        }
    }
    visit(&root, &index, &mut out);
    out
}

/// The innermost object or array containing byte `offset`.
pub fn container_at(src: &str, offset: usize) -> Option<Range<usize>> {
    let (root, _) = parse(src).ok()?;
    let mut best: Option<Range<usize>> = None;
    fn visit(n: &Node, offset: usize, best: &mut Option<Range<usize>>) {
        let (children, span): (Vec<&Node>, Range<usize>) = match n {
            Node::Object { members, span } => {
                (members.iter().map(|m| &m.value).collect(), span.clone())
            }
            Node::Array { items, span } => (items.iter().collect(), span.clone()),
            Node::Scalar { .. } => return,
        };
        if span.start <= offset && offset < span.end {
            *best = Some(span);
            for c in children {
                visit(c, offset, best);
            }
        }
    }
    visit(&root, offset, &mut best);
    best
}

/// Spread the object/array at `offset` over several lines, indented to fit
/// where it sits. Returns the new full text.
pub fn expand_at(src: &str, offset: usize, indent: &str) -> Result<String, String> {
    let span = container_at(src, offset).ok_or("Put the cursor inside an object or array")?;
    let slice = &src[span.clone()];
    let pretty = format(slice, indent).map_err(|i| i.message)?;
    let line_start = src[..span.start].rfind('\n').map_or(0, |i| i + 1);
    let base: String = src[line_start..span.start]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let body = pretty
        .trim_end()
        .split('\n')
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                l.to_string()
            } else {
                format!("{base}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!(
        "{}{}{}",
        &src[..span.start],
        body,
        &src[span.end..]
    ))
}

/// Put the object/array at `offset` on one line: `{ "a": 1, "b": [1, 2] }`.
/// Refuses when it contains comments (they would be lost).
pub fn collapse_at(src: &str, offset: usize) -> Result<String, String> {
    let span = container_at(src, offset).ok_or("Put the cursor inside an object or array")?;
    let slice = &src[span.clone()];
    let toks = lex(slice).map_err(|e| e.message)?;
    if toks.iter().any(Token::is_comment) {
        return Err("This block contains comments, which can't be kept on one line".into());
    }
    let mut out = String::with_capacity(slice.len());
    for (i, t) in toks.iter().enumerate() {
        let raw = &slice[t.span.clone()];
        let next = toks.get(i + 1).map(|n| n.kind);
        match t.kind {
            Tok::LBrace if next == Some(Tok::RBrace) => out.push('{'),
            Tok::LBrace => out.push_str("{ "),
            Tok::RBrace if out.ends_with('{') => out.push('}'),
            Tok::RBrace => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
                out.push('}');
            }
            Tok::Comma if matches!(next, Some(Tok::RBrace | Tok::RBracket)) => {}
            Tok::Comma => out.push_str(", "),
            Tok::Colon => out.push_str(": "),
            _ => out.push_str(raw),
        }
    }
    Ok(format!("{}{}{}", &src[..span.start], out, &src[span.end..]))
}

/// Find the node at a `:`-separated key path (keys compare
/// case-insensitively, like .NET configuration).
fn find<'n>(node: &'n Node, path: &str) -> Option<&'n Node> {
    let mut cur = node;
    for seg in path.split(':').filter(|s| !s.is_empty()) {
        cur = match cur {
            Node::Object { members, .. } => {
                &members
                    .iter()
                    .rev()
                    .find(|m| m.key.eq_ignore_ascii_case(seg))?
                    .value
            }
            Node::Array { items, .. } => items.get(seg.parse::<usize>().ok()?)?,
            Node::Scalar { .. } => return None,
        };
    }
    Some(cur)
}

/// Byte range of the value at `path` (a whole section such as
/// `ConnectionStrings`, or a leaf).
pub fn section_span(src: &str, path: &str) -> Option<Range<usize>> {
    let (node, _) = parse(src).ok()?;
    find(&node, path).map(Node::span)
}

/// Byte range of the block at `path`: from its key (`"Logging": {…}`) to the
/// end of its value. The root (`""`) is the whole value.
pub fn block_span(src: &str, path: &str) -> Option<Range<usize>> {
    let (root, _) = parse(src).ok()?;
    let segs: Vec<&str> = path.split(':').filter(|s| !s.is_empty()).collect();
    let mut cur = &root;
    let mut start = root.span().start;
    for seg in segs {
        cur = match cur {
            Node::Object { members, .. } => {
                let m = members.iter().rev().find(|m| m.key.eq_ignore_ascii_case(seg))?;
                start = m.key_span.start;
                &m.value
            }
            Node::Array { items, .. } => {
                let item = items.get(seg.parse::<usize>().ok()?)?;
                start = item.span().start;
                item
            }
            Node::Scalar { .. } => return None,
        };
    }
    Some(start..cur.span().end)
}

/// The innermost object or array holding all of `range` (a selection, or a
/// caret when empty), as a section path (`Logging:LogLevel`, `""` for the
/// root) and its block range as in [`block_span`].
pub fn block_at(src: &str, range: Range<usize>) -> Option<(String, Range<usize>)> {
    let (root, _) = parse(src).ok()?;
    fn visit(n: &Node, path: String, block: Range<usize>, range: &Range<usize>, best: &mut Option<(String, Range<usize>)>) {
        if !matches!(n, Node::Object { .. } | Node::Array { .. }) {
            return;
        }
        if !(block.start <= range.start && range.end <= block.end && range.start < block.end) {
            return;
        }
        let join = |seg: &str| if path.is_empty() { seg.to_string() } else { format!("{path}:{seg}") };
        let children: Vec<(String, Range<usize>, &Node)> = match n {
            Node::Object { members, .. } => members
                .iter()
                .map(|m| (join(&m.key), m.key_span.start..m.value.span().end, &m.value))
                .collect(),
            Node::Array { items, .. } => items
                .iter()
                .enumerate()
                .map(|(i, v)| (join(&i.to_string()), v.span(), v))
                .collect(),
            Node::Scalar { .. } => Vec::new(),
        };
        *best = Some((path.clone(), block));
        for (p, b, c) in children {
            visit(c, p, b, range, best);
        }
    }
    let mut best = None;
    visit(&root, String::new(), root.span(), &range, &mut best);
    best
}

/// Top-level keys, in file order.
pub fn sections(src: &str) -> Vec<String> {
    match parse(src) {
        Ok((Node::Object { members, .. }, _)) => members.into_iter().map(|m| m.key).collect(),
        _ => Vec::new(),
    }
}

/// Set the value at `path` to `raw` (a JSON value as text, e.g. `"x"`, `42`,
/// `{ "a": 1 }`). Replaces it in place when present; otherwise inserts the
/// missing keys into the deepest existing object. Everything else in the file
/// (comments, order, formatting) is untouched.
pub fn set_value(src: &str, path: &str, raw: &str) -> Result<String, String> {
    let (root, _) = parse(src).map_err(|i| format!("line {}: {}", i.line + 1, i.message))?;
    if let Some(node) = find(&root, path) {
        let span = node.span();
        return Ok(format!("{}{}{}", &src[..span.start], raw, &src[span.end..]));
    }
    // Walk down as far as the path exists.
    let segs: Vec<&str> = path.split(':').filter(|s| !s.is_empty()).collect();
    let mut cur = &root;
    let mut depth = 0;
    while depth < segs.len() {
        let next = match cur {
            Node::Object { members, .. } => members
                .iter()
                .rev()
                .find(|m| m.key.eq_ignore_ascii_case(segs[depth]))
                .map(|m| &m.value),
            Node::Array { items, .. } => {
                segs[depth].parse::<usize>().ok().and_then(|i| items.get(i))
            }
            Node::Scalar { .. } => None,
        };
        match next {
            Some(n) => {
                cur = n;
                depth += 1;
            }
            None => break,
        }
    }
    // Array items cannot be created from a key path (`WriteTo:0:Name` would
    // become an object with a "0" key); copy the whole parent instead.
    if let Some(seg) = segs[depth..]
        .iter()
        .find(|s| s.chars().all(|c| c.is_ascii_digit()))
    {
        return Err(format!(
            "`{path}` is inside an array item ({seg}) that does not exist here; copy the whole `{}` section instead",
            segs[..depth.max(1)].join(":")
        ));
    }
    let Node::Object { members, span } = cur else {
        return Err(format!(
            "`{}` is not an object, so `{}` cannot be added to it",
            segs[..depth].join(":"),
            segs[depth]
        ));
    };
    // Nested value for the missing tail: "A": { "B": raw }
    let mut value = raw.to_string();
    for seg in segs[depth + 1..].iter().rev() {
        value = format!("{{ {}: {value} }}", quote(seg));
    }
    let member = format!("{}: {value}", quote(segs[depth]));
    match members.last() {
        Some(last) => {
            let line_start = src[..last.key_span.start].rfind('\n').map_or(0, |i| i + 1);
            let indent: String = src[line_start..last.key_span.start]
                .chars()
                .take_while(|c| c.is_whitespace())
                .collect();
            let at = last.value.span().end;
            let sep = if src[line_start..last.key_span.start].trim().is_empty() {
                format!(",\n{indent}")
            } else {
                ", ".to_string()
            };
            Ok(format!("{}{sep}{member}{}", &src[..at], &src[at..]))
        }
        None => Ok(format!(
            "{}{{ {member} }}{}",
            &src[..span.start],
            &src[span.end..]
        )),
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_bad_tokens_are_not_repeated() {
        let key = "A093D3D0ACC7180EA64534E36B61DFC7119C525F";
        let e = super::check(&format!("{{\"k\": {key}}}"));
        let msg = format!("{:?}", e);
        assert!(!msg.contains(key), "{msg}");
        assert_eq!(super::token_shown("maybe"), "maybe");
    }


    #[test]
    fn block_at_finds_the_section_around_a_selection() {
        let src = "{\n  \"Logging\": {\n    \"LogLevel\": { \"Default\": \"Info\" }\n  },\n  \"Hosts\": [ { \"a\": 1 } ]\n}";
        let at = |needle: &str| src.find(needle).unwrap();
        // A caret inside LogLevel's object.
        let (path, r) = super::block_at(src, at("Default")..at("Default")).unwrap();
        assert_eq!(path, "Logging:LogLevel");
        assert_eq!(&src[r], "\"LogLevel\": { \"Default\": \"Info\" }");
        // A selection that spans LogLevel and the closing brace: Logging.
        let (path, r) = super::block_at(src, at("\"LogLevel")..at("},") + 1).unwrap();
        assert_eq!(path, "Logging");
        assert!(src[r].starts_with("\"Logging\": {"));
        // Array items are numbered.
        assert_eq!(super::block_at(src, at("\"a\"")..at("\"a\"")).unwrap().0, "Hosts:0");
        // Outside every section: the root.
        assert_eq!(super::block_at(src, 0..0).unwrap().0, "");
        // block_span finds the same block by path, ignoring case.
        assert_eq!(super::block_span(src, "logging:loglevel"), Some(super::block_at(src, at("Default")..at("Default")).unwrap().1));
        assert_eq!(super::block_span(src, "Nope"), None);
    }
    use super::*;

    const APPSETTINGS: &str = r#"{
  // Logging
  "Logging": { "LogLevel": { "Default": "Information", "Microsoft.AspNetCore": "Warning" } },
  "AllowedHosts": "*",
  "ConnectionStrings": {
    "Default": "Server=.;Database=App;Trusted_Connection=True;", /* prod */
  },
  "Ports": [80, 443],
  "Empty": {}
}
"#;

    #[test]
    fn lenient_json_is_healthy() {
        let r = check(APPSETTINGS);
        assert!(r.is_healthy(), "{:?}", r.issues);
        assert_eq!(r.issues.len(), 1); // the trailing comma, as info
        assert_eq!(r.issues[0].severity, Severity::Info);
    }

    #[test]
    fn duplicate_keys_case_insensitive() {
        let r = check("{\n  \"Logging\": 1,\n  \"logging\": 2\n}");
        assert_eq!(r.warnings(), 1);
        assert!(r.issues[0].message.contains("case-insensitive"));
        assert_eq!(r.issues[0].line, 2);
    }

    #[test]
    fn syntax_errors_have_positions() {
        let r = check("{\n  \"a\": 1\n  \"b\": 2\n}");
        assert_eq!(r.errors(), 1);
        assert_eq!((r.issues[0].line, r.issues[0].column), (2, 2));
        assert!(r.issues[0].message.contains("Missing `,`"));

        let r = check("{ 'a': 1 }");
        assert!(r.issues[0].message.contains("double quotes"));
        let r = check("{ \"a\": 1 ");
        assert_eq!(r.errors(), 1);
    }

    #[test]
    fn format_keeps_comments_and_order() {
        let out = format(APPSETTINGS, "  ").unwrap();
        assert!(out.contains("// Logging"));
        assert!(out.contains("/* prod */"));
        assert!(out.contains("\"Microsoft.AspNetCore\": \"Warning\""));
        assert!(out.contains("\"Empty\": {}"));
        // Idempotent.
        assert_eq!(format(&out, "  ").unwrap(), out);
        // Same data.
        assert_eq!(
            flatten(&out).unwrap().len(),
            flatten(APPSETTINGS).unwrap().len()
        );
        let logging = out.find("\"Logging\"").unwrap();
        let hosts = out.find("\"AllowedHosts\"").unwrap();
        assert!(logging < hosts);
    }

    #[test]
    fn format_minified() {
        let out = format(r#"{"a":{"b":[1,2,{"c":null}]},"d":true}"#, "  ").unwrap();
        assert_eq!(
            out,
            "{\n  \"a\": {\n    \"b\": [\n      1,\n      2,\n      {\n        \"c\": null\n      }\n    ]\n  },\n  \"d\": true\n}"
        );
        assert_eq!(
            minify(&out).unwrap(),
            r#"{"a":{"b":[1,2,{"c":null}]},"d":true}"#
        );
    }

    #[test]
    fn flatten_uses_dotnet_paths() {
        let e = flatten(APPSETTINGS).unwrap();
        let get = |p: &str| e.iter().find(|x| x.path == p).map(|x| x.value.clone());
        assert_eq!(
            get("Logging:LogLevel:Default").as_deref(),
            Some("Information")
        );
        assert_eq!(get("Ports:1").as_deref(), Some("443"));
        assert_eq!(get("Empty").as_deref(), Some("{}"));
        assert_eq!(e.iter().find(|x| x.path == "AllowedHosts").unwrap().line, 3);
    }

    #[test]
    fn set_value_replaces_in_place() {
        let src = "{\n  // keep me\n  \"Logging\": { \"LogLevel\": { \"Default\": \"Warning\" } },\n  \"A\": 1\n}\n";
        let out = set_value(src, "logging:loglevel:default", "\"Debug\"").unwrap();
        assert!(out.contains("\"Default\": \"Debug\""));
        assert!(out.contains("// keep me"));
        assert_eq!(out.len(), src.len() + "Debug".len() - "Warning".len());
    }

    #[test]
    fn set_value_inserts_missing_keys() {
        let src = "{\n  \"Logging\": {\n    \"LogLevel\": {\n      \"Default\": \"Warning\"\n    }\n  },\n  \"A\": 1\n}";
        let out = set_value(src, "Logging:LogLevel:Microsoft", "\"Error\"").unwrap();
        assert!(
            out.contains("\"Default\": \"Warning\",\n      \"Microsoft\": \"Error\""),
            "{out}"
        );
        let out = set_value(src, "Features:Beta", "true").unwrap();
        assert!(
            out.contains("\"A\": 1,\n  \"Features\": { \"Beta\": true }"),
            "{out}"
        );
        check(&out)
            .issues
            .iter()
            .for_each(|i| assert_ne!(i.severity, Severity::Error));
        let out = set_value("{}", "X", "1").unwrap();
        assert_eq!(out, "{ \"X\": 1 }");
        assert!(check(&out).is_healthy());
        assert!(set_value(src, "A:B", "1").is_err());
        // Missing array items are refused rather than turned into objects.
        let err = set_value(src, "Serilog:WriteTo:0:Name", "\"File\"").unwrap_err();
        assert!(err.contains("array item"), "{err}");
    }

    #[test]
    fn sections_and_spans() {
        assert_eq!(
            sections(APPSETTINGS),
            [
                "Logging",
                "AllowedHosts",
                "ConnectionStrings",
                "Ports",
                "Empty"
            ]
        );
        let span = section_span(APPSETTINGS, "connectionstrings").unwrap();
        assert!(APPSETTINGS[span].starts_with('{'));
    }

    #[test]
    fn expand_and_collapse_inline_objects() {
        let src = "{\n  \"Serilog\": {\n    \"WriteTo\": [ { \"Name\": \"File\", \"Args\": { \"path\": \"x\" } } ]\n  }\n}\n";
        let at = src.find("\"Name\"").unwrap();
        let out = expand_at(src, at, "  ").unwrap();
        assert!(out.contains("    \"WriteTo\": [ {\n      \"Name\": \"File\",\n      \"Args\": {\n        \"path\": \"x\"\n      }\n    } ]"), "{out}");
        assert!(check(&out).is_healthy());
        // And back.
        let at = out.find("\"Name\"").unwrap();
        let back = collapse_at(&out, at).unwrap();
        assert!(
            back.contains("[ { \"Name\": \"File\", \"Args\": { \"path\": \"x\" } } ]"),
            "{back}"
        );
        assert!(
            collapse_at("{\n  // c\n  \"a\": 1\n}", 3)
                .unwrap_err()
                .contains("comments")
        );
        assert_eq!(collapse_at("{ }", 1).unwrap(), "{}");
        let folds = fold_ranges(&out);
        assert!(folds.contains(&(0, 9)), "{folds:?}");
    }

    #[test]
    fn numbers() {
        assert!(is_json_number("-0.5e+10"));
        assert!(!is_json_number("01"));
        assert!(!is_json_number("1."));
        assert!(check("{\"a\": Infinity}").errors() == 1);
    }
}
