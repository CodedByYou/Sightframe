//! Lazy JSON colouring: tokenizes only the lines the editor is drawing.
//!
//! The library's default highlighter (syntect) keeps a style run for every
//! token of the whole file (~32 bytes each: 128 MB for a 26 MB file) and
//! re-parses the whole file on every edit. JSON tokens never span lines
//! (except `/* */` comments, which .NET allows), so each visible line can be
//! lexed from its start on demand: nothing is stored per token, an edit costs
//! nothing, and memory does not grow with the file.
//!
//! Fold ranges come from the analysis (see `Document::folds`), shared here so
//! the editor's re-reads after an edit see the same ranges.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope, RopeExt as _,
};
use gpui_kit::*;

/// Fold ranges computed by the analysis, read by the highlighter.
pub type SharedFolds = Rc<RefCell<Vec<FoldRange>>>;

/// How far back to look for an unclosed `/*` before the first visible line.
const COMMENT_LOOKBACK: usize = 64 * 1024;

pub fn factory(folds: SharedFolds) -> InputHighlighterFactory {
    Rc::new(move |language: &str| {
        language.eq_ignore_ascii_case("json").then(|| {
            Box::new(JsonHighlighter {
                text: Rope::new(),
                folds: folds.clone(),
            }) as Box<dyn InputHighlighter>
        })
    })
}

struct JsonHighlighter {
    /// The editor's text (a rope clone shares its nodes: no copy).
    text: Rope,
    folds: SharedFolds,
}

impl InputHighlighter for JsonHighlighter {
    fn language(&self) -> SharedString {
        "json".into()
    }

    fn update(
        &mut self,
        _edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        _cx: &mut Context<EditorState>,
    ) {
        self.text = text.clone();
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let len = self.text.len();
        let range = range.start.min(len)..range.end.min(len);
        if range.is_empty() {
            return Vec::new();
        }
        // Lex from the start of the first line so strings and keys are seen
        // whole.
        let from = self
            .text
            .line_start_offset(self.text.offset_to_point(range.start).row);
        let in_comment = inside_block_comment(&self.text, from);
        let src: String = self.text.slice(from..range.end).chunks().collect();
        let mut runs = Vec::new();
        let mut cursor = range.start;
        for (r, name) in lex(&src, in_comment) {
            let (s, e) = (r.start + from, r.end + from);
            let (s, e) = (s.max(range.start), e.min(range.end));
            if s >= e || e <= cursor {
                continue;
            }
            if cursor < s {
                runs.push((cursor..s, HighlightStyle::default()));
            }
            runs.push((s..e, resolver.style(name).unwrap_or_default()));
            cursor = e;
        }
        if cursor < range.end {
            runs.push((cursor..range.end, HighlightStyle::default()));
        }
        runs
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.folds.borrow().clone()
    }
}

/// Whether `offset` (a line start) is inside a `/* */` comment: lexes
/// forward from a line start up to [`COMMENT_LOOKBACK`] bytes earlier, so
/// `/*` inside strings (`"image/*"`, `"*/*"`) does not count. The window
/// starts on a line start, which is always a character boundary.
fn inside_block_comment(text: &Rope, offset: usize) -> bool {
    if offset == 0 {
        return false;
    }
    let row = text
        .offset_to_point(offset.saturating_sub(COMMENT_LOOKBACK))
        .row;
    let start = text.line_start_offset(row);
    if start >= offset {
        return false;
    }
    let before: String = text.slice(start..offset).chunks().collect();
    // Inside a comment when the last token is a block comment that runs to
    // the end without closing.
    lex(&before, false).last().is_some_and(|(r, name)| {
        *name == "comment"
            && r.end == before.len()
            && before[r.clone()].starts_with("/*")
            && !(r.len() >= 4 && before[r.clone()].ends_with("*/"))
    })
}

/// Highlight names (as the themes know them) for the tokens of `src`.
/// `in_comment`: `src` starts inside a block comment.
pub fn lex(src: &str, in_comment: bool) -> Vec<(Range<usize>, &'static str)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    if in_comment {
        let end = src.find("*/").map_or(b.len(), |e| e + 2);
        out.push((0..end, "comment"));
        i = end;
    }
    while i < b.len() {
        let c = b[i];
        match c {
            b'"' => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                // A key is a string followed by `:` on the same line.
                let mut j = i;
                while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                    j += 1;
                }
                let name = if j < b.len() && b[j] == b':' {
                    "property"
                } else {
                    "string"
                };
                out.push((start..i, name));
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = src[i..].find('\n').map_or(b.len(), |e| i + e);
                out.push((i..end, "comment"));
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = src[i + 2..].find("*/").map_or(b.len(), |e| i + 2 + e + 2);
                out.push((i..end, "comment"));
                i = end;
            }
            b'{' | b'}' | b'[' | b']' => {
                out.push((i..i + 1, "punctuation.bracket"));
                i += 1;
            }
            b':' | b',' => {
                out.push((i..i + 1, "punctuation.delimiter"));
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                i += 1;
                while i < b.len() && matches!(b[i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                {
                    i += 1;
                }
                out.push((start..i, "number"));
            }
            b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < b.len() && b[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                let name = match &src[start..i] {
                    "true" | "false" => "boolean",
                    "null" => "constant",
                    _ => "",
                };
                if !name.is_empty() {
                    out.push((start..i, name));
                }
            }
            _ => i += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{inside_block_comment, lex};
    use gpui_kit::component::input::{Rope, RopeExt as _};

    fn names(src: &str) -> Vec<(&str, &'static str)> {
        lex(src, false)
            .into_iter()
            .map(|(r, n)| (&src[r], n))
            .collect()
    }

    #[test]
    fn keys_values_and_literals() {
        let n = names(r#"  "Default": "Server=x;\"y\"", "N": -1.5e3, "On": true, "X": null"#);
        assert!(n.contains(&("\"Default\"", "property")));
        assert!(n.contains(&(r#""Server=x;\"y\"""#, "string")));
        assert!(n.contains(&("-1.5e3", "number")));
        assert!(n.contains(&("true", "boolean")));
        assert!(n.contains(&("null", "constant")));
    }

    #[test]
    fn comments_line_and_block() {
        let n = names("// note\n{ /* a */ \"k\": 1 }");
        assert_eq!(n[0], ("// note", "comment"));
        assert!(n.contains(&("/* a */", "comment")));
        // Starting inside a block comment that ends on this line.
        let src = " still comment */ \"k\": 2";
        let toks = lex(src, true);
        assert_eq!(&src[toks[0].0.clone()], " still comment */");
        assert_eq!(toks[0].1, "comment");
        assert!(
            toks.iter()
                .any(|(r, n)| &src[r.clone()] == "\"k\"" && *n == "property")
        );
    }

    #[test]
    fn lookback_finds_open_comment() {
        let rope = Rope::from("{\n/* open\nstill\n*/\n\"k\": 1\n}");
        let line = |n: usize| rope.line_start_offset(n);
        assert!(!inside_block_comment(&rope, line(1)));
        assert!(inside_block_comment(&rope, line(2)));
        assert!(inside_block_comment(&rope, line(3)));
        assert!(!inside_block_comment(&rope, line(4)));
        // `/*` and `*/` inside strings are not comments.
        for src in [
            "{\n\"Accept\": \"image/*\",\n\"k\": 1\n}",
            "{\n\"Path\": \"/api/*\",\n\"k\": 1\n}",
            "{\n\"Accept\": \"*/*\", /* c */\n\"k\": 1\n}",
        ] {
            let rope = Rope::from(src);
            assert!(
                !inside_block_comment(&rope, rope.line_start_offset(2)),
                "{src}"
            );
        }
        // Non-ASCII text longer than the look-back window: the window
        // snaps to a line start, never inside a character.
        let mut big = String::from("{\n");
        for i in 0..4000 {
            big.push_str(&format!("\"مفتاح{i}\": \"قيمة طويلة نوعا ما\",\n"));
        }
        big.push_str("\"end\": 1\n}");
        let rope = Rope::from(big.as_str());
        let last = rope.offset_to_point(rope.len()).row;
        assert!(!inside_block_comment(&rope, rope.line_start_offset(last)));
    }
}
