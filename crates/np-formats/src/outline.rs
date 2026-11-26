//! A document's outline: every JSON key (and array item) or XML element, with
//! where it is, for a path bar that follows the caret
//! (`appsettings.json › Logging › LogLevel › Default`) and lets you jump to a
//! neighbour.

use std::ops::Range;

/// One key or element. Small on purpose (one per key of every open file):
/// its own name and its parent; the full path is built when needed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineItem {
    /// The key (`LogLevel`), the array index (`2`), or the element's path
    /// segment (`add[@key=Env]`).
    pub seg: Box<str>,
    /// An array item: shown as `[2]`.
    pub index: bool,
    /// 0 for top-level keys (JSON) or the root element (XML).
    pub depth: u32,
    /// From the key (`"Logging": {…}`) or `<` to the end of the value or
    /// element.
    pub range: Range<usize>,
    /// Index of the item it is inside, in the same list.
    pub parent: Option<u32>,
    /// An object, array or element with children.
    pub has_children: bool,
}

/// Every key or element of a document, in document order (a parent before
/// its children).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outline {
    pub items: Vec<OutlineItem>,
    /// XML paths (`a/b`) rather than JSON ones (`a:b`).
    pub xml: bool,
}

/// At most this many items: a path bar over a huge generated file is not
/// worth the memory.
pub const MAX_ITEMS: usize = 200_000;

impl Outline {
    /// What the path bar shows: `LogLevel`, `[2]`, `add · Env`.
    pub fn label(&self, ix: usize) -> String {
        let it = &self.items[ix];
        if it.index {
            return format!("[{}]", it.seg);
        }
        if !self.xml {
            return it.seg.to_string();
        }
        match it.seg.split_once('[') {
            Some((name, rest)) => {
                let inner = rest.trim_end_matches(']');
                match inner.split_once('=') {
                    Some((_, v)) => format!("{name} \u{b7} {v}"),
                    None => format!("{name} {inner}"),
                }
            }
            None => it.seg.to_string(),
        }
    }

    /// The item's path as section paths are written elsewhere:
    /// `Logging:LogLevel` (JSON), `configuration/appSettings/add[@key=Env]` (XML).
    pub fn path(&self, ix: usize) -> String {
        let mut segs = Vec::new();
        let mut cur = Some(ix);
        while let Some(i) = cur {
            segs.push(&*self.items[i].seg);
            cur = self.items[i].parent.map(|p| p as usize);
        }
        segs.reverse();
        segs.join(if self.xml { "/" } else { ":" })
    }

    /// The items holding `offset`, outermost first: the path at the caret.
    pub fn chain_at(&self, offset: usize) -> Vec<usize> {
        let items = &self.items;
        let mut chain: Vec<usize> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            if item.range.start > offset {
                break;
            }
            if offset < item.range.end.max(item.range.start + 1) {
                while chain.last().is_some_and(|&c| items[c].depth >= item.depth) {
                    chain.pop();
                }
                chain.push(i);
            }
        }
        chain
    }

    /// The items next to `ix`: everything with the same parent, in order.
    pub fn siblings(&self, ix: usize) -> Vec<usize> {
        self.children(self.items[ix].parent.map(|p| p as usize))
    }

    /// The children of `ix` (or the top level, for `None`), in order.
    pub fn children(&self, ix: Option<usize>) -> Vec<usize> {
        let parent = ix.map(|i| i as u32);
        self.items.iter().enumerate().filter(|(_, it)| it.parent == parent).map(|(i, _)| i).collect()
    }
}

/// The outline of a JSON document, or `None` when it does not parse.
pub fn json(src: &str) -> Option<Outline> {
    use crate::json::Node;
    let (root, _) = crate::json::parse(src).ok()?;
    let mut out = Vec::new();
    fn visit(n: &Node, depth: u32, parent: Option<u32>, out: &mut Vec<OutlineItem>) {
        let children: Vec<(Box<str>, bool, Range<usize>, &Node)> = match n {
            Node::Object { members, .. } => members
                .iter()
                .map(|m| (m.key.as_str().into(), false, m.key_span.start..m.value.span().end, &m.value))
                .collect(),
            Node::Array { items, .. } => items
                .iter()
                .enumerate()
                .map(|(i, v)| (i.to_string().into(), true, v.span(), v))
                .collect(),
            Node::Scalar { .. } => return,
        };
        for (seg, index, range, child) in children {
            if out.len() >= MAX_ITEMS {
                return;
            }
            let has_children = match child {
                Node::Object { members, .. } => !members.is_empty(),
                Node::Array { items, .. } => !items.is_empty(),
                Node::Scalar { .. } => false,
            };
            let ix = out.len() as u32;
            out.push(OutlineItem { seg, index, depth, range, parent, has_children });
            visit(child, depth + 1, Some(ix), out);
        }
    }
    visit(&root, 0, None, &mut out);
    out.shrink_to_fit();
    Some(Outline { items: out, xml: false })
}

/// Like [`json`], for a document being typed: when it does not parse because
/// a value is missing (`"Name": ` with nothing after it yet), the outline of
/// the text with `null` there, mapped back. So the path bar keeps its place
/// while a new key is typed.
pub fn json_while_typing(src: &str) -> Option<Outline> {
    if let Some(o) = json(src) {
        return Some(o);
    }
    let mut text = src.to_string();
    // Where `null` went in (in `src`'s offsets), at most a few times.
    let mut inserted: Vec<usize> = Vec::new();
    for _ in 0..3 {
        let err = match crate::json::parse(&text) {
            Ok(_) => break,
            Err(e) => e,
        };
        let at = err.range.start.min(text.len());
        if !text.is_char_boundary(at) {
            return None;
        }
        // Only a missing value: after `:` (or `[` / `,` in an array) with
        // nothing but whitespace in between.
        let before = text[..at].trim_end();
        if !before.ends_with(':') {
            return None;
        }
        text.insert_str(at, "null");
        let shift = inserted.iter().filter(|&&i| i < at).count() * 4;
        inserted.push(at - shift);
    }
    let mut o = json(&text)?;
    if inserted.is_empty() {
        return Some(o);
    }
    inserted.sort_unstable();
    let back = |x: usize| {
        let mut x = x;
        for (n, &i) in inserted.iter().enumerate().rev() {
            // Where the n-th insertion is in `text` (the earlier ones come
            // before it); undone from the last back, so `at` stays valid.
            let at = i + n * 4;
            if x >= at + 4 {
                x -= 4;
            } else if x > at {
                x = at;
            }
        }
        x
    };
    for it in &mut o.items {
        it.range = back(it.range.start)..back(it.range.end);
    }
    Some(o)
}

/// The outline of an XML document, or `None` when it is not well-formed.
pub fn xml(src: &str) -> Option<Outline> {
    let spans = crate::xml::element_spans(src)?;
    let mut out: Vec<OutlineItem> = Vec::with_capacity(spans.len().min(MAX_ITEMS));
    let mut stack: Vec<usize> = Vec::new();
    for (path, range) in spans.into_iter().take(MAX_ITEMS) {
        let depth = path.matches('/').count() as u32;
        while stack.last().is_some_and(|&i| out[i].depth >= depth) {
            stack.pop();
        }
        let parent = stack.last().copied();
        if let Some(p) = parent {
            out[p].has_children = true;
        }
        let seg: Box<str> = path.rsplit('/').next().unwrap_or(&path).into();
        out.push(OutlineItem { seg, index: false, depth, range, parent: parent.map(|p| p as u32), has_children: false });
        stack.push(out.len() - 1);
    }
    Some(Outline { items: out, xml: true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_path_at_the_caret() {
        let src = "{\n  \"Logging\": {\n    \"LogLevel\": { \"Default\": \"Info\", \"Shop\": 1 }\n  },\n  \"Hosts\": [ \"a\", \"b\" ]\n}";
        let o = json(src).unwrap();
        let at = |needle: &str| src.find(needle).unwrap() + 1;
        let labels = |chain: Vec<usize>| chain.iter().map(|&i| o.label(i)).collect::<Vec<_>>();
        assert_eq!(labels(o.chain_at(at("Info"))), ["Logging", "LogLevel", "Default"]);
        assert_eq!(labels(o.chain_at(at("\"b\""))), ["Hosts", "[1]"]);
        assert!(o.chain_at(0).is_empty(), "the opening brace is no key");
        let default = (0..o.items.len()).find(|&i| o.path(i) == "Logging:LogLevel:Default").unwrap();
        let sib: Vec<_> = o.siblings(default).iter().map(|&i| o.label(i)).collect();
        assert_eq!(sib, ["Default", "Shop"]);
        let top: Vec<_> = o.children(None).iter().map(|&i| o.label(i)).collect();
        assert_eq!(top, ["Logging", "Hosts"]);
        assert!(o.items[o.children(None)[0]].has_children);
        let b = o.chain_at(at("\"b\""))[1];
        assert_eq!(o.path(b), "Hosts:1", "array items by number, for jumping");
    }

    #[test]
    fn xml_path_at_the_caret() {
        let src = "<configuration>\n  <appSettings>\n    <add key=\"Env\" value=\"Prod\" />\n    <add key=\"Region\" value=\"qa\" />\n  </appSettings>\n  <system.webServer><handlers /></system.webServer>\n</configuration>";
        let o = xml(src).unwrap();
        let at = |needle: &str| src.find(needle).unwrap() + 1;
        let labels = |chain: Vec<usize>| chain.iter().map(|&i| o.label(i)).collect::<Vec<_>>();
        assert_eq!(labels(o.chain_at(at("Prod"))), ["configuration", "appSettings", "add \u{b7} Env"]);
        assert_eq!(labels(o.chain_at(at("handlers"))), ["configuration", "system.webServer", "handlers"]);
        let env = o.chain_at(at("Prod"))[2];
        assert_eq!(o.siblings(env).len(), 2);
        assert_eq!(o.path(env), "configuration/appSettings/add[@key=Env]");
    }

    #[test]
    fn a_key_without_its_value_yet_keeps_the_path() {
        let src = "{\n  \"Logging\": {\n    \"Level\": \"Info\",\n    \"Name\": \n  }\n}";
        assert!(json(src).is_none());
        let o = json_while_typing(src).unwrap();
        let caret = src.find("\"Name\"").unwrap() + 2;
        let labels: Vec<_> = o.chain_at(caret).iter().map(|&i| o.label(i)).collect();
        assert_eq!(labels, ["Logging", "Name"]);
        // Ranges are back in the typed text's offsets.
        let logging = o.chain_at(caret)[0];
        assert_eq!(&src[o.items[logging].range.clone()][..9], "\"Logging\"");
        assert!(o.items[logging].range.end <= src.len());
        assert!(json_while_typing("{ \"a\": [ }").is_none(), "other breakage stays broken");
        // Two missing values.
        let two = "{\n  \"A\": ,\n  \"B\": {\n    \"C\": \n  }\n}";
        let o = json_while_typing(two).unwrap();
        let c = two.find("\"C\"").unwrap() + 1;
        let labels: Vec<_> = o.chain_at(c).iter().map(|&i| o.label(i)).collect();
        assert_eq!(labels, ["B", "C"]);
        let b_ix = o.chain_at(c)[0];
        assert!(two[o.items[b_ix].range.clone()].starts_with("\"B\": {"), "{:?}", &two[o.items[b_ix].range.clone()]);
    }

    #[test]
    fn broken_documents_have_no_outline() {
        assert!(json("{ \"a\": ").is_none());
        assert!(xml("<a><b></a>").is_none());
    }
}
