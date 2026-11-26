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

use std::ops::Range;

use crate::{Entry, Issue, LineIndex, Related, Report, Severity};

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
pub(crate) struct Elem {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) offset: usize,
}

/// A well-formedness error: what, exactly where, and a second place that
/// explains it.
#[derive(Debug)]
struct XmlError {
    range: Range<usize>,
    message: String,
    related: Option<(Range<usize>, String)>,
}

impl XmlError {
    fn at(offset: usize, message: impl Into<String>) -> Self {
        XmlError {
            range: offset..offset + 1,
            message: message.into(),
            related: None,
        }
    }

    fn into_issue(self, src: &str, index: &LineIndex) -> Issue {
        let (line, column) = index.position(self.range.start);
        let range = self.range.start.min(src.len())..self.range.end.min(src.len());
        Issue {
            severity: Severity::Error,
            line,
            column,
            range,
            message: self.message,
            related: self.related.map(|(r, message)| {
                let (line, column) = index.position(r.start);
                Box::new(Related {
                    line,
                    column,
                    range: r,
                    message,
                })
            }),
            ..Default::default()
        }
    }
}

/// The word (attribute name or unquoted value) at or after `at` in `src`.
fn word_at(src: &str, at: usize) -> Range<usize> {
    let b = src.as_bytes();
    let mut a = at.min(b.len());
    while a < b.len() && matches!(b[a], b' ' | b'\t' | b'\r' | b'\n' | b'=') {
        a += 1;
    }
    let mut e = a;
    while e < b.len() && !matches!(b[e], b' ' | b'\t' | b'\r' | b'\n' | b'=' | b'/' | b'>' | b'"' | b'\'') {
        e += 1;
    }
    a..e
}

/// The attribute name written just before `=` at or before `at`.
fn name_before(src: &str, at: usize) -> Range<usize> {
    let b = src.as_bytes();
    let mut e = at.min(b.len());
    while e > 0 && matches!(b[e - 1], b' ' | b'\t' | b'\r' | b'\n' | b'=') {
        e -= 1;
    }
    let mut a = e;
    while a > 0 && !matches!(b[a - 1], b' ' | b'\t' | b'\r' | b'\n' | b'<' | b'"' | b'\'') {
        a -= 1;
    }
    a..e
}

/// Whether `s` (just after `&`) starts with a valid entity reference.
fn valid_entity(s: &str) -> bool {
    let Some(end) = s.find(';').filter(|&e| e <= 10) else {
        return false;
    };
    let name = &s[..end];
    matches!(name, "amp" | "lt" | "gt" | "quot" | "apos")
        || name
            .strip_prefix("#x")
            .is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()))
        || name
            .strip_prefix('#')
            .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
}

/// The first `&` in `src[range]` that is not a valid entity reference.
fn bare_ampersand(src: &str, range: Range<usize>) -> Option<usize> {
    let part = src.get(range.clone())?;
    part.match_indices('&')
        .find(|(i, _)| !valid_entity(&part[i + 1..]))
        .map(|(i, _)| range.start + i)
}

fn elem(src: &str, e: &BytesStart, offset: usize, tag_end: usize) -> Result<Elem, XmlError> {
    use quick_xml::events::attributes::AttrError;
    let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
    let mut attrs = Vec::new();
    let mut it = e.attributes();
    it.with_checks(true);
    for a in it {
        let a = a.map_err(|err| {
            // quick-xml counts from the tag's name (just after `<`).
            let abs = |p: usize| offset + 1 + p;
            match err {
                AttrError::UnquotedValue(p) => {
                    let value = word_at(src, abs(p));
                    let key = name_before(src, value.start);
                    XmlError {
                        message: format!(
                            "The value of `{}` needs quotes: write {}=\"{}\"",
                            &src[key.clone()],
                            &src[key.clone()],
                            &src[value.clone()]
                        ),
                        range: key.start..value.end,
                        related: None,
                    }
                }
                AttrError::ExpectedEq(p) => {
                    let w = word_at(src, abs(p));
                    let w = if w.is_empty() { name_before(src, abs(p)) } else { w };
                    XmlError {
                        message: format!(
                            "Attribute `{}` has no value: write {}=\"…\"",
                            &src[w.clone()],
                            &src[w.clone()]
                        ),
                        range: w,
                        related: None,
                    }
                }
                AttrError::ExpectedValue(p) => {
                    let key = name_before(src, abs(p));
                    XmlError {
                        message: format!("Attribute `{}` is missing its value after `=`", &src[key.clone()]),
                        range: key,
                        related: None,
                    }
                }
                AttrError::ExpectedQuote(p, q) => {
                    let key = name_before(src, abs(p));
                    XmlError {
                        message: format!(
                            "The value of `{}` is missing its closing `{}`",
                            &src[key.clone()],
                            q as char
                        ),
                        range: key.start..(abs(p) + 1).min(src.len()),
                        related: None,
                    }
                }
                AttrError::Duplicated(p, prev) => {
                    let w = word_at(src, abs(p));
                    XmlError {
                        message: format!("Attribute `{}` appears twice in <{name}>", &src[w.clone()]),
                        range: w,
                        related: Some((word_at(src, abs(prev)), "first here".into())),
                    }
                }
            }
        })?;
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        let value = match a.unescape_value() {
            Ok(v) => v.into_owned(),
            Err(_) => {
                let at = bare_ampersand(src, offset..tag_end).unwrap_or(offset);
                return Err(XmlError::at(
                    at,
                    format!(
                        "Unescaped `&` in the `{key}` value: write `&amp;`. IIS (HTTP 500.19) and .NET reject the file as it is"
                    ),
                ));
            }
        };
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
pub(crate) trait Visitor {
    fn open(&mut self, _e: &Elem, _empty: bool) {}
    /// `end`: the byte just past the element (its end tag, or `/>`).
    fn close(&mut self, _end: usize) {}
    fn text(&mut self, _text: &str, _offset: usize) {}
}

struct NoVisitor;
impl Visitor for NoVisitor {}

/// Walk a well-formed document with `visitor` (attribute values unescaped,
/// text raw). False when it is not well-formed.
pub(crate) fn visit(src: &str, visitor: &mut dyn Visitor) -> bool {
    walk(src, visitor).is_ok()
}

/// Walk the document, collecting events. Returns the first well-formedness
/// error as `(offset, message)`.
fn walk(src: &str, visitor: &mut dyn Visitor) -> Result<Vec<Ev>, XmlError> {
    let mut reader = Reader::from_str(src);
    {
        let cfg = reader.config_mut();
        cfg.trim_text(false);
        // End tags are matched here, to say which element was left open.
        cfg.check_end_names = false;
        cfg.check_comments = true;
    }
    let mut events = Vec::new();
    // Open elements: name and the range of the start tag.
    let mut stack: Vec<(String, Range<usize>)> = Vec::new();
    let index = LineIndex::new(src);
    let line_of = |offset: usize| index.line(offset) + 1;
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
                let at = (reader.error_position() as usize).min(src.len());
                return Err(read_error(src, at, &err, stack.last()));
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
                    let at = offset + (raw.len() - raw.trim_start().len());
                    return Err(XmlError {
                        range: at..at + raw.trim().len().min(80),
                        message: "Text outside the root element".into(),
                        related: None,
                    });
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
                let tag_end = reader.buffer_position() as usize;
                let el = elem(src, &e, offset, tag_end)?;
                if stack.is_empty() {
                    roots += 1;
                    if roots > 1 {
                        return Err(XmlError {
                            range: offset..tag_end,
                            message: format!(
                                "Second root element <{}>: an XML document has exactly one root",
                                el.name
                            ),
                            related: None,
                        });
                    }
                }
                visitor.open(&el, false);
                stack.push((el.name.clone(), offset..tag_end));
                events.push(Ev::Start {
                    raw: s(&e),
                    name: el.name,
                });
            }
            Event::Empty(e) => {
                let tag_end = reader.buffer_position() as usize;
                let el = elem(src, &e, offset, tag_end)?;
                if stack.is_empty() {
                    roots += 1;
                    if roots > 1 {
                        return Err(XmlError {
                            range: offset..tag_end,
                            message: format!(
                                "Second root element <{}>: an XML document has exactly one root",
                                el.name
                            ),
                            related: None,
                        });
                    }
                }
                visitor.open(&el, true);
                visitor.close(tag_end);
                events.push(Ev::Empty { raw: s(&e) });
            }
            Event::End(e) => {
                let name = s(e.name().as_ref());
                let end_tag = offset..reader.buffer_position() as usize;
                match stack.last() {
                    Some((top, _)) if *top == name => {}
                    Some((top, top_range)) => {
                        // `</appSettings>` while `<add>` is open: that `<add>` was
                        // never closed. Otherwise the end tag is misspelled.
                        return Err(match stack.iter().rposition(|(n, _)| *n == name) {
                            Some(k) => {
                                let (open, open_range) = &stack[k + 1];
                                XmlError {
                                    range: open_range.clone(),
                                    message: format!(
                                        "<{open}> (line {}) is never closed: end it with `/>` or add `</{open}>` before `</{name}>` on line {}",
                                        line_of(open_range.start),
                                        line_of(end_tag.start)
                                    ),
                                    related: Some((end_tag, format!("`</{name}>` is reached here"))),
                                }
                            }
                            None => XmlError {
                                range: end_tag.clone(),
                                message: format!(
                                    "`</{name}>` does not match `<{top}>` (line {}): the names must be the same",
                                    line_of(top_range.start)
                                ),
                                related: Some((top_range.clone(), format!("`<{top}>` is opened here"))),
                            },
                        });
                    }
                    None => {
                        return Err(XmlError {
                            range: end_tag,
                            message: format!("`</{name}>` has no matching `<{name}>`"),
                            related: None,
                        });
                    }
                }
                stack.pop();
                visitor.close(reader.buffer_position() as usize);
                events.push(Ev::End { name });
            }
        }
    }
    if let Some((name, range)) = stack.last() {
        return Err(XmlError {
            range: range.clone(),
            message: format!(
                "<{name}> (line {}) is never closed: add `</{name}>`",
                line_of(range.start)
            ),
            related: Some((src.len()..src.len(), "the file ends here".into())),
        });
    }
    if roots == 0 {
        return Err(XmlError::at(0, "No root element"));
    }
    Ok(events)
}

/// quick-xml's read errors in plain words, at the exact spot.
fn read_error(
    src: &str,
    at: usize,
    err: &quick_xml::Error,
    open: Option<&(String, Range<usize>)>,
) -> XmlError {
    use quick_xml::errors::{Error, IllFormedError, SyntaxError};
    let message = match err {
        Error::Escape(_) | Error::IllFormed(IllFormedError::UnclosedReference) => {
            let at = bare_ampersand(src, at.saturating_sub(64)..(at + 64).min(src.len())).unwrap_or(at);
            return XmlError::at(
                at,
                "Unescaped `&` in text: write `&amp;`. IIS (HTTP 500.19) and .NET reject the file as it is",
            );
        }
        Error::Syntax(SyntaxError::UnclosedTag) => "This tag is never finished: it needs a closing `>`".into(),
        Error::Syntax(SyntaxError::UnclosedComment) => "This comment is never closed: it needs `-->`".into(),
        Error::Syntax(SyntaxError::UnclosedCData) => "This CDATA section is never closed: it needs `]]>`".into(),
        Error::Syntax(SyntaxError::UnclosedDoctype) => "The DOCTYPE is never closed: it needs `>`".into(),
        Error::Syntax(SyntaxError::UnclosedPIOrXmlDecl) => {
            "This `<?` declaration is never closed: it needs `?>`".into()
        }
        Error::IllFormed(IllFormedError::DoubleHyphenInComment) => "`--` is not allowed inside a comment".into(),
        other => {
            let text = other.to_string();
            let text = text.strip_prefix("ill-formed document: ").unwrap_or(&text);
            let mut c = text.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => text.to_string(),
            }
        }
    };
    let mut e = XmlError::at(at, message);
    if let Some((name, range)) = open {
        e.related = Some((range.clone(), format!("inside `<{name}>`")));
    }
    e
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
    let mut issues: Vec<Issue> = match walk(src, &mut lints) {
        Ok(_) => lints
            .inner
            .issues
            .into_iter()
            .map(|(severity, offset, message)| {
                let (line, column) = index.position(offset);
                Issue {
                    severity,
                    line,
                    column,
                    // The whole start tag the lint is about.
                    range: tag_range(src, offset),
                    message,
                    ..Default::default()
                }
            })
            .collect(),
        Err(e) => vec![e.into_issue(src, &index)],
    };
    let offsets: Vec<usize> = issues.iter().map(|i| i.range.start).collect();
    for (issue, path) in issues.iter_mut().zip(element_paths(src, &offsets)) {
        issue.path = path;
    }
    Report { issues }
}

/// For each offset, the elements around it, written like the Keys panel's
/// paths: `configuration/appSettings/add[@key=Env]`. One lenient pass.
fn element_paths(src: &str, offsets: &[usize]) -> Vec<Option<String>> {
    let mut order: Vec<usize> = (0..offsets.len()).collect();
    order.sort_by_key(|&i| offsets[i]);
    let mut out = vec![None; offsets.len()];
    let mut next = 0;
    let mut reader = Reader::from_str(src);
    reader.config_mut().check_end_names = false;
    let mut stack: Vec<String> = Vec::new();
    let label = |e: &BytesStart| {
        let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
        let id = e.attributes().flatten().find_map(|a| {
            let k = String::from_utf8_lossy(a.key.as_ref()).into_owned();
            ["key", "name", "path", "fileExtension", "id"]
                .contains(&k.as_str())
                .then(|| format!("[@{k}={}]", String::from_utf8_lossy(&a.value)))
        });
        name + &id.unwrap_or_default()
    };
    loop {
        let start = reader.buffer_position() as usize;
        while next < order.len() && offsets[order[next]] <= start {
            out[order[next]] = (!stack.is_empty()).then(|| stack.join("/"));
            next += 1;
        }
        if next >= order.len() {
            break;
        }
        match reader.read_event() {
            Ok(Event::Start(e)) => stack.push(label(&e)),
            Ok(Event::End(_)) => {
                stack.pop();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    // At or after an error, or the end: the elements still open.
    while next < order.len() {
        out[order[next]] = (!stack.is_empty()).then(|| stack.join("/"));
        next += 1;
    }
    out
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
    fn close(&mut self, _end: usize) {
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
    let events = walk(src, &mut NoVisitor).map_err(|e| e.into_issue(src, &LineIndex::new(src)))?;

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
        spans: Vec::new(),
    };
    walk(src, &mut f).map_err(|e| e.into_issue(src, &index))?;
    Ok(f.out)
}

struct Frame {
    path: String,
    /// Index of this element in `Flattener::elements`.
    element: usize,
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
    /// Every element's whole byte range, from `<` to the end of its end tag,
    /// in the same order as `elements`.
    spans: Vec<std::ops::Range<usize>>,
}

/// Byte range of a start tag beginning at `start` (`<` … `>`), honouring
/// quotes so a `>` inside an attribute value does not end it.
pub(crate) fn tag_range(src: &str, start: usize) -> std::ops::Range<usize> {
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
pub(crate) fn attr_value_span(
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
        let element = self.elements.len();
        self.elements.push((path.clone(), tag.clone()));
        self.spans.push(tag.clone());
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
            element,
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

    fn close(&mut self, end: usize) {
        let Some(frame) = self.stack.pop() else {
            return;
        };
        self.spans[frame.element].end = end;
        if !frame.has_content {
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

/// Every element's path and whole byte range (`<tag …>` to the end of its end
/// tag, or `<tag …/>`), in document order.
pub(crate) fn element_spans(src: &str) -> Option<Vec<(String, std::ops::Range<usize>)>> {
    let index = LineIndex::new(src);
    let mut f = Flattener {
        src,
        index: &index,
        stack: Vec::new(),
        out: Vec::new(),
        elements: Vec::new(),
        spans: Vec::new(),
    };
    walk(src, &mut f).ok()?;
    Some(f.elements.into_iter().map(|(p, _)| p).zip(f.spans).collect())
}

/// Byte range of the whole element at `path` (a section such as
/// `configuration/system.webServer`, or deeper), compared without regard to
/// case.
pub fn element_span(src: &str, path: &str) -> Option<std::ops::Range<usize>> {
    element_spans(src)?
        .into_iter()
        .find(|(p, _)| p.eq_ignore_ascii_case(path))
        .map(|(_, r)| r)
}

/// The innermost element holding all of `range` (a selection, or a caret when
/// empty): its path and whole byte range.
pub fn element_at(
    src: &str,
    range: std::ops::Range<usize>,
) -> Option<(String, std::ops::Range<usize>)> {
    // Elements come in document order, so the last one that contains the
    // range is the innermost.
    element_spans(src)?
        .into_iter()
        .rfind(|(_, r)| r.start <= range.start && range.end <= r.end && range.start < r.end)
}

fn flatten_with_elements(src: &str) -> Result<(Vec<Entry>, Vec<ElementTag>), String> {
    let index = LineIndex::new(src);
    let mut f = Flattener {
        src,
        index: &index,
        stack: Vec::new(),
        out: Vec::new(),
        elements: Vec::new(),
        spans: Vec::new(),
    };
    walk(src, &mut f).map_err(|e| e.message)?;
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

    #[test]
    fn element_at_finds_the_element_around_a_selection() {
        let src = "<configuration>\n  <appSettings>\n    <add key=\"A\" value=\"1\" />\n  </appSettings>\n  <system.webServer>\n    <handlers><clear /></handlers>\n  </system.webServer>\n</configuration>\n";
        let at = |needle: &str| src.find(needle).unwrap();
        let (path, r) = super::element_at(src, at("key")..at("key")).unwrap();
        assert_eq!(path, "configuration/appSettings/add[@key=A]");
        assert_eq!(&src[r], "<add key=\"A\" value=\"1\" />");
        let (path, r) = super::element_at(src, at("<handlers>")..at("</system")).unwrap();
        assert_eq!(path, "configuration/system.webServer");
        assert!(src[r.clone()].starts_with("<system.webServer>") && src[r].ends_with("</system.webServer>"));
        assert_eq!(
            super::element_span(src, "Configuration/System.WebServer/Handlers").map(|r| &src[r]),
            Some("<handlers><clear /></handlers>")
        );
        assert_eq!(super::element_span(src, "configuration/nope"), None);
    }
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

    fn first(src: &str) -> Issue {
        check(src).issues.into_iter().next().expect("an issue")
    }

    #[test]
    fn misspelled_end_tag_points_at_both_tags() {
        let src = "<configuration>\n  <system.webServer>\n    <handlers>\n      <add name=\"x\" />\n    </handler>\n  </system.webServer>\n</configuration>\n";
        let i = first(src);
        assert_eq!(&src[i.range.clone()], "</handler>");
        assert!(i.message.contains("`<handlers>` (line 3)"), "{}", i.message);
        assert_eq!(i.path.as_deref(), Some("configuration/system.webServer/handlers"));
        let r = i.related.unwrap();
        assert_eq!(&src[r.range.clone()], "<handlers>");
    }

    #[test]
    fn unclosed_element_is_the_one_blamed() {
        let src = "<configuration>\n  <appSettings>\n    <add key=\"A\" value=\"1\">\n  </appSettings>\n</configuration>\n";
        let i = first(src);
        assert_eq!(&src[i.range.clone()], "<add key=\"A\" value=\"1\">");
        assert!(i.message.starts_with("<add> (line 3) is never closed"), "{}", i.message);
        assert_eq!(&src[i.related.unwrap().range], "</appSettings>");
        let src = "<configuration>\n  <appSettings>\n";
        let i = first(src);
        assert_eq!(&src[i.range.clone()], "<appSettings>");
        assert_eq!(i.related.unwrap().message, "the file ends here");
    }

    #[test]
    fn attribute_mistakes_are_pinpointed() {
        let src = "<configuration>\n  <appSettings>\n    <add key=\"A\" value=1 />\n  </appSettings>\n</configuration>\n";
        let i = first(src);
        assert_eq!(&src[i.range.clone()], "value=1");
        assert_eq!(i.message, "The value of `value` needs quotes: write value=\"1\"");
        let src = "<c><add key=\"A\" key=\"B\" /></c>";
        let i = first(src);
        assert!(i.message.contains("`key` appears twice"), "{}", i.message);
        assert!(i.related.is_some());
    }

    #[test]
    fn unescaped_ampersand_is_an_error_at_the_ampersand() {
        let src = "<configuration>\n  <connectionStrings>\n    <add name=\"M\" connectionString=\"a=1&b=2\" />\n  </connectionStrings>\n</configuration>\n";
        let i = first(src);
        assert_eq!(i.severity, Severity::Error);
        assert_eq!(&src[i.range.clone()], "&");
        assert!(i.message.contains("`connectionString`"), "{}", i.message);
        assert_eq!(i.path.as_deref(), Some("configuration/connectionStrings"));
        // Escaped is fine.
        assert!(check("<c><add v=\"a=1&amp;b=2&#38;c&#x26;\" /></c>").issues.is_empty());
    }

    #[test]
    fn lint_warnings_cover_the_whole_tag_with_a_path() {
        let src = "<configuration>\n  <appSettings>\n    <add key=\"A\" value=\"1\" />\n    <add key=\"a\" value=\"2\" />\n  </appSettings>\n</configuration>\n";
        let i = first(src);
        assert_eq!(&src[i.range.clone()], "<add key=\"a\" value=\"2\" />");
        assert_eq!(i.path.as_deref(), Some("configuration/appSettings"));
    }
}

