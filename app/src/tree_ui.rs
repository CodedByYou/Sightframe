//! The Tree panel: a JSON (or XML) file as a tree of its keys and elements,
//! built from the outline the path bar already keeps (no second parse).
//! Rows are made only for what is on screen; it follows the caret.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::RopeExt as _;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_core::FileKind;
use np_formats::outline::Outline;

use crate::workspace::Workspace;

/// Open by default: the top level's children are shown, deeper ones closed.
const OPEN_DEPTH: u32 = 1;
/// Most bytes of a value read for its preview.
const PREVIEW_BYTES: usize = 160;

#[derive(Default)]
pub struct TreeState {
    /// Containers opened or closed (by path), by hand or by following the
    /// caret; the rest follow the default.
    pub open: RefCell<HashMap<String, bool>>,
    /// Of those, the ones only following the caret opened: closed again
    /// once the caret has left them.
    auto: RefCell<HashSet<String>>,
    /// Expand all / Collapse all: the default for every container.
    pub all_open: Option<bool>,
    pub scroll: UniformListScrollHandle,
    /// The row last scrolled to for the caret: (document, item).
    followed: Cell<Option<(u64, usize)>>,
    /// Children per item, for the outline it was counted from.
    counts: RefCell<Option<(usize, Rc<Vec<u32>>)>>,
}

impl TreeState {
    /// The panel closed: nothing of it is kept (the open containers too,
    /// so it opens as new next time).
    pub fn release(&mut self) {
        *self = TreeState::default();
    }

    fn counts(&self, o: &Arc<Outline>) -> Rc<Vec<u32>> {
        let key = Arc::as_ptr(o) as usize;
        if let Some((k, c)) = &*self.counts.borrow()
            && *k == key
        {
            return c.clone();
        }
        let mut c = vec![0u32; o.items.len()];
        for it in &o.items {
            if let Some(p) = it.parent {
                c[p as usize] += 1;
            }
        }
        let c = Rc::new(c);
        *self.counts.borrow_mut() = Some((key, c.clone()));
        c
    }
}

/// The rows shown: every item whose containers are all open.
fn visible(o: &Outline, open: &HashMap<String, bool>, all_open: Option<bool>) -> Vec<u32> {
    let sep = if o.xml { "/" } else { ":" };
    let mut out = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let n = o.items.len();
    let mut i = 0;
    while i < n {
        let it = &o.items[i];
        stack.truncate(it.depth as usize);
        out.push(i as u32);
        if it.has_children {
            let path = match stack.last() {
                Some(p) => format!("{p}{sep}{}", it.seg),
                None => it.seg.to_string(),
            };
            let default = all_open.unwrap_or(it.depth < OPEN_DEPTH);
            if open.get(&path).copied().unwrap_or(default) {
                stack.push(path);
                i += 1;
            } else {
                let d = it.depth;
                i += 1;
                while i < n && o.items[i].depth > d {
                    i += 1;
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

/// The item at the caret: the innermost one holding it, else (the caret
/// after a value, at the end of its line) the last one starting before it.
fn item_at(o: &Outline, caret: usize) -> Option<usize> {
    if let Some(&last) = o.chain_at(caret).last() {
        let r = &o.items[last].range;
        if caret < r.end.max(r.start + 1) {
            return Some(last);
        }
    }
    let n = o.items.partition_point(|it| it.range.start <= caret);
    n.checked_sub(1)
}

/// What a JSON value looks like, from its first bytes: the preview of a
/// leaf (`"Information"`, `true`, `30`) or the kind of a container.
fn json_value(text: &str, index: bool) -> &str {
    let rest = if index {
        text
    } else {
        // Past the key: `"Default": …`.
        let b = text.as_bytes();
        let mut j = 1;
        while j < b.len() && b[j] != b'"' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        let after = text.get(j + 1..).unwrap_or("");
        after.trim_start().strip_prefix(':').unwrap_or(after)
    };
    rest.trim()
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let note = |s: &str| div().p_4().text_sm().text_color(theme.muted_foreground).child(s.to_string()).into_any_element();
    let Some(doc) = ws.active_doc() else {
        return note("Open a JSON or XML file to see its tree.");
    };
    if !matches!(doc.kind, FileKind::Json | FileKind::Xml) {
        return note("The tree is for JSON and XML files.");
    }
    let len = doc.editor.read(cx).text().len();
    if len > crate::document::OUTLINE_MAX_BYTES {
        return note("This file is too large for the tree (over 4 MB): the Keys panel lists its values.");
    }
    let Some(outline) = doc.outline.clone() else {
        return note("Reading the file\u{2026} (no tree while it does not parse)");
    };
    if outline.items.is_empty() {
        return note("Nothing in this file yet.");
    }
    let state = &ws.tree;
    let caret = doc.editor.read(cx).cursor();
    let current = item_at(&outline, caret);
    // Follow the caret: open what holds its item, once each time it moves
    // to another item (kept open, like a click would).
    let moved = current.is_some_and(|cur| state.followed.get() != Some((doc.id, cur)));
    if moved && let Some(cur) = current {
        let mut holders = Vec::new();
        let mut p = outline.items[cur].parent;
        while let Some(i) = p {
            holders.push((outline.path(i as usize), outline.items[i as usize].depth));
            p = outline.items[i as usize].parent;
        }
        let mut open = state.open.borrow_mut();
        let mut auto = state.auto.borrow_mut();
        auto.retain(|path| {
            let keep = holders.iter().any(|(h, _)| h == path);
            if !keep {
                open.remove(path);
            }
            keep
        });
        for (path, depth) in holders {
            let default = state.all_open.unwrap_or(depth < OPEN_DEPTH);
            if !open.get(&path).copied().unwrap_or(default) {
                open.insert(path.clone(), true);
                auto.insert(path);
            }
        }
    }
    let rows = Rc::new(visible(&outline, &state.open.borrow(), state.all_open));
    let counts = state.counts(&outline);
    // Follow the caret: scroll once each time it moves to another item.
    if moved && let Some(cur) = current {
        state.followed.set(Some((doc.id, cur)));
        if let Ok(pos) = rows.binary_search(&(cur as u32)) {
            state.scroll.scroll_to_item(pos, ScrollStrategy::Center);
        }
    }

    let editor = doc.editor.clone();
    let doc_id = doc.id;
    let xml = outline.xml;
    let view = cx.entity().downgrade();
    let list = {
        let (rows, outline, theme) = (rows.clone(), outline.clone(), theme.clone());
        uniform_list("tree", rows.len(), move |range, _, cx| {
            range
                .map(|pos| {
                    let ix = rows[pos] as usize;
                    let it = &outline.items[ix];
                    let open = rows.get(pos + 1).is_some_and(|&n| outline.items[n as usize].parent == Some(ix as u32));
                    let label = outline.label(ix);
                    // A leaf's value, or what a container holds.
                    let (hint, hint_color) = if xml {
                        if it.has_children {
                            (format!("{}", counts[ix]), theme.muted_foreground)
                        } else {
                            (String::new(), theme.muted_foreground)
                        }
                    } else {
                        let rope = editor.read(cx).text();
                        let end = it.range.end.min(it.range.start + PREVIEW_BYTES).min(rope.len());
                        let start = it.range.start.min(end);
                        let head = rope.slice(start..end).to_string();
                        let v = json_value(&head, it.index);
                        let n = counts[ix];
                        match v.as_bytes().first() {
                            Some(b'{') => (format!("{{{n}}}"), theme.muted_foreground),
                            Some(b'[') => (format!("[{n}]"), theme.muted_foreground),
                            Some(b'"') => (v.lines().next().unwrap_or("").to_string(), theme.green),
                            Some(b't' | b'f') => (v.to_string(), theme.blue),
                            Some(b'n') => (v.to_string(), theme.muted_foreground),
                            Some(_) => (v.to_string(), theme.yellow),
                            None => (String::new(), theme.muted_foreground),
                        }
                    };
                    let path = it.has_children.then(|| outline.path(ix));
                    let target = it.range.start;
                    let (view_row, view_chev, editor_row) = (view.clone(), view.clone(), editor.clone());
                    h_flex()
                        .id(("tree-row", ix))
                        .w_full()
                        .h(px(22.))
                        .pl(px(6. + it.depth as f32 * 14.))
                        .pr_2()
                        .gap_1()
                        .items_center()
                        .text_xs()
                        .cursor_pointer()
                        .when(current == Some(ix), |el| el.bg(theme.sidebar_accent))
                        .hover(|s| s.bg(theme.sidebar_accent.opacity(0.6)))
                        .child(match path {
                            Some(path) => div()
                                .id(("tree-chev", ix))
                                .w(px(14.))
                                .flex_shrink_0()
                                .child(
                                    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                        .xsmall()
                                        .text_color(theme.muted_foreground),
                                )
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let path = path.clone();
                                    let _ = view_chev.update(cx, |this, cx| {
                                        this.tree.auto.borrow_mut().remove(&path);
                                        this.tree.open.borrow_mut().insert(path, !open);
                                        cx.notify();
                                    });
                                })
                                .into_any_element(),
                            None => div().w(px(14.)).flex_shrink_0().into_any_element(),
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(relative(0.6))
                                .truncate()
                                .text_color(if it.index { theme.muted_foreground } else { theme.sidebar_foreground })
                                .child(label),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_color(hint_color).child(hint))
                        // Go to it in the editor.
                        .on_click(move |_, window, cx| {
                            editor_row.update(cx, |state, cx| {
                                let at = target.min(state.text().len());
                                let pos = state.text().offset_to_position(at);
                                state.unfold_at(pos, cx);
                                state.set_cursor_position(pos, window, cx);
                                state.focus(window, cx);
                            });
                            let _ = view_row.update(cx, |_, cx| cx.notify());
                        })
                })
                .collect()
        })
        .track_scroll(&state.scroll)
        .size_full()
    };

    let set_all = |open: bool| {
        move |this: &mut Workspace, _: &ClickEvent, _: &mut Window, cx: &mut Context<Workspace>| {
            this.tree.all_open = Some(open);
            this.tree.open.borrow_mut().clear();
            this.tree.auto.borrow_mut().clear();
            cx.notify();
        }
    };
    let _ = doc_id;
    v_flex()
        .size_full()
        .child(
            h_flex()
                .px_2()
                .py_1()
                .gap_1()
                .border_b_1()
                .border_color(theme.border)
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(div().flex_1().child(format!("{} {}", outline.items.len(), if xml { "elements" } else { "keys" })))
                .child(Button::new("tree-open-all").label("Expand all").xsmall().ghost().on_click(cx.listener(set_all(true))))
                .child(Button::new("tree-close-all").label("Collapse all").xsmall().ghost().on_click(cx.listener(set_all(false)))),
        )
        .child(div().flex_1().min_h_0().child(list))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{item_at, json_value, visible};
    use std::collections::HashMap;

    #[test]
    fn rows_follow_open_containers() {
        let o = np_formats::outline::json(r#"{"A":{"B":{"C":1}},"D":[1,2]}"#).unwrap();
        let labels = |rows: Vec<u32>| rows.iter().map(|&i| o.label(i as usize)).collect::<Vec<_>>().join(" ");
        let none = HashMap::new();
        // Top level open: A, B (closed), D, [0], [1].
        assert_eq!(labels(visible(&o, &none, None)), "A B D [0] [1]");
        let open_b: HashMap<String, bool> = [("A:B".to_string(), true)].into();
        assert_eq!(labels(visible(&o, &open_b, None)), "A B C D [0] [1]");
        let closed_a: HashMap<String, bool> = [("A".to_string(), false)].into();
        assert_eq!(labels(visible(&o, &closed_a, None)), "A D [0] [1]");
        assert_eq!(labels(visible(&o, &none, Some(false))), "A D");
        assert_eq!(labels(visible(&o, &none, Some(true))), "A B C D [0] [1]");
    }

    #[test]
    fn caret_after_a_value_is_on_its_key() {
        let src = "{\n  \"On\": true,\n  \"N\": 2\n}";
        let o = np_formats::outline::json(src).unwrap();
        let end_of_line = src.find("true,").unwrap() + 5;
        assert_eq!(item_at(&o, end_of_line).map(|i| o.label(i)), Some("On".to_string()));
        let inside = src.find('2').unwrap();
        assert_eq!(item_at(&o, inside).map(|i| o.label(i)), Some("N".to_string()));
    }

    #[test]
    fn json_value_after_the_key() {
        assert_eq!(json_value(r#""Default": "Information""#, false), r#""Information""#);
        assert_eq!(json_value(r#""a\"b" : true"#, false), "true");
        assert_eq!(json_value("42", true), "42");
    }
}
