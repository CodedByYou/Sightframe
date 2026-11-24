//! The find / replace bar: literal or regex, match case, whole word,
//! replacements with `$1` captures, every match highlighted in the editor.

use std::ops::Range;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{
    EditorState, InputState, Position, RangeDecoration, RangeDecorationStyle,
};
use gpui_kit::*;
use np_search::{Matcher, Query};

use crate::document::Document;

pub struct FindBar {
    pub visible: bool,
    pub replace_visible: bool,
    pub find_input: Entity<InputState>,
    pub replace_input: Entity<InputState>,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub matches: Vec<Range<usize>>,
    /// Index into `matches` of the current match.
    pub current: Option<usize>,
    pub error: Option<String>,
}

impl FindBar {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            visible: false,
            replace_visible: false,
            find_input: cx.new(|cx| InputState::new(window, cx).placeholder("Find")),
            replace_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Replace (regex: $1, ${name}, \\n)")
            }),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            matches: Vec::new(),
            current: None,
            error: None,
        }
    }

    pub fn query(&self, cx: &App) -> Query {
        Query {
            pattern: self.find_input.read(cx).value().to_string(),
            regex: self.regex,
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
        }
    }

    pub fn matcher(&self, cx: &App) -> Option<Matcher> {
        self.query(cx).compile().ok()
    }

    pub fn replacement(&self, cx: &App) -> String {
        self.replace_input.read(cx).value().to_string()
    }

    /// Recompute matches for `doc` and repaint its highlights.
    pub fn refresh(&mut self, doc: &mut Document, cx: &mut App) {
        self.error = None;
        let query = self.query(cx);
        let ranges = if !self.visible || query.pattern.is_empty() {
            Vec::new()
        } else {
            match query.compile() {
                Ok(m) => m.find_all(&doc.text(cx)),
                Err(e) => {
                    self.error = Some(e);
                    Vec::new()
                }
            }
        };
        let cursor = doc.editor.read(cx).cursor();
        self.current = if ranges.is_empty() {
            None
        } else {
            Some(ranges.iter().position(|r| r.end >= cursor).unwrap_or(0))
        };
        self.matches = ranges;
        self.paint(doc, cx);
    }

    pub fn paint(&self, doc: &mut Document, cx: &mut App) {
        let theme = cx.theme();
        let all = theme.yellow.opacity(0.28);
        let current = theme.yellow.opacity(0.65);
        let decorations: Vec<RangeDecoration> = self
            .matches
            .iter()
            .enumerate()
            .take(5_000)
            .map(|(i, r)| {
                RangeDecoration::new(r.clone())
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(if Some(i) == self.current {
                        current
                    } else {
                        all
                    })
            })
            .collect();
        match &doc.find_highlights {
            Some(c) => c.set(decorations, cx),
            None => {
                let c = doc.editor.update(cx, |state, cx| {
                    state.create_range_decorations_collection(decorations, cx)
                });
                doc.find_highlights = Some(c);
            }
        }
    }

    pub fn clear(&mut self, doc: &mut Document, cx: &mut App) {
        self.matches.clear();
        self.current = None;
        if let Some(c) = &doc.find_highlights {
            c.set(Vec::new(), cx);
        }
    }

    /// Move to the next (or previous) match and select it.
    pub fn step(&mut self, doc: &mut Document, forward: bool, window: &mut Window, cx: &mut App) {
        if self.matches.is_empty() {
            self.refresh(doc, cx);
        }
        if self.matches.is_empty() {
            return;
        }
        let n = self.matches.len();
        let next = match self.current {
            None => 0,
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
        };
        self.current = Some(next);
        self.select_current(doc, window, cx);
        self.paint(doc, cx);
    }

    pub fn select_current(&self, doc: &Document, window: &mut Window, cx: &mut App) {
        let Some(range) = self.current.and_then(|i| self.matches.get(i)).cloned() else {
            return;
        };
        let pos = {
            use gpui_kit::component::input::RopeExt as _;
            doc.editor.read(cx).text().offset_to_position(range.start)
        };
        // Keep focus in the find/replace field so Enter keeps stepping.
        move_cursor_quietly(&doc.editor, pos, window, cx);
        doc.editor
            .update(cx, |state, cx| state.set_selected_range(range, cx));
    }

    /// Replace the current match, then move to the next one.
    pub fn replace_one(&mut self, doc: &mut Document, window: &mut Window, cx: &mut App) {
        let Some(matcher) = self.matcher(cx) else {
            return;
        };
        let Some(range) = self.current.and_then(|i| self.matches.get(i)).cloned() else {
            self.step(doc, true, window, cx);
            return;
        };
        let text = doc.text(cx);
        let with = matcher.replacement_for(&text, range.clone(), &self.replacement(cx));
        let new_end = range.start + with.len();
        doc.editor.update(cx, |state, cx| {
            state.set_selected_range(range.clone(), cx);
            state.replace(with, window, cx);
        });
        self.refresh(doc, cx);
        // Continue after the replaced text.
        self.current =
            self.matches
                .iter()
                .position(|r| r.start >= new_end)
                .or(if self.matches.is_empty() {
                    None
                } else {
                    Some(0)
                });
        self.select_current(doc, window, cx);
        self.paint(doc, cx);
    }

    /// Replace every match as one undoable edit. Returns how many.
    pub fn replace_all(&mut self, doc: &mut Document, window: &mut Window, cx: &mut App) -> usize {
        let Some(matcher) = self.matcher(cx) else {
            return 0;
        };
        let text = doc.text(cx);
        let (new_text, count) = matcher.replace_all(&text, &self.replacement(cx));
        if count > 0 {
            replace_whole_text(doc, new_text, window, cx);
        }
        self.refresh(doc, cx);
        count
    }

    pub fn status(&self) -> String {
        if let Some(e) = &self.error {
            return e.clone();
        }
        match (self.current, self.matches.len()) {
            (_, 0) => "No results".into(),
            (Some(i), n) if n >= np_search::MAX_MATCHES => format!("{} of {}+", i + 1, n),
            (Some(i), n) => format!("{} of {}", i + 1, n),
            (None, n) => format!("{n} results"),
        }
    }
}

/// Replace the editor's text with `new_text` in a single undo step. Only the
/// span that actually differs is replaced, so Undo restores just that span and
/// the cursor stays put.
pub fn replace_whole_text(doc: &Document, new_text: String, window: &mut Window, cx: &mut App) {
    let cursor = doc.editor.update(cx, |state, cx| {
        let old = state.text().to_string();
        if old == new_text {
            return None;
        }
        let (start, old_end, new_end) = changed_span(&old, &new_text);
        let cursor = state.cursor_position();
        state.set_selected_range(start..old_end, cx);
        state.replace(new_text[start..new_end].to_string(), window, cx);
        Some(cursor)
    });
    // The edit may target a tab in the background (copy across, reload):
    // never pull focus to it.
    if let Some(cursor) = cursor {
        move_cursor_quietly(&doc.editor, cursor, window, cx);
    }
}

/// Move an editor's cursor without taking keyboard focus.
/// (`set_cursor_position` focuses the editor as a side effect.)
pub fn move_cursor_quietly(
    editor: &Entity<EditorState>,
    pos: Position,
    window: &mut Window,
    cx: &mut App,
) {
    let previous = window.focused(cx);
    editor.update(cx, |s, cx| {
        s.unfold_at(pos, cx);
        s.set_cursor_position(pos, window, cx)
    });
    match previous {
        Some(handle) => handle.focus(window, cx),
        None => window.blur(cx),
    }
}

/// Byte range that differs between `a` and `b`: `(start, end_in_a, end_in_b)`,
/// on char boundaries.
pub fn changed_span(a: &str, b: &str) -> (usize, usize, usize) {
    let mut start = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(start) || !b.is_char_boundary(start) {
        start -= 1;
    }
    let max_suffix = (a.len() - start).min(b.len() - start);
    let mut suffix = a
        .bytes()
        .rev()
        .zip(b.bytes().rev())
        .take(max_suffix)
        .take_while(|(x, y)| x == y)
        .count();
    while !a.is_char_boundary(a.len() - suffix) || !b.is_char_boundary(b.len() - suffix) {
        suffix -= 1;
    }
    (start, a.len() - suffix, b.len() - suffix)
}

#[cfg(test)]
mod tests {
    use super::changed_span;

    #[test]
    fn spans() {
        assert_eq!(changed_span("abcXdef", "abcYYdef"), (3, 4, 5));
        assert_eq!(changed_span("aaa", "aaaa"), (3, 3, 4));
        assert_eq!(changed_span("é1", "é2"), (2, 3, 3));
        assert_eq!(changed_span("xé", "yé"), (0, 1, 1));
    }
}
