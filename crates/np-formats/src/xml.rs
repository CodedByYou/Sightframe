//! XML for `web.config`, `*.csproj`, publish profiles and friends.
//!
//! Everything works from quick-xml's event stream rather than a DOM, so the
//! formatter keeps comments, CDATA, the XML declaration, entity references and
//! attribute order exactly as written.

use std::collections::HashMap;

use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};

use crate::{Entry, Issue, LineIndex, Report, Severity};

#[derive(Clone, Debug)]
enum Ev {
    Decl(String),
    Pi(String),
    DocType(String),
    Comment(String),
    CData(String),
    Start {
        raw: String,
        name: String,
    },
    Empty {
        raw: String,
    },
    End {
        name: String,
    },
    Text(String),
    /// Whitespace that held a blank line in the source.
    Blank,
    /// Whitespace on one line. Kept only as the sole content of an element
    /// (`<value> </value>`), where it is data rather than indentation.
    Ws(String),
}

/// An element as the walker sees it.
struct Elem {
    name: String,
    attrs: Vec<(String, String)>,
    offset: usize,
}

fn elem(e: &BytesStart, offset: usize) -> Result<Elem, String> {
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let mut attrs = Vec::new();
    let mut it = e.attributes();
    it.with_checks(true);
    for a in it {
        let a = a.map_err(|err| format!("<{name}>: {err}"))?;
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let value = a
            .unescape_value()
            .map(|v| v.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(&a.value).into_owned());
        attrs.push((key, value));
    }
    Ok(Elem {
        name,
        attrs,
        offset,
    })
}

fn s(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Callbacks fired while walking a well-formed document.
trait Visitor {
    fn open(&mut self, _e: &Elem, _empty: bool) {}
    fn close(&mut self) {}
    fn text(&mut self, _text: &str, _offset: usize) {}
}

struct NoVisitor;
impl Visitor for NoVisitor {}

/// Walk the document, collecting events. Returns the first well-formedness
/// error as `(offset, message)`.
fn walk(src: &str, visitor: &mut dyn Visitor) -> Result<Vec<Ev>, (usize, String)> {
    let mut reader = Reader::from_str(src);
    {
        let cfg = reader.config_mut();
        cfg.trim_text(false);
        cfg.check_end_names = true;
        cfg.check_comments = true;
    }
    let mut events = Vec::new();
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut roots = 0usize;
    let mut text = String::new();
    let mut text_offset = 0usize;

    let flush_text =
        |text: &mut String, events: &mut Vec<Ev>, visitor: &mut dyn Visitor, offset: usize| {
            if text.is_empty() {
                return;
            }
            if text.trim().is_empty() {
                if text.matches('\n').count() > 1 {
                    events.push(Ev::Blank);
                } else if !text.contains('\n') {
                    events.push(Ev::Ws(std::mem::take(text)));
                }
            } else {
                visitor.text(text, offset);
                events.push(Ev::Text(std::mem::take(text)));
            }
            text.clear();
        };

    loop {
        let offset = reader.buffer_position() as usize;
        let event = match reader.read_event() {
            Ok(ev) => ev,
            Err(err) => {
                let at = reader.error_position() as usize;
                return Err((at.min(src.len()), err.to_string()));
            }
        };
        match &event {
            Event::Text(_) | Event::GeneralRef(_) => {}
            _ => flush_text(&mut text, &mut events, visitor, text_offset),
        }
        match event {
            Event::Eof => break,
            Event::Text(t) => {
                if text.is_empty() {
                    text_offset = offset;
                }
                let raw = s(&t);
                if stack.is_empty() && !raw.trim().is_empty() {
                    return Err((offset, "Text outside the root element".into()));
                }
                text.push_str(&raw);
            }
            Event::GeneralRef(r) => {
                if text.is_empty() {
                    text_offset = offset;
                }
                text.push('&');
                text.push_str(&s(&r));
                text.push(';');
            }
            Event::Decl(d) => events.push(Ev::Decl(s(&d))),
            Event::PI(p) => events.push(Ev::Pi(s(&p))),
            Event::DocType(d) => events.push(Ev::DocType(s(&d))),
            Event::Comment(c) => events.push(Ev::Comment(s(&c))),
            Event::CData(c) => {
                let raw = s(&c);
                visitor.text(&raw, offset + "<![CDATA[".len());
                events.push(Ev::CData(raw));
            }
            Event::Start(e) => {
                let el = elem(&e, offset).map_err(|m| (offset, m))?;
                if stack.is_empty() {
                    roots += 1;
                    if roots > 1 {
                        return Err((
                            offset,
                            format!(
                                "Second root element <{}>: an XML document has exactly one root",
                                el.name
                            ),
                        ));
                    }
                }
                visitor.open(&el, false);
                stack.push((el.name.clone(), offset));
                events.push(Ev::Start {
                    raw: s(&e),
                    name: el.name,
                });
            }
            Event::Empty(e) => {
                let el = elem(&e, offset).map_err(|m| (offset, m))?;
                if stack.is_empty() {
                    roots += 1;
                    if roots > 1 {
                        return Err((
                            offset,
                            format!(
                                "Second root element <{}>: an XML document has exactly one root",
                                el.name
                            ),
                        ));
                    }
                }
                visitor.open(&el, true);
                visitor.close();
                events.push(Ev::Empty { raw: s(&e) });
            }
            Event::End(e) => {
                let name = s(e.name().as_ref());
                stack.pop();
                visitor.close();
                events.push(Ev::End { name });
            }
        }
    }
    if let Some((name, offset)) = stack.last() {
        return Err((*offset, format!("<{name}> is never closed")));
    }
    if roots == 0 {
        return Err((0, "No root element".into()));
    }
    Ok(events)
}

fn identity_attr(e: &Elem) -> Option<(&str, &str)> {
    for want in ["key", "name", "fileExtension", "path", "id"] {
        if let Some((k, v)) = e.attrs.iter().find(|(k, _)| k == want) {
            return Some((k.as_str(), v.as_str()));
        }
    }
    None
}

/// Lints for IIS / ASP.NET collections: duplicate `<add>` and `<mimeMap>`
/// entries, honouring `<remove>` and `<clear/>`.
struct Lints<'a> {
    index: &'a LineIndex<'a>,
    frames: Vec<(String, HashMap<String, usize>)>,
    issues: Vec<(Severity, usize, String)>,
}

impl Visitor for Lints<'_> {
    fn open(&mut self, e: &Elem, empty: bool) {
        if let Some((parent, seen)) = self.frames.last_mut() {
            match e.name.as_str() {
                "clear" => seen.clear(),
                "remove" => {
                    if let Some((_, v)) = identity_attr(e) {
                        seen.remove(&v.to_ascii_lowercase());
                    }
                }
                "add" | "mimeMap" => {
                    if let Some((attr, value)) = identity_attr(e) {
                        let id = value.to_ascii_lowercase();
                        if let Some(first) = seen.get(&id) {
                            let msg = match parent.as_str() {
                                "appSettings" => format!(
                                    "Duplicate appSettings key \"{value}\" (first on line {}): the last value wins",
                                    self.index.line(*first) + 1
                                ),
                                "connectionStrings" => format!(
                                    "Duplicate connection string \"{value}\": .NET fails with \"The entry '{value}' has already been added\""
                                ),
                                _ => format!(
                                    "Duplicate <{}> {attr}=\"{value}\" in <{parent}>: IIS fails with HTTP 500.19 (cannot add duplicate collection entry). Add a <remove {attr}=\"{value}\"/> first or delete one",
                                    e.name
                                ),
                            };
                            let sev = if parent == "appSettings" {
                                Severity::Warning
                            } else {
                                Severity::Error
                            };
                            self.issues.push((sev, e.offset, msg));
                        } else {
                            seen.insert(id, e.offset);
                        }
                    }
                }
                _ => {}
            }
        }
        if e.name == "aspNetCore" {
            let get = |k: &str| {
                e.attrs
                    .iter()
                    .find(|(a, _)| a == k)
                    .map(|(_, v)| v.as_str())
            };
            if get("stdoutLogEnabled").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                let file = get("stdoutLogFile").unwrap_or(".\\logs\\stdout");
                self.issues.push((
                    Severity::Info,
                    e.offset,
                    format!(
                        "stdout logging is on ({file}). The folder must exist and the app pool identity needs write access, or the app fails to start with 500.30/502.5"
                    ),
                ));
            }
        }
        if !empty {
            self.frames.push((e.name.clone(), HashMap::new()));
        }
    }
}

/// Health check: well-formedness plus web.config lints.
pub fn check(src: &str) -> Report {
    let index = LineIndex::new(src);
    let mut lints = LintAdapter {
        inner: Lints {
            index: &index,
            frames: Vec::new(),
            issues: Vec::new(),
        },
        empties: Vec::new(),
    };
    match walk(src, &mut lints) {
        Ok(_) => {
            let issues = lints
                .inner
                .issues
                .into_iter()
                .map(|(severity, offset, message)| {
                    let (line, column) = index.position(offset);
                    Issue {
                        severity,
                        line,
                        column,
                        range: offset..offset + 1,
                        message,
                    }
                })
                .collect();
            Report { issues }
        }
        Err((offset, message)) => {
            let (line, column) = index.position(offset);
            Report {
                issues: vec![Issue {
                    severity: Severity::Error,
                    line,
                    column,
                    range: offset..(offset + 1).min(src.len()),
                    message,
                }],
            }
        }
    }
}

/// Keeps the lint frame stack balanced: `walk` calls `close` for both empty
/// and non-empty elements, but only non-empty ones pushed a frame.
struct LintAdapter<'a> {
    inner: Lints<'a>,
    empties: Vec<bool>,
}

impl Visitor for LintAdapter<'_> {
    fn open(&mut self, e: &Elem, empty: bool) {
        self.inner.open(e, empty);
        self.empties.push(empty);
    }
    fn close(&mut self) {
        if let Some(empty) = self.empties.pop()
            && !empty
        {
            self.inner.frames.pop();
        }
    }
}

/// Re-indent with `indent`, keeping comments, CDATA, the declaration,
/// attribute order and quoting. Elements holding only text stay on one line.
pub fn format(src: &str, indent: &str) -> Result<String, Issue> {
    let events = walk(src, &mut NoVisitor).map_err(|(offset, message)| {
        let (line, column) = LineIndex::new(src).position(offset);
        Issue {
            severity: Severity::Error,
            line,
            column,
            range: offset..offset + 1,
            message,
        }
    })?;

    let mut out = String::with_capacity(src.len() + src.len() / 4);
    let mut depth = 0usize;
    let line = |out: &mut String, depth: usize, s: &str| {
        for _ in 0..depth {
            out.push_str(indent);
        }
        out.push_str(s);
        out.push('\n');
    };

    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Ev::Decl(d) => line(&mut out, depth, &format!("<?{d}?>")),
            Ev::Pi(p) => line(&mut out, depth, &format!("<?{p}?>")),
            Ev::DocType(d) => {
                let sep = if d.starts_with(char::is_whitespace) {
                    ""
                } else {
                    " "
                };
                line(&mut out, depth, &format!("<!DOCTYPE{sep}{d}>"))
            }
            Ev::Comment(c) => line(&mut out, depth, &format!("<!--{c}-->")),
            Ev::CData(c) => line(&mut out, depth, &format!("<![CDATA[{c}]]>")),
            Ev::Empty { raw } => line(&mut out, depth, &format!("<{raw}/>")),
            Ev::Start { raw, name } => match (events.get(i + 1), events.get(i + 2)) {
                (Some(Ev::Text(t)), Some(Ev::End { .. })) => {
                    line(&mut out, depth, &format!("<{raw}>{t}</{name}>"));
                    i += 2;
                }
                (Some(Ev::Ws(w)), Some(Ev::End { .. })) => {
                    line(&mut out, depth, &format!("<{raw}>{w}</{name}>"));
                    i += 2;
                }
                (Some(Ev::CData(c)), Some(Ev::End { .. })) => {
                    line(&mut out, depth, &format!("<{raw}><![CDATA[{c}]]></{name}>"));
                    i += 2;
                }
                (Some(Ev::End { .. }), _) => {
                    line(&mut out, depth, &format!("<{raw}></{name}>"));
                    i += 1;
                }
                _ => {
                    line(&mut out, depth, &format!("<{raw}>"));
                    depth += 1;
                }
            },
            Ev::End { name } => {
                depth = depth.saturating_sub(1);
                line(&mut out, depth, &format!("</{name}>"));
            }
            Ev::Text(t) => line(&mut out, depth, t.trim()),
            Ev::Ws(_) => {}
            Ev::Blank => {
                let after_open = matches!(events.get(i.wrapping_sub(1)), Some(Ev::Start { .. }));
                let before_close = matches!(events.get(i + 1), Some(Ev::End { .. }) | None);
                if !after_open && !before_close && !out.is_empty() && !out.ends_with("\n\n") {
                    out.push('\n');
                }
            }
        }
        i += 1;
    }
    if !src.ends_with('\n') {
        while out.ends_with('\n') {
            out.pop();
        }
    }
    Ok(out)
}

/// Flatten into paths such as
/// `configuration/appSettings/add[@key=Env]/@value` and
/// `configuration/system.webServer/aspNetCore/@stdoutLogEnabled`.
pub fn flatten(src: &str) -> Result<Vec<Entry>, Issue> {
    let index = LineIndex::new(src);
    let mut f = Flattener {
        src,
        index: &index,
        stack: Vec::new(),
        out: Vec::new(),
        elements: Vec::new(),
    };
    walk(src, &mut f).map_err(|(offset, message)| {
        let (line, column) = index.position(offset);
        Issue {
            severity: Severity::Error,
            line,
            column,
            range: offset..offset + 1,
            message,
        }
    })?;
    Ok(f.out)
}

struct Frame {
    path: String,
    counts: HashMap<String, usize>,
    has_content: bool,
    line: usize,
}

struct Flattener<'a> {
    src: &'a str,
    index: &'a LineIndex<'a>,
    stack: Vec<Frame>,
    out: Vec<Entry>,
    /// Every element: (path, byte range of its start tag `<…>`).
    elements: Vec<(String, std::ops::Range<usize>)>,
}

/// Byte range of a start tag beginning at `start` (`<` … `>`), honouring
/// quotes so a `>` inside an attribute value does not end it.
fn tag_range(src: &str, start: usize) -> std::ops::Range<usize> {
    let bytes = src.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        match (quote, bytes[i]) {
            (None, b'"' | b'\'') => quote = Some(bytes[i]),
            (Some(q), c) if c == q => quote = None,
            (None, b'>') => return start..i + 1,
            _ => {}
        }
        i += 1;
    }
    start..src.len()
}

/// Byte range of the value of attribute `name` inside the tag at `tag`.
fn attr_value_span(
    src: &str,
    tag: std::ops::Range<usize>,
    name: &str,
) -> Option<std::ops::Range<usize>> {
    let text = &src[tag.clone()];
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(rel) = text[from..].find(name) {
        let at = from + rel;
        from = at + name.len();
        let before_ok = at > 0 && bytes[at - 1].is_ascii_whitespace();
        let rest = text[at + name.len()..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let after_eq = rest[1..].trim_start();
        let q = after_eq.chars().next()?;
        if q != '"' && q != '\'' {
            continue;
        }
        let value_start = text.len() - after_eq.len() + 1;
        let value_end = value_start + text[value_start..].find(q)?;
        return Some(tag.start + value_start..tag.start + value_end);
    }
    None
}

impl Visitor for Flattener<'_> {
    fn open(&mut self, e: &Elem, _empty: bool) {
        let line = self.index.line(e.offset);
        let ident = identity_attr(e);
        let segment = match ident {
            Some((k, v)) => format!("{}[@{k}={v}]", e.name),
            None => {
                let n = match self.stack.last_mut() {
                    Some(parent) => {
                        let c = parent.counts.entry(e.name.clone()).or_insert(0);
                        *c += 1;
                        *c
                    }
                    None => 1,
                };
                if n > 1 {
                    format!("{}[{n}]", e.name)
                } else {
                    e.name.clone()
                }
            }
        };
        let path = match self.stack.last_mut() {
            Some(parent) => {
                parent.has_content = true;
                format!("{}/{segment}", parent.path)
            }
            None => segment,
        };
        let tag = tag_range(self.src, e.offset);
        self.elements.push((path.clone(), tag.clone()));
        let mut has_content = false;
        for (k, v) in &e.attrs {
            if ident.is_some_and(|(ik, _)| ik == k) {
                continue;
            }
            has_content = true;
            // 0..0 marks "not located" (no attribute can start at byte 0).
            let span = attr_value_span(self.src, tag.clone(), k).unwrap_or(0..0);
            self.out.push(Entry {
                path: format!("{path}/@{k}"),
                value: v.clone(),
                line,
                raw: self.src[span.clone()].to_string(),
                span,
            });
        }
        self.stack.push(Frame {
            path,
            counts: HashMap::new(),
            has_content,
            line,
        });
    }

    fn text(&mut self, text: &str, offset: usize) {
        if let Some(frame) = self.stack.last_mut() {
            frame.has_content = true;
            let lead = text.len() - text.trim_start().len();
            let start = offset + lead;
            let span = start..start + text.trim().len();
            self.out.push(Entry {
                path: frame.path.clone(),
                value: quick_xml::escape::unescape(text.trim())
                    .map(|v| v.into_owned())
                    .unwrap_or_else(|_| text.trim().to_string()),
                line: self.index.line(offset),
                raw: text.trim().to_string(),
                span,
            });
        }
    }

    fn close(&mut self) {
        if let Some(frame) = self.stack.pop()
            && !frame.has_content
        {
            self.out.push(Entry {
                path: frame.path,
                value: String::new(),
                line: frame.line,
                raw: String::new(),
                span: 0..0,
            });
        }
    }
}

/// An element's flattened path and the byte range of its start tag.
type ElementTag = (String, std::ops::Range<usize>);

fn escape_attr(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// Line ranges of elements (and comments) spanning several lines.
pub fn fold_ranges(src: &str) -> Vec<(usize, usize)> {
    let index = LineIndex::new(src);
    let mut reader = Reader::from_str(src);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(_)) => stack.push(start),
            Ok(Event::End(_)) => {
                if let Some(s) = stack.pop() {
                    let end = reader.buffer_position() as usize;
                    let (a, b) = (index.line(s), index.line(end.saturating_sub(1)));
                    if b > a {
                        out.push((a, b));
                    }
                }
            }
            Ok(Event::Comment(_)) | Ok(Event::CData(_)) => {
                let end = reader.buffer_position() as usize;
                let (a, b) = (index.line(start), index.line(end.saturating_sub(1)));
                if b > a {
                    out.push((a, b));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// Top-level sections: the root's child element paths, in order.
pub fn sections(src: &str) -> Vec<String> {
    let Ok((_, elements)) = flatten_with_elements(src) else {
        return Vec::new();
    };
    elements
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| p.matches('/').count() == 1)
        .collect()
}

fn flatten_with_elements(src: &str) -> Result<(Vec<Entry>, Vec<ElementTag>), String> {
    let index = LineIndex::new(src);
    let mut f = Flattener {
        src,
        index: &index,
        stack: Vec::new(),
        out: Vec::new(),
        elements: Vec::new(),
    };
    walk(src, &mut f).map_err(|(_, m)| m)?;
    Ok((f.out, f.elements))
}

/// Set the value at a flattened path (`…/add[@key=Env]/@value` or an element's
/// text) to `value` (unescaped). A missing attribute is added to its element;
/// a missing element is an error.
pub fn set_value(src: &str, path: &str, value: &str) -> Result<String, String> {
    let (entries, elements) = flatten_with_elements(src)?;
    // An attribute that exists but is empty (`value=""`) has an empty span
    // at the right place: replace it rather than adding a second attribute.
    let located = |e: &&Entry| {
        if path.contains("/@") {
            e.span != (0..0)
        } else {
            e.span.end > e.span.start
        }
    };
    if let Some(e) = entries.iter().filter(|e| e.path == path).find(located) {
        let new = if path.contains("/@") {
            escape_attr(value)
        } else {
            value.replace('&', "&amp;").replace('<', "&lt;")
        };
        return Ok(format!(
            "{}{}{}",
            &src[..e.span.start],
            new,
            &src[e.span.end..]
        ));
    }
    if let Some((element, attr)) = path.rsplit_once("/@") {
        let Some((_, tag)) = elements.iter().find(|(p, _)| p == element) else {
            return Err(format!(
                "<{element}> does not exist on this side; add it first"
            ));
        };
        // Insert before `/>` or `>`.
        let mut at = tag.end - 1;
        if src[..at].ends_with('/') {
            at -= 1;
        }
        while src[..at].ends_with(char::is_whitespace) {
            at -= 1;
        }
        let insert = format!(" {attr}=\"{}\"", escape_attr(value));
        return Ok(format!("{}{insert}{}", &src[..at], &src[at..]));
    }
    Err(format!(
        "{path}: only attribute values and existing text can be set"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB_CONFIG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <!-- app settings -->
  <appSettings>
    <add key="Env" value="Prod" />
    <add key="Feature" value="on"/>
  </appSettings>
  <system.webServer>
    <handlers>
      <add name="aspNetCore" path="*" verb="*" modules="AspNetCoreModuleV2" resourceType="Unspecified" />
    </handlers>
    <aspNetCore processPath="dotnet" arguments=".\App.dll" stdoutLogEnabled="false" stdoutLogFile=".\logs\stdout" hostingModel="inprocess" />
    <staticContent>
      <mimeMap fileExtension=".json" mimeType="application/json" />
    </staticContent>
    <script><![CDATA[ a < b ]]></script>
    <title>Tom &amp; Jerry</title>
  </system.webServer>
</configuration>
"#;

    #[test]
    fn healthy_web_config() {
        let r = check(WEB_CONFIG);
        assert!(r.issues.is_empty(), "{:?}", r.issues);
    }

    #[test]
    fn mismatched_tag_has_position() {
        let r = check("<configuration>\n  <appSettings>\n  </appSetting>\n</configuration>");
        assert_eq!(r.errors(), 1);
        assert_eq!(r.issues[0].line, 2);
        let r = check("<a>\n<b>\n</a>");
        assert_eq!(r.errors(), 1);
        let r = check("<a>\n  <b>");
        assert_eq!(r.errors(), 1, "{:?}", r.issues);
        assert!(r.issues[0].message.contains("never closed"));
        let r = check("<a/><b/>");
        assert!(r.issues[0].message.contains("root"));
    }

    #[test]
    fn duplicate_entries() {
        let src = "<configuration>\n<appSettings>\n<add key=\"A\" value=\"1\"/>\n<add key=\"a\" value=\"2\"/>\n</appSettings>\n<staticContent>\n<mimeMap fileExtension=\".json\" mimeType=\"x\"/>\n<mimeMap fileExtension=\".json\" mimeType=\"y\"/>\n</staticContent>\n<connectionStrings><clear/><add name=\"D\"/><remove name=\"D\"/><add name=\"D\"/></connectionStrings>\n</configuration>";
        let r = check(src);
        assert_eq!(r.warnings(), 1, "{:?}", r.issues);
        assert_eq!(r.errors(), 1, "{:?}", r.issues);
        assert!(
            r.issues[0].message.contains("first on line 3"),
            "{}",
            r.issues[0].message
        );
        assert!(r.issues[1].message.contains("500.19"));
    }

    #[test]
    fn duplicate_attributes_are_errors() {
        let r = check("<a x=\"1\" x=\"2\"/>");
        assert_eq!(r.errors(), 1);
    }

    #[test]
    fn format_roundtrip_keeps_everything() {
        let ugly = WEB_CONFIG
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("");
        let pretty = format(&ugly, "  ").unwrap();
        assert!(pretty.contains("<!-- app settings -->"));
        assert!(pretty.contains("<![CDATA[ a < b ]]>"));
        assert!(pretty.contains("<title>Tom &amp; Jerry</title>"));
        assert!(
            pretty.contains("    <add key=\"Env\" value=\"Prod\" />")
                || pretty.contains("    <add key=\"Env\" value=\"Prod\"/>")
        );
        assert!(
            pretty
                .starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n  <!--")
        );
        assert_eq!(format(&pretty, "  ").unwrap(), pretty);
        let pv = |src: &str| {
            flatten(src)
                .unwrap()
                .into_iter()
                .map(|e| (e.path, e.value))
                .collect::<Vec<_>>()
        };
        assert_eq!(pv(&pretty), pv(&ugly));
    }

    #[test]
    fn whitespace_only_values_survive_format() {
        let out = format("<a><value> </value><b>x</b> <c/></a>", "  ").unwrap();
        assert_eq!(out, "<a>\n  <value> </value>\n  <b>x</b>\n  <c/>\n</a>");
    }

    #[test]
    fn format_of_formatted_is_stable() {
        let once = format(WEB_CONFIG, "  ").unwrap();
        assert_eq!(once, WEB_CONFIG);
    }

    #[test]
    fn set_value_attributes() {
        let p = "configuration/appSettings/add[@key=Env]/@value";
        let out = set_value(WEB_CONFIG, p, "Staging & QA").unwrap();
        assert!(
            out.contains(r#"<add key="Env" value="Staging &amp; QA" />"#),
            "{out}"
        );
        assert_eq!(
            flatten(&out)
                .unwrap()
                .iter()
                .find(|e| e.path == p)
                .unwrap()
                .value,
            "Staging & QA"
        );
        // Missing attribute gets added to the element.
        let out = set_value(
            WEB_CONFIG,
            "configuration/appSettings/add[@key=Feature]/@note",
            "x",
        )
        .unwrap();
        assert!(
            out.contains(r#"<add key="Feature" value="on" note="x"/>"#),
            "{out}"
        );
        // Text content.
        let out = set_value(WEB_CONFIG, "configuration/system.webServer/title", "A < B").unwrap();
        assert!(out.contains("<title>A &lt; B</title>"));
        assert!(set_value(WEB_CONFIG, "configuration/nope/@x", "1").is_err());
        // An empty attribute is filled in, not duplicated.
        let empty =
            r#"<configuration><appSettings><add key="A" value="" /></appSettings></configuration>"#;
        let out = set_value(empty, "configuration/appSettings/add[@key=A]/@value", "x").unwrap();
        assert_eq!(
            out,
            r#"<configuration><appSettings><add key="A" value="x" /></appSettings></configuration>"#
        );
        assert_eq!(
            sections(WEB_CONFIG),
            [
                "configuration/appSettings",
                "configuration/system.webServer"
            ]
        );
    }

    #[test]
    fn xml_folds() {
        let f = fold_ranges(WEB_CONFIG);
        assert!(f.contains(&(1, 18)), "{f:?}"); // <configuration>
        assert!(f.contains(&(3, 6)), "{f:?}"); // <appSettings>
    }

    #[test]
    fn flatten_paths() {
        let e = flatten(WEB_CONFIG).unwrap();
        let get = |p: &str| e.iter().find(|x| x.path == p).map(|x| x.value.clone());
        assert_eq!(
            get("configuration/appSettings/add[@key=Env]/@value").as_deref(),
            Some("Prod")
        );
        assert_eq!(
            get("configuration/system.webServer/aspNetCore/@stdoutLogFile").as_deref(),
            Some(".\\logs\\stdout")
        );
        assert_eq!(
            get("configuration/system.webServer/title").as_deref(),
            Some("Tom & Jerry")
        );
        assert_eq!(
            get("configuration/system.webServer/script").as_deref(),
            Some("a < b")
        );
        let env = e
            .iter()
            .find(|x| x.path.ends_with("add[@key=Env]/@value"))
            .unwrap();
        assert_eq!(env.line, 4);
    }
}
