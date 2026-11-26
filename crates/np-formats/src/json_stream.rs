//! JSON health check and fold ranges in one streaming pass.
//!
//! [`crate::json::check`] and [`crate::json::fold_ranges`] each lex the whole
//! file into a token list and build a full syntax tree with a copied string
//! per key and value, then throw both away; for a 26 MB file that is several
//! hundred MB at the peak, twice. This reads the text once, chunk by chunk
//! (straight from the editor's rope, no copy), and keeps only what the result
//! needs: the open containers (for folds and nesting) and the keys of the
//! objects currently open (for duplicate detection).
//!
//! It reports exactly what `check` reports: the same messages, ranges, lines
//! and columns, in the same order (see the equivalence tests).

use std::collections::HashMap;
use std::collections::VecDeque;

use crate::json::{is_json_number, unquote};
use crate::{Issue, Report, Severity};

/// What one pass finds.
#[derive(Debug, Default)]
pub struct Streamed {
    pub report: Report,
    /// Line ranges of multi-line objects and arrays, outer before inner.
    pub folds: Vec<(usize, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tok {
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Colon,
    Comma,
    Str,
    Scalar,
}

/// Where a byte sits: offset, line, column (in characters, like
/// `LineIndex::position`).
#[derive(Clone, Copy, Debug, Default)]
struct Pos {
    offset: usize,
    line: usize,
    col: usize,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Tok,
    start: Pos,
    end: usize,
    /// Text of strings and scalars (needed for keys and messages).
    text: String,
}

struct SyntaxError {
    at: Pos,
    message: String,
    /// Found by the lexer (wins over parse errors, see `check_chunks`).
    lexical: bool,
}

/// Byte reader over text chunks with a little lookahead.
struct Reader<'a, I: Iterator<Item = &'a str>> {
    chunks: I,
    ahead: VecDeque<&'a [u8]>,
    cur: &'a [u8],
    i: usize,
    pos: Pos,
}

impl<'a, I: Iterator<Item = &'a str>> Reader<'a, I> {
    fn new(chunks: I) -> Self {
        Self {
            chunks,
            ahead: VecDeque::new(),
            cur: &[],
            i: 0,
            pos: Pos::default(),
        }
    }

    /// Byte `k` positions ahead (0 = next).
    fn peek_at(&mut self, k: usize) -> Option<u8> {
        let mut k = k;
        if self.i + k < self.cur.len() {
            return Some(self.cur[self.i + k]);
        }
        k -= self.cur.len() - self.i;
        let mut n = 0;
        loop {
            if n == self.ahead.len() {
                let next = self.chunks.next()?.as_bytes();
                self.ahead.push_back(next);
            }
            let c = self.ahead[n];
            if k < c.len() {
                return Some(c[k]);
            }
            k -= c.len();
            n += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        if self.i < self.cur.len() {
            Some(self.cur[self.i])
        } else {
            self.peek_at(0)
        }
    }

    fn bump(&mut self) -> Option<u8> {
        while self.i >= self.cur.len() {
            self.cur = match self.ahead.pop_front() {
                Some(c) => c,
                None => self.chunks.next()?.as_bytes(),
            };
            self.i = 0;
        }
        let b = self.cur[self.i];
        self.i += 1;
        self.pos.offset += 1;
        if b == b'\n' {
            self.pos.line += 1;
            self.pos.col = 0;
        } else if b & 0xC0 != 0x80 {
            self.pos.col += 1;
        }
        Some(b)
    }
}

/// Pull lexer with the same rules and messages as `json::lex`.
struct Lexer<'a, I: Iterator<Item = &'a str>> {
    r: Reader<'a, I>,
    /// End of the last non-whitespace byte (`src.trim_end().len()`), with
    /// its position: where end-of-file errors point.
    last_end: Pos,
    total: usize,
    at_end: bool,
}

impl<'a, I: Iterator<Item = &'a str>> Lexer<'a, I> {
    fn next(&mut self) -> Result<Option<Token>, SyntaxError> {
        loop {
            let Some(c) = self.r.peek() else {
                self.total = self.r.pos.offset;
                self.at_end = true;
                return Ok(None);
            };
            let start = self.r.pos;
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
                self.r.bump();
                self.last_end = self.r.pos;
                return Ok(Some(Token {
                    kind,
                    start,
                    end: start.offset + 1,
                    text: String::new(),
                }));
            }
            match c {
                b' ' | b'\t' | b'\r' | b'\n' => {
                    self.r.bump();
                }
                0xEF if self.r.peek_at(1) == Some(0xBB) && self.r.peek_at(2) == Some(0xBF) => {
                    for _ in 0..3 {
                        self.r.bump();
                    }
                    // A BOM is not whitespace for `trim_end`.
                    self.last_end = self.r.pos;
                }
                b'"' => {
                    let mut text = Vec::new();
                    text.push(self.r.bump().unwrap());
                    loop {
                        match self.r.peek() {
                            None | Some(b'\n') => {
                                return Err(SyntaxError {
                                    at: start,
                                    message: "Unterminated string".into(),
                                    lexical: true,
                                });
                            }
                            Some(b'\\') => {
                                let at = self.r.pos;
                                text.push(self.r.bump().unwrap());
                                match self.r.bump() {
                                    Some(b) if !crate::json::valid_escape(b) => {
                                        return Err(SyntaxError {
                                            at,
                                            message: crate::json::bad_escape_message(b),
                                            lexical: true,
                                        });
                                    }
                                    Some(b) => text.push(b),
                                    None => {
                                        return Err(SyntaxError {
                                            at: start,
                                            message: "Unterminated string".into(),
                                            lexical: true,
                                        });
                                    }
                                }
                            }
                            Some(b'"') => {
                                text.push(self.r.bump().unwrap());
                                break;
                            }
                            Some(_) => text.push(self.r.bump().unwrap()),
                        }
                    }
                    self.last_end = self.r.pos;
                    return Ok(Some(Token {
                        kind: Tok::Str,
                        start,
                        end: self.r.pos.offset,
                        text: String::from_utf8_lossy(&text).into_owned(),
                    }));
                }
                b'/' if self.r.peek_at(1) == Some(b'/') => {
                    let mut last_non_cr = self.r.pos;
                    while let Some(b) = self.r.peek() {
                        if b == b'\n' {
                            break;
                        }
                        self.r.bump();
                        if b != b'\r' {
                            last_non_cr = self.r.pos;
                        }
                    }
                    self.last_end = last_non_cr;
                }
                b'/' if self.r.peek_at(1) == Some(b'*') => {
                    self.r.bump();
                    self.r.bump();
                    loop {
                        match self.r.bump() {
                            None => {
                                return Err(SyntaxError {
                                    at: start,
                                    message: "Unterminated /* comment".into(),
                                    lexical: true,
                                });
                            }
                            Some(b'*') if self.r.peek() == Some(b'/') => {
                                self.r.bump();
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                    self.last_end = self.r.pos;
                }
                c if c == b'-' || c == b'+' || c == b'.' || c.is_ascii_alphanumeric() => {
                    let mut text = String::new();
                    while let Some(b) = self.r.peek() {
                        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.') {
                            text.push(b as char);
                            self.r.bump();
                        } else {
                            break;
                        }
                    }
                    let valid =
                        matches!(text.as_str(), "true" | "false" | "null") || is_json_number(&text);
                    if !valid {
                        return Err(SyntaxError {
                            at: start,
                            message: format!("Unexpected `{}` (strings need double quotes)", crate::json::token_shown(&text)),
                            lexical: true,
                        });
                    }
                    self.last_end = self.r.pos;
                    return Ok(Some(Token {
                        kind: Tok::Scalar,
                        start,
                        end: self.r.pos.offset,
                        text,
                    }));
                }
                b'\'' => {
                    return Err(SyntaxError {
                        at: start,
                        message: "Strings must use double quotes, not single quotes".into(),
                        lexical: true,
                    });
                }
                _ => {
                    // Decode one character for the message.
                    let width = match c {
                        0x00..=0x7F => 1,
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        _ => 4,
                    };
                    let bytes: Vec<u8> = (0..width).filter_map(|k| self.r.peek_at(k)).collect();
                    let ch = std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|s| s.chars().next())
                        .unwrap_or('?');
                    return Err(SyntaxError {
                        at: start,
                        message: format!("Unexpected character `{ch}`"),
                        lexical: true,
                    });
                }
            }
        }
    }

    /// Lex to the end, for the first lexical error (the token-list parser
    /// reports lexical errors before any parse error).
    fn first_lex_error(&mut self) -> Option<SyntaxError> {
        loop {
            match self.next() {
                Ok(Some(_)) => {}
                Ok(None) => return None,
                Err(e) => return Some(e),
            }
        }
    }
}

struct Parser<'a, I: Iterator<Item = &'a str>> {
    lx: Lexer<'a, I>,
    peeked: Option<Option<Token>>,
    issues: Vec<Issue>,
    /// (start line, end line) in opening order; `usize::MAX` until closed.
    folds: Vec<(usize, usize)>,
}

impl<'a, I: Iterator<Item = &'a str>> Parser<'a, I> {
    fn peek(&mut self) -> Result<Option<&Token>, SyntaxError> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lx.next()?);
        }
        Ok(self.peeked.as_ref().unwrap().as_ref())
    }

    fn take(&mut self) -> Result<Option<Token>, SyntaxError> {
        self.peek()?;
        Ok(self.peeked.take().unwrap())
    }

    fn err_here(&mut self, message: impl Into<String>) -> SyntaxError {
        let at = match self.peek() {
            Ok(Some(t)) => t.start,
            Ok(None) => self.lx.last_end,
            Err(e) => return e,
        };
        SyntaxError {
            at,
            message: message.into(),
            lexical: false,
        }
    }

    fn found(t: &Token) -> String {
        match t.kind {
            Tok::LBrace => "{".into(),
            Tok::RBrace => "}".into(),
            Tok::LBracket => "[".into(),
            Tok::RBracket => "]".into(),
            Tok::Colon => ":".into(),
            Tok::Comma => ",".into(),
            Tok::Str | Tok::Scalar => t.text.clone(),
        }
    }

    fn expect(&mut self, kind: Tok, what: &str) -> Result<Token, SyntaxError> {
        match self.peek()? {
            Some(t) if t.kind == kind => Ok(self.take()?.unwrap()),
            Some(t) => {
                let found = Self::found(t);
                Err(self.err_here(format!("Expected {what}, found `{found}`")))
            }
            None => Err(self.err_here(format!("Expected {what}, reached end of file"))),
        }
    }

    fn value(&mut self) -> Result<(), SyntaxError> {
        let Some(t) = self.peek()? else {
            return Err(self.err_here("Expected a value, reached end of file"));
        };
        match t.kind {
            Tok::LBrace => self.object(),
            Tok::LBracket => self.array(),
            Tok::Str | Tok::Scalar => {
                self.take()?;
                Ok(())
            }
            _ => {
                let found = Self::found(t);
                Err(self.err_here(format!("Expected a value, found `{found}`")))
            }
        }
    }

    fn open(&mut self, line: usize) -> usize {
        self.folds.push((line, usize::MAX));
        self.folds.len() - 1
    }

    fn close(&mut self, ix: usize, line: usize) {
        self.folds[ix].1 = line;
    }

    fn trailing_comma(&mut self, comma: &Token) {
        self.issues.push(Issue {
            severity: Severity::Info,
            line: comma.start.line,
            column: comma.start.col,
            range: comma.start.offset..comma.end,
            message: "Trailing comma (accepted by .NET, rejected by strict JSON)".into(),
            ..Default::default()
        });
    }

    fn object(&mut self) -> Result<(), SyntaxError> {
        let open = self.expect(Tok::LBrace, "`{`")?;
        let fold = self.open(open.start.line);
        // Lowercased key → (key as written, line), for duplicates.
        let mut seen: HashMap<String, (String, usize)> = HashMap::new();
        loop {
            if let Some(t) = self.peek()?
                && t.kind == Tok::RBrace
            {
                let close = self.take()?.unwrap();
                self.close(fold, close.start.line);
                return Ok(());
            }
            let key_tok = self.expect(Tok::Str, "a property name in double quotes or `}`")?;
            let key = unquote(&key_tok.text);
            let lower = key.to_lowercase();
            if let Some((prev, line)) = seen.get(&lower) {
                let message = if *prev == key {
                    format!(
                        "Duplicate key \"{key}\" (first on line {}): the last value wins",
                        line + 1
                    )
                } else {
                    format!(
                        "Key \"{key}\" clashes with \"{prev}\" on line {}: .NET configuration keys are case-insensitive, so the last value wins",
                        line + 1
                    )
                };
                self.issues.push(Issue {
                    severity: Severity::Warning,
                    line: key_tok.start.line,
                    column: key_tok.start.col,
                    range: key_tok.start.offset..key_tok.end,
                    message,
                    ..Default::default()
                });
            }
            self.expect(Tok::Colon, "`:` after the property name")?;
            self.value()?;
            seen.entry(lower).or_insert((key, key_tok.start.line));
            match self.peek()?.map(|t| t.kind) {
                Some(Tok::Comma) => {
                    let comma = self.take()?.unwrap();
                    if self.peek()?.map(|t| t.kind) == Some(Tok::RBrace) {
                        self.trailing_comma(&comma);
                    }
                }
                Some(Tok::RBrace) => {}
                Some(Tok::Str) => return Err(self.err_here("Missing `,` between properties")),
                _ => return Err(self.err_here("Expected `,` or `}`")),
            }
        }
    }

    fn array(&mut self) -> Result<(), SyntaxError> {
        let open = self.expect(Tok::LBracket, "`[`")?;
        let fold = self.open(open.start.line);
        loop {
            if let Some(t) = self.peek()?
                && t.kind == Tok::RBracket
            {
                let close = self.take()?.unwrap();
                self.close(fold, close.start.line);
                return Ok(());
            }
            self.value()?;
            match self.peek()?.map(|t| t.kind) {
                Some(Tok::Comma) => {
                    let comma = self.take()?.unwrap();
                    if self.peek()?.map(|t| t.kind) == Some(Tok::RBracket) {
                        self.trailing_comma(&comma);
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

    fn document(&mut self) -> Result<(), SyntaxError> {
        if self.peek()?.is_none() {
            return Err(SyntaxError {
                at: Pos::default(),
                message: "The file is empty: expected `{` or `[`".into(),
                lexical: false,
            });
        }
        self.value()?;
        if let Some(t) = self.peek()? {
            let at = t.start;
            return Err(SyntaxError {
                at,
                message: "Unexpected content after the end of the document".into(),
                lexical: false,
            });
        }
        Ok(())
    }
}

/// Health check and fold ranges of the JSON text given as consecutive
/// chunks (for example a rope's chunks), in one pass.
pub fn check_chunks<'a>(chunks: impl IntoIterator<Item = &'a str>) -> Streamed {
    let mut p = Parser {
        lx: Lexer {
            r: Reader::new(chunks.into_iter()),
            last_end: Pos::default(),
            total: 0,
            at_end: false,
        },
        peeked: None,
        issues: Vec::new(),
        folds: Vec::new(),
    };
    match p.document() {
        Ok(()) => {
            let folds = p
                .folds
                .into_iter()
                .filter(|&(a, b)| b != usize::MAX && b > a)
                .collect();
            Streamed {
                report: Report { issues: p.issues },
                folds,
            }
        }
        Err(parse_err) => {
            // A lexical error anywhere wins, as with the token-list parser.
            let err = if parse_err.lexical {
                parse_err
            } else {
                p.peeked = None;
                p.lx.first_lex_error().unwrap_or(parse_err)
            };
            // The length is known when lexing reached the end, which is the
            // only case where an error can point at it.
            let total = if p.lx.at_end { p.lx.total } else { usize::MAX };
            Streamed {
                report: Report {
                    issues: vec![Issue {
                        severity: Severity::Error,
                        line: err.at.line,
                        column: err.at.col,
                        range: err.at.offset..(err.at.offset + 1).min(total),
                        message: err.message,
                        ..Default::default()
                    }],
                },
                folds: Vec::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    /// Same issues and folds as the tree-based functions, also when the text
    /// arrives split into awkward chunks.
    fn same(src: &str) {
        let want = json::check(src);
        let want_folds = json::fold_ranges(src);
        for size in [1usize, 2, 3, 7, 64, usize::MAX] {
            let chunks: Vec<&str> = if size == usize::MAX {
                vec![src]
            } else {
                let mut v = Vec::new();
                let mut i = 0;
                while i < src.len() {
                    let mut j = (i + size).min(src.len());
                    while !src.is_char_boundary(j) {
                        j += 1;
                    }
                    v.push(&src[i..j]);
                    i = j;
                }
                v
            };
            let got = check_chunks(chunks);
            assert_eq!(
                format!("{:?}", got.report.issues),
                format!("{:?}", want.issues),
                "issues differ (chunk {size}) for {src:?}"
            );
            assert_eq!(
                got.folds, want_folds,
                "folds differ (chunk {size}) for {src:?}"
            );
        }
    }

    #[test]
    fn matches_tree_parser_on_valid_files() {
        same("{\n  // c\n  \"a\": 1,\n  \"b\": [1, 2,\n 3],\n  \"c\": { \"d\": true }\n}\n");
        same("\u{feff}{\"a\": {\n\"b\": null\n}}");
        same("[\n {\n \"x\": \"é ü\"\n },\n {}\n]");
        same("{ \"A\": 1, \"a\": 2, \"A\": 3 }");
        same("{\n\"a\": [1,],\n\"b\": {\"c\": 1,},\n}");
        same("{ /* multi\nline */ \"k\": \"v\\\"q\" }");
    }

    #[test]
    fn matches_tree_parser_on_errors() {
        for src in [
            "",
            "   \n ",
            "{",
            "{\n  \"a\": 1\n",
            "{ \"a\" 1 }",
            "{ \"a\": 1 \"b\": 2 }",
            "[1 2]",
            "{ 'a': 1 }",
            "{ \"a\": tru }",
            "{ \"a\": \"x }",
            "{ \"a\": 1 } x",
            "{ a: 1 }",
            "{ \"a\": 1, }  /* open",
            "{ \"é\": §1 }",
            "{ \"a\": [1, } ] }",
            "{ \"a\": 1 }\n\n",
            "{ \"a\": { \"b\": 1 } ]",
            "{\"a\": 1,\n \"b\" : }\n // trailing \n",
        ] {
            same(src);
        }
    }

    #[test]
    fn big_generated_file_matches() {
        let mut s = String::from("{\n  \"Items\": [\n");
        for i in 0..2000 {
            s.push_str(&format!(
                "    {{ \"Id\": {i}, \"Name\": \"item-{i}\", \"Tags\": [\"a\", \"b\"],\n      \"S\": {{ \"T\": {}, \"t\": 1 }} }}{}\n",
                i * 3,
                if i < 1999 { "," } else { "" }
            ));
        }
        s.push_str("  ]\n}\n");
        same(&s);
    }
}
