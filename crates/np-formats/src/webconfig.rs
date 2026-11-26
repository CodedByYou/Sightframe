//! web.config edits for nested IIS applications.
//!
//! A sub-application inherits its parent's web.config. That is how a child
//! picks up the parent's ASP.NET Core handler, modules or custom headers, and
//! how adding the same entry in both ends in "500.19 Cannot add duplicate
//! collection entry". The usual cure is to keep the parent's sections to the
//! parent:
//!
//! ```xml
//! <location path="." inheritInChildApplications="false">
//!   <system.webServer>…</system.webServer>
//! </location>
//! ```
//!
//! `dotnet publish` writes its web.config that way already. These functions
//! find out whether a file needs it and wrap the sections, changing nothing
//! else (indentation and line endings kept).

use quick_xml::Reader;
use quick_xml::events::Event;

/// The sections that are wrapped: the ones a child application most often
/// must not inherit (handlers, modules, headers; system.web's modules and
/// compilation settings).
pub const SECTIONS: [&str; 2] = ["system.webServer", "system.web"];

/// Where a web.config stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inheritance {
    /// Sections children would inherit (names, in file order).
    Inherited(Vec<String>),
    /// Nothing for children to inherit (every such section is excluded, or
    /// there is none).
    Excluded,
}

/// A top-level section of `<configuration>`: name and byte range.
struct Section {
    name: String,
    start: usize,
    end: usize,
}

/// Direct children of `<configuration>` named in `SECTIONS`, outside any
/// `<location>`, and whether a `<location path="." inheritInChildApplications="false">`
/// already exists.
fn top_sections(src: &str) -> Result<Vec<Section>, String> {
    let mut reader = Reader::from_str(src);
    reader.config_mut().check_end_names = true;
    let mut depth = 0usize;
    let mut out = Vec::new();
    // The section being read: name, start, depth it opened at.
    let mut open: Option<(String, usize, usize)> = None;
    let mut in_config = false;
    loop {
        let before = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|e| format!("web.config does not parse: {e}"))?;
        match event {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                depth += 1;
                if depth == 1 {
                    in_config = name == "configuration";
                } else if depth == 2 && in_config && open.is_none() && SECTIONS.contains(&name.as_str()) {
                    open = Some((name, before, depth));
                }
            }
            Event::Empty(e) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if depth == 1 && in_config && SECTIONS.contains(&name.as_str()) {
                    out.push(Section { name, start: before, end: reader.buffer_position() as usize });
                }
            }
            Event::End(_) => {
                if let Some((name, start, d)) = &open
                    && *d == depth
                {
                    out.push(Section { name: name.clone(), start: *start, end: reader.buffer_position() as usize });
                    open = None;
                }
                depth = depth.saturating_sub(1);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 {
        return Err("web.config does not parse: an element is not closed".into());
    }
    Ok(out)
}

/// Whether child applications inherit sections of this web.config.
pub fn inheritance(src: &str) -> Result<Inheritance, String> {
    let sections = top_sections(src)?;
    if sections.is_empty() {
        Ok(Inheritance::Excluded)
    } else {
        Ok(Inheritance::Inherited(sections.into_iter().map(|s| s.name).collect()))
    }
}

/// Wrap each inherited section in `<location path="." inheritInChildApplications="false">`.
/// `None` when there is nothing to do.
pub fn exclude_from_children(src: &str) -> Result<Option<String>, String> {
    let sections = top_sections(src)?;
    if sections.is_empty() {
        return Ok(None);
    }
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let unit = indent_unit(src);
    let mut out = src.to_string();
    // From the end, so earlier ranges stay valid.
    for s in sections.iter().rev() {
        let line_start = src[..s.start].rfind('\n').map_or(0, |i| i + 1);
        let indent: String = src[line_start..s.start].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        // Only re-indent when the section starts its own line.
        let own_line = src[line_start..s.start].trim().is_empty();
        let body = &src[s.start..s.end];
        let body = if own_line {
            body.split(nl)
                .enumerate()
                .map(|(i, l)| if i == 0 || l.trim().is_empty() { l.to_string() } else { format!("{unit}{l}") })
                .collect::<Vec<_>>()
                .join(nl)
        } else {
            body.to_string()
        };
        let wrapped = if own_line {
            format!(
                "<location path=\".\" inheritInChildApplications=\"false\">{nl}{indent}{unit}{body}{nl}{indent}</location>"
            )
        } else {
            format!("<location path=\".\" inheritInChildApplications=\"false\">{body}</location>")
        };
        out.replace_range(s.start..s.end, &wrapped);
    }
    Ok(Some(out))
}

/// The file's indentation step: the smallest leading run of spaces (or a
/// tab) on an indented line; two spaces when there is none.
fn indent_unit(src: &str) -> String {
    if src.lines().any(|l| l.starts_with('\t')) {
        return "\t".into();
    }
    src.lines()
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .filter(|n| *n > 0 && *n < 9)
        .min()
        .map_or("  ".into(), |n| " ".repeat(n))
}

/// PUT and DELETE in a web.config with IIS's WebDAV Publishing feature
/// installed: its module answers those requests first, so a Web API's PUT
/// and DELETE fail with 405 Method Not Allowed. The cure is to take WebDAV
/// out for the site:
///
/// ```xml
/// <system.webServer>
///   <modules><remove name="WebDAVModule" /></modules>
///   <handlers><remove name="WebDAV" /></handlers>
/// </system.webServer>
/// ```
///
/// `installed`: whether WebDAV is installed on this machine (`None`: no IIS
/// here to ask, so the warning says "if the server has it"). One issue at
/// the first `verb` that allows PUT or DELETE, unless WebDAV is removed.
pub fn webdav_issue(src: &str, installed: Option<bool>) -> Option<crate::Issue> {
    if installed == Some(false) {
        return None;
    }
    let mut reader = Reader::from_str(src);
    let mut stack: Vec<String> = Vec::new();
    let mut verb_at: Option<(usize, usize, String)> = None;
    let (mut no_module, mut no_handler) = (false, false);
    loop {
        let before = reader.buffer_position() as usize;
        let event = match reader.read_event() {
            Ok(e) => e,
            Err(_) => return None, // a broken file has its own errors
        };
        let (e, empty) = match &event {
            Event::Start(e) => (e.clone(), false),
            Event::Empty(e) => (e.clone(), true),
            Event::End(_) => {
                stack.pop();
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
        let parent = stack.last().map(String::as_str).unwrap_or("");
        let attr = |key: &str| {
            e.attributes().flatten().find(|a| a.key.as_ref().eq_ignore_ascii_case(key.as_bytes())).map(|a| {
                a.unescape_value().map(|v| v.into_owned()).unwrap_or_default()
            })
        };
        if name == "remove" {
            match (parent, attr("name").unwrap_or_default().as_str()) {
                ("modules", n) if n.eq_ignore_ascii_case("WebDAVModule") => no_module = true,
                ("handlers", n) if n.eq_ignore_ascii_case("WebDAV") => no_handler = true,
                _ => {}
            }
        }
        if verb_at.is_none()
            && let Some(verbs) = attr("verb")
            && let Some(v) = verbs.split(',').map(str::trim).find(|v| v.eq_ignore_ascii_case("PUT") || v.eq_ignore_ascii_case("DELETE"))
        {
            verb_at = Some((before, reader.buffer_position() as usize, v.to_uppercase()));
        }
        if !empty {
            stack.push(name);
        }
    }
    let (start, end, verb) = verb_at?;
    if no_module && no_handler {
        return None;
    }
    let missing = match (no_module, no_handler) {
        (false, false) => "<modules><remove name=\"WebDAVModule\" /></modules> and <handlers><remove name=\"WebDAV\" /></handlers>",
        (true, false) => "<handlers><remove name=\"WebDAV\" /></handlers> (the module is already removed)",
        _ => "<modules><remove name=\"WebDAVModule\" /></modules> (the handler is already removed)",
    };
    let message = match installed {
        Some(true) => format!(
            "{verb} is allowed here, but IIS's WebDAV Publishing is installed on this server: its module answers PUT and DELETE before the application does, so they fail with 405 Method Not Allowed. Take WebDAV out for this site: add {missing} inside <system.webServer>. (If the site then shows 500.19 \"This configuration section cannot be used at this path\", the server locks <handlers> or <modules>: unlock them in IIS Manager under Feature Delegation, or uninstall WebDAV Publishing.)"
        ),
        _ => format!(
            "{verb} is allowed here. If the server has IIS's WebDAV Publishing installed, its module answers PUT and DELETE before the application does and they fail with 405 Method Not Allowed. To be safe, add {missing} inside <system.webServer>. (A 500.19 \"cannot be used at this path\" afterwards means the server locks <handlers> or <modules>: unlock them under Feature Delegation in IIS Manager.)"
        ),
    };
    let (line, column) = crate::LineIndex::new(src).position(start);
    let issue = crate::Issue {
        severity: crate::Severity::Warning,
        line,
        column,
        range: start..end,
        message,
        path: None,
        related: None,
        fix: None,
    };
    // The fix: the missing <remove> lines, first in <modules> / <handlers>
    // of the same <system.webServer> (made when missing).
    let modules: Vec<String> = (!no_module).then(|| "<remove name=\"WebDAVModule\" />".to_string()).into_iter().collect();
    let handlers: Vec<String> = (!no_handler).then(|| "<remove name=\"WebDAV\" />".to_string()).into_iter().collect();
    let edits = elements(src).and_then(|els| add_to_web_server(src, &els, start, &modules, &handlers)).unwrap_or_default();
    let label = match (no_module, no_handler) {
        (false, false) => "Take WebDAV out: add <remove name=\"WebDAVModule\" /> to <modules> and <remove name=\"WebDAV\" /> to <handlers>",
        (true, false) => "Add <remove name=\"WebDAV\" /> to <handlers>",
        _ => "Add <remove name=\"WebDAVModule\" /> to <modules>",
    };
    Some(with_fix(issue, label.into(), edits))
}

/// An element of a web.config: name, enclosing element names (outermost
/// first), attributes and where it is.
pub(crate) struct Elem {
    pub(crate) name: String,
    pub(crate) parents: Vec<String>,
    pub(crate) attrs: Vec<(String, String)>,
    /// The start tag (or the whole `<x … />`).
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// `<x … />`.
    pub(crate) self_closing: bool,
    /// Where the content ends: the start of `</x>` (`end` when self-closing).
    pub(crate) content_end: usize,
}

impl Elem {
    pub(crate) fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.as_str())
    }
    pub(crate) fn parent(&self) -> &str {
        self.parents.last().map(String::as_str).unwrap_or("")
    }
}

/// Every element, in file order; `None` when the file does not parse (it
/// has its own errors then).
pub(crate) fn elements(src: &str) -> Option<Vec<Elem>> {
    let mut reader = Reader::from_str(src);
    let mut stack: Vec<String> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut out: Vec<Elem> = Vec::new();
    loop {
        let before = reader.buffer_position() as usize;
        let (e, empty) = match reader.read_event().ok()? {
            Event::Start(e) => (e.into_owned(), false),
            Event::Empty(e) => (e.into_owned(), true),
            Event::End(_) => {
                stack.pop();
                if let Some(i) = open.pop() {
                    out[i].content_end = before;
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
        let attrs = e
            .attributes()
            .flatten()
            .map(|a| {
                (
                    String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                    a.unescape_value().map(|v| v.into_owned()).unwrap_or_default(),
                )
            })
            .collect();
        let end = reader.buffer_position() as usize;
        out.push(Elem { name: name.clone(), parents: stack.clone(), attrs, start: before, end, self_closing: empty, content_end: end });
        if !empty {
            stack.push(name);
            open.push(out.len() - 1);
        }
    }
    Some(out)
}

fn verbs_of(list: &str) -> Vec<String> {
    list.split(',').map(|v| v.trim().to_uppercase()).filter(|v| !v.is_empty()).collect()
}

fn warning(src: &str, at: std::ops::Range<usize>, message: String, severity: crate::Severity) -> crate::Issue {
    let (line, column) = crate::LineIndex::new(src).position(at.start);
    crate::Issue { severity, line, column, range: at, message, path: None, related: None, fix: None }
}

/// How lines are written in `src`: the newline and one indentation step.
pub(crate) fn style(src: &str) -> (&'static str, String) {
    (if src.contains("\r\n") { "\r\n" } else { "\n" }, indent_unit(src))
}

/// The leading whitespace of the line `pos` is on.
pub(crate) fn line_indent(src: &str, pos: usize) -> String {
    let start = src[..pos].rfind('\n').map_or(0, |i| i + 1);
    src[start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

/// Insert `lines` (one or more, already relative to the child's indent) as
/// the first children of `el`: right after its start tag, so a `<remove>`
/// comes before any `<add>` of the same name. A self-closing `<el … />` is
/// opened up.
pub(crate) fn insert_first(src: &str, el: &Elem, lines: &[String]) -> crate::Edit {
    let (nl, unit) = style(src);
    let indent = line_indent(src, el.start);
    let child = format!("{indent}{unit}");
    let body: String = lines.iter().map(|l| format!("{nl}{child}{}", l.replace('\n', &format!("{nl}{child}")))).collect();
    if el.self_closing {
        let tag = &src[el.start..el.end];
        let open = tag.trim_end_matches('>').trim_end_matches('/').trim_end();
        crate::Edit { range: el.start..el.end, text: format!("{open}>{body}{nl}{indent}</{}>", el.name) }
    } else {
        // Content on the same line as the start tag (`<handlers><add …/>`)
        // stays valid either way.
        crate::Edit { range: el.end..el.end, text: body }
    }
}

/// The `<system.webServer>` that holds `pos` (inside a `<location>` too).
pub(crate) fn web_server_at(els: &[Elem], pos: usize) -> Option<&Elem> {
    els.iter()
        .filter(|e| e.name == "system.webServer" && e.start <= pos && pos <= e.content_end)
        .max_by_key(|e| e.start)
        .or_else(|| els.iter().find(|e| e.name == "system.webServer"))
}

/// A direct child `name` of `parent`.
pub(crate) fn child<'a>(els: &'a [Elem], parent: &Elem, name: &str) -> Option<&'a Elem> {
    els.iter().find(|e| {
        e.name == name && e.start > parent.start && e.start < parent.content_end && e.parents.len() == parent.parents.len() + 1
    })
}

/// Lines to add in `<modules>` and `<handlers>` of the `<system.webServer>`
/// at `pos`, creating either when missing; as edits that never overlap.
fn add_to_web_server(src: &str, els: &[Elem], pos: usize, modules: &[String], handlers: &[String]) -> Option<Vec<crate::Edit>> {
    let ws = web_server_at(els, pos)?;
    let mut new_sections = Vec::new();
    let mut edits = Vec::new();
    for (name, lines) in [("modules", modules), ("handlers", handlers)] {
        if lines.is_empty() {
            continue;
        }
        match child(els, ws, name) {
            Some(el) => edits.push(insert_first(src, el, lines)),
            None => {
                let (_, unit) = style(src);
                let inner: Vec<String> = lines.iter().map(|l| format!("{unit}{l}")).collect();
                new_sections.push(format!("<{name}>\n{}\n</{name}>", inner.join("\n")));
            }
        }
    }
    if !new_sections.is_empty() {
        edits.push(insert_first(src, ws, &new_sections));
    }
    Some(edits)
}

/// The byte range of attribute `key`'s value inside `el`'s start tag.
pub(crate) fn attr_value_range(src: &str, el: &Elem, key: &str) -> Option<std::ops::Range<usize>> {
    let tag = &src[el.start..el.end];
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(&format!("{}=", key.to_ascii_lowercase())) {
        let at = from + i;
        // A whole attribute name, not the end of a longer one.
        if at > 0 && !tag[..at].ends_with(char::is_whitespace) {
            from = at + 1;
            continue;
        }
        let q = at + key.len() + 1;
        let quote = tag[q..].chars().next()?;
        let close = tag[q + 1..].find(quote)? + q + 1;
        return Some(el.start + q + 1..el.start + close);
    }
    None
}

fn with_fix(mut issue: crate::Issue, label: String, edits: Vec<crate::Edit>) -> crate::Issue {
    if !edits.is_empty() {
        issue.fix = Some(Box::new(crate::Fix { label, edits }));
    }
    issue
}

/// Does this web.config take WebDAV out (both the module and the handler)?
pub fn webdav_removed(src: &str) -> bool {
    let Some(els) = elements(src) else { return false };
    let removes = |parent: &str, name: &str| {
        els.iter().any(|e| {
            e.name == "remove" && e.parent() == parent && e.attr("name").is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
    };
    removes("modules", "WebDAVModule") && removes("handlers", "WebDAV")
}

/// Other reasons PUT and DELETE fail although WebDAV is out of the way, for
/// a web.config that means to accept them (lists them somewhere, or takes
/// WebDAV out):
///
/// - an `ExtensionlessUrlHandler` (classic ASP.NET's route to the
///   application) whose `verb` list leaves them out: 405 from IIS;
/// - classic ASP.NET relying on the server's default of that handler, which
///   allows GET, HEAD, POST and DEBUG only;
/// - request filtering that does not allow them: 404.6.
pub fn verb_issues(src: &str) -> Vec<crate::Issue> {
    use crate::Severity::{Info, Warning};
    let Some(els) = elements(src) else { return Vec::new() };
    let mut wanted: Vec<&str> = Vec::new();
    for e in &els {
        if let Some(v) = e.attr("verb")
            && e.attr("allowed").is_none_or(|a| a.eq_ignore_ascii_case("true"))
        {
            for verb in verbs_of(v) {
                for w in ["PUT", "DELETE"] {
                    if verb == w && !wanted.contains(&w) {
                        wanted.push(w);
                    }
                }
            }
        }
    }
    if webdav_removed(src) {
        for w in ["PUT", "DELETE"] {
            if !wanted.contains(&w) {
                wanted.push(w);
            }
        }
    }
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let aspnet_core = els.iter().any(|e| {
        e.name == "add" && e.parent() == "handlers" && e.attr("modules").is_some_and(|m| m.starts_with("AspNetCoreModule"))
    });

    // Handlers that route to classic ASP.NET.
    let mut extensionless = false;
    for e in els.iter().filter(|e| e.name == "add" && e.parent() == "handlers") {
        let Some(name) = e.attr("name").filter(|n| n.to_lowercase().starts_with("extensionlessurlhandler")) else {
            continue;
        };
        extensionless = true;
        let verbs = e.attr("verb").map(verbs_of).unwrap_or_default();
        if verbs.iter().any(|v| v == "*") {
            continue;
        }
        let missing: Vec<&str> = wanted.iter().copied().filter(|w| !verbs.iter().any(|v| v == w)).collect();
        if !missing.is_empty() {
            let issue = warning(
                src,
                e.start..e.end,
                format!(
                    "{name} allows {} but not {}: those requests get 405 Method Not Allowed from IIS even with WebDAV out of the way. Add them to its verb list, or use verb=\"*\".",
                    verbs.join(", "),
                    missing.join(" or ")
                ),
                Warning,
            );
            let edits = attr_value_range(src, e, "verb")
                .map(|r| {
                    let old = &src[r.clone()];
                    let sep = if old.trim().is_empty() { "" } else { "," };
                    vec![crate::Edit { range: r.clone(), text: format!("{}{sep}{}", old.trim_end_matches(','), missing.join(",")) }]
                })
                .unwrap_or_default();
            out.push(with_fix(issue, format!("Add {} to its verb list", missing.join(" and ")), edits));
        }
    }
    let classic = !aspnet_core && els.iter().any(|e| e.name == "system.web");
    if classic && !extensionless {
        // Point at <handlers> if there is one, else <system.webServer> or the root.
        let at = els
            .iter()
            .find(|e| e.name == "handlers")
            .or_else(|| els.iter().find(|e| e.name == "system.webServer"))
            .or_else(|| els.first())
            .map(|e| e.start..e.end)
            .unwrap_or(0..0);
        let issue = warning(
            src,
            at.clone(),
            format!(
                "This ASP.NET application seems to accept {}, but IIS's default ExtensionlessUrlHandler-Integrated-4.0 allows only GET, HEAD, POST and DEBUG, so they get 405. Web API projects re-add it: <remove name=\"ExtensionlessUrlHandler-Integrated-4.0\" /> then <add name=\"ExtensionlessUrlHandler-Integrated-4.0\" path=\"*.\" verb=\"*\" type=\"System.Web.Handlers.TransferRequestHandler\" preCondition=\"integratedMode,runtimeVersionv4.0\" /> under <handlers>.",
                wanted.join(" and ")
            ),
            Info,
        );
        let lines = [
            "<remove name=\"ExtensionlessUrlHandler-Integrated-4.0\" />".to_string(),
            "<add name=\"ExtensionlessUrlHandler-Integrated-4.0\" path=\"*.\" verb=\"*\" type=\"System.Web.Handlers.TransferRequestHandler\" preCondition=\"integratedMode,runtimeVersionv4.0\" />".to_string(),
        ];
        let edits = add_to_web_server(src, &els, at.start, &[], &lines).unwrap_or_default();
        out.push(with_fix(issue, "Re-add ExtensionlessUrlHandler-Integrated-4.0 with verb=\"*\" in <handlers>".into(), edits));
    }

    // Request filtering.
    for e in els.iter().filter(|e| e.name == "verbs" && e.parent() == "requestFiltering") {
        let unlisted_denied = e.attr("allowUnlisted").is_some_and(|a| a.eq_ignore_ascii_case("false"));
        let listed: Vec<(&Elem, Vec<String>, bool)> = els
            .iter()
            .filter(|a| a.name == "add" && a.parent() == "verbs" && a.start > e.start)
            .take_while(|a| a.parents.len() > e.parents.len())
            .map(|a| (a, a.attr("verb").map(verbs_of).unwrap_or_default(), a.attr("allowed").is_none_or(|v| v.eq_ignore_ascii_case("true"))))
            .collect();
        for w in &wanted {
            let entry = listed.iter().find(|(_, v, _)| v.iter().any(|x| x == w));
            match entry {
                Some((a, _, false)) => {
                    let issue = warning(
                        src,
                        a.start..a.end,
                        format!("Request filtering denies {w} here: those requests get 404.6 (verb denied) before reaching the application."),
                        Warning,
                    );
                    let edits = attr_value_range(src, a, "allowed")
                        .map(|r| vec![crate::Edit { range: r, text: "true".into() }])
                        .unwrap_or_default();
                    out.push(with_fix(issue, format!("Allow {w} here (allowed=\"true\")"), edits));
                }
                None if unlisted_denied => {
                    let issue = warning(
                        src,
                        e.start..e.end,
                        format!(
                            "Request filtering allows only the listed verbs (allowUnlisted=\"false\") and {w} is not listed: those requests get 404.6. Add <add verb=\"{w}\" allowed=\"true\" />."
                        ),
                        Warning,
                    );
                    let edits = vec![insert_first(src, e, &[format!("<add verb=\"{w}\" allowed=\"true\" />")])];
                    out.push(with_fix(issue, format!("Add <add verb=\"{w}\" allowed=\"true\" /> to <verbs>"), edits));
                }
                _ => {}
            }
        }
    }
    out
}

/// What a server has, to tell whether a web.config can run there.
#[derive(Clone, Debug, Default)]
pub struct ServerFacts {
    /// IIS's global modules (`RewriteModule`, `AspNetCoreModuleV2`…);
    /// `None` when they could not be read (not an administrator).
    pub modules: Option<Vec<String>>,
    /// Application Request Routing's proxy switch (`<proxy enabled>`).
    pub proxy_enabled: Option<bool>,
    /// Installed .NET shared runtimes: (`Microsoft.AspNetCore.App`, `8.0.11`);
    /// `None` when unknown.
    pub runtimes: Option<Vec<(String, String)>>,
    /// .NET Framework 4.x `Release` number from the registry.
    pub netfx_release: Option<u32>,
}

/// A feature a web.config uses that needs an IIS module, which is not
/// installed by default.
struct Need {
    element: &'static str,
    modules: &'static [&'static str],
    feature: &'static str,
    install: &'static str,
}

const NEEDS: [Need; 5] = [
    Need {
        element: "rewrite",
        modules: &["RewriteModule"],
        feature: "URL Rewrite",
        install: "Install Microsoft's URL Rewrite 2.1 module",
    },
    Need {
        element: "applicationInitialization",
        modules: &["ApplicationInitializationModule"],
        feature: "Application Initialization",
        install: "Add the Application Initialization role service (Web-AppInit)",
    },
    Need {
        element: "ipSecurity",
        modules: &["IpRestrictionModule"],
        feature: "IP and Domain Restrictions",
        install: "Add the IP and Domain Restrictions role service (Web-IP-Security)",
    },
    Need {
        element: "windowsAuthentication",
        modules: &["WindowsAuthenticationModule"],
        feature: "Windows Authentication",
        install: "Add the Windows Authentication role service (Web-Windows-Auth)",
    },
    Need {
        element: "cors",
        modules: &["CorsModule"],
        feature: "IIS CORS",
        install: "Install Microsoft's IIS CORS module",
    },
];

/// `.NET Framework 4.x` → the smallest registry `Release` that has it.
fn netfx_release_for(version: &str) -> Option<(u32, &'static str)> {
    Some(match version.trim().trim_start_matches('v') {
        "4.5" => (378389, "4.5"),
        "4.5.1" => (378675, "4.5.1"),
        "4.5.2" => (379893, "4.5.2"),
        "4.6" => (393295, "4.6"),
        "4.6.1" => (394254, "4.6.1"),
        "4.6.2" => (394802, "4.6.2"),
        "4.7" => (460798, "4.7"),
        "4.7.1" => (461308, "4.7.1"),
        "4.7.2" => (461808, "4.7.2"),
        "4.8" => (528040, "4.8"),
        "4.8.1" => (533320, "4.8.1"),
        _ => return None,
    })
}

fn version_parts(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.split(['.', '-']).map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

/// Does an installed runtime satisfy `wanted` under .NET's roll-forward
/// policy (the default, `Minor`: the same major, this minor and patch or
/// later)?
fn runtime_ok(wanted: &str, roll: &str, installed: &[String]) -> bool {
    let Some(w) = version_parts(wanted) else { return true };
    installed.iter().filter_map(|v| version_parts(v)).any(|v| match roll.to_ascii_lowercase().as_str() {
        "disable" => v == w,
        "latestpatch" | "patch" => v.0 == w.0 && v.1 == w.1 && v.2 >= w.2,
        "major" | "latestmajor" => v >= w,
        _ => v.0 == w.0 && (v.1, v.2) >= (w.1, w.2),
    })
}

/// What this web.config needs from the server that `facts` say it lacks:
/// IIS modules (URL Rewrite, ARR for a reverse proxy, the ASP.NET Core
/// module, …), the .NET runtime the app was built for (`runtimeconfig`:
/// the app's `*.runtimeconfig.json`), the .NET Framework version.
pub fn server_issues(src: &str, facts: &ServerFacts, runtimeconfig: Option<&str>) -> Vec<crate::Issue> {
    use crate::Severity::Warning;
    let Some(els) = elements(src) else { return Vec::new() };
    let mut out = Vec::new();
    let has = |names: &[&str]| {
        facts.modules.as_ref().map(|m| names.iter().any(|n| m.iter().any(|x| x.eq_ignore_ascii_case(n))))
    };
    for need in &NEEDS {
        let Some(e) = els.iter().find(|e| e.name == need.element) else { continue };
        if need.element == "windowsAuthentication" && !e.attr("enabled").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            continue;
        }
        if has(need.modules) == Some(false) {
            out.push(warning(
                src,
                e.start..e.end,
                format!(
                    "<{}> needs IIS's {} feature, which is not installed on this server: the site fails with 500.19 (\"the configuration section cannot be read\"). {}.",
                    need.element, need.feature, need.install
                ),
                Warning,
            ));
        }
    }
    // A rewrite rule that sends requests on to another server: ARR.
    if let Some(e) = els.iter().find(|e| {
        e.name == "action"
            && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("Rewrite"))
            && e.attr("url").is_some_and(|u| {
                let u = u.to_ascii_lowercase();
                u.starts_with("http://") || u.starts_with("https://")
            })
    }) {
        let url = e.attr("url").unwrap_or_default();
        match has(&["ApplicationRequestRouting"]) {
            Some(false) => out.push(warning(
                src,
                e.start..e.end,
                format!(
                    "This rule forwards requests to {url} (a reverse proxy). That needs Application Request Routing (ARR 3.0), which is not installed on this server: without it the rule gives 404. Install ARR 3.0, then enable its proxy (IIS Manager › server › Application Request Routing Cache › Server Proxy Settings › Enable proxy)."
                ),
                Warning,
            )),
            Some(true) if facts.proxy_enabled != Some(true) => out.push(warning(
                src,
                e.start..e.end,
                format!(
                    "This rule forwards requests to {url} (a reverse proxy), but ARR's proxy is switched off on this server, so the rule gives 404. Enable it: IIS Manager › server › Application Request Routing Cache › Server Proxy Settings › Enable proxy."
                ),
                Warning,
            )),
            _ => {}
        }
    }
    // ASP.NET Core: the module, then the runtime the app was built for.
    let core = els.iter().find(|e| {
        (e.name == "add" && e.parent() == "handlers" && e.attr("modules").is_some_and(|m| m.starts_with("AspNetCoreModule")))
            || e.name == "aspNetCore"
    });
    if let Some(e) = core {
        let v2 = e.attr("modules").is_none_or(|m| m.eq_ignore_ascii_case("AspNetCoreModuleV2"));
        let module = if v2 { "AspNetCoreModuleV2" } else { "AspNetCoreModule" };
        if has(&[module]) == Some(false) {
            out.push(warning(
                src,
                e.start..e.end,
                format!(
                    "This is an ASP.NET Core app, but the ASP.NET Core Module ({module}) is not installed on this server: the site fails with 500.19 (0x8007000d). Install the ASP.NET Core Hosting Bundle for the app's .NET version (https://dotnet.microsoft.com/download/dotnet), then restart IIS (iisreset)."
                ),
                Warning,
            ));
        } else if let (Some(cfg), Some(runtimes)) = (runtimeconfig, &facts.runtimes) {
            out.extend(runtime_issues(src, e.start..e.end, cfg, runtimes));
        }
    }
    // Classic ASP.NET: the .NET Framework version.
    if let Some(release) = facts.netfx_release
        && let Some(e) = els.iter().find(|e| matches!(e.name.as_str(), "compilation" | "httpRuntime") && e.attr("targetFramework").is_some())
        && let Some((needed, label)) = netfx_release_for(e.attr("targetFramework").unwrap_or_default())
        && release < needed
    {
        out.push(warning(
            src,
            e.start..e.end,
            format!(
                "The application targets .NET Framework {label}, but this server has an older .NET Framework 4.x (release {release}): expect compilation or \"could not load\" errors. Install .NET Framework {label} or later."
            ),
            Warning,
        ));
    }
    out
}

/// The app's `*.runtimeconfig.json` against the installed runtimes.
fn runtime_issues(src: &str, at: std::ops::Range<usize>, runtimeconfig: &str, installed: &[(String, String)]) -> Vec<crate::Issue> {
    let Ok(entries) = crate::json::flatten(runtimeconfig) else { return Vec::new() };
    let get = |path: &str| entries.iter().find(|e| e.path.eq_ignore_ascii_case(path)).map(|e| e.value.clone());
    let roll = get("runtimeOptions:rollForward").unwrap_or_else(|| "Minor".into());
    // `framework` or `frameworks:N`.
    let mut wanted = Vec::new();
    if let (Some(n), Some(v)) = (get("runtimeOptions:framework:name"), get("runtimeOptions:framework:version")) {
        wanted.push((n, v));
    }
    for i in 0..8 {
        if let (Some(n), Some(v)) = (get(&format!("runtimeOptions:frameworks:{i}:name")), get(&format!("runtimeOptions:frameworks:{i}:version"))) {
            wanted.push((n, v));
        }
    }
    let mut out = Vec::new();
    for (name, version) in wanted {
        let have: Vec<String> = installed.iter().filter(|(n, _)| n.eq_ignore_ascii_case(&name)).map(|(_, v)| v.clone()).collect();
        if runtime_ok(&version, &roll, &have) {
            continue;
        }
        let major_minor = version.split('.').take(2).collect::<Vec<_>>().join(".");
        let present = if have.is_empty() { "none".to_string() } else { have.join(", ") };
        out.push(warning(
            src,
            at.clone(),
            format!(
                "The app needs {name} {version} (or a later {major_minor}.x), but this server has {present}: the site fails with 500.31 (\"failed to locate ASP.NET Core runtime\"). Install the ASP.NET Core {major_minor} Hosting Bundle (it brings both runtimes; https://dotnet.microsoft.com/download/dotnet/{major_minor}), then restart IIS (iisreset)."
            ),
            crate::Severity::Warning,
        ));
    }
    out
}

/// The program an ASP.NET Core web.config starts, checked against the
/// folder (`exists` is given a path relative to the web.config's folder,
/// with `/` separators). Works anywhere: a published folder copied off a
/// server too.
pub fn file_issues(src: &str, exists: impl Fn(&str) -> bool) -> Vec<crate::Issue> {
    use crate::Severity::Warning;
    let Some(els) = elements(src) else { return Vec::new() };
    let Some(e) = els.iter().find(|e| e.name == "aspNetCore") else { return Vec::new() };
    let process = e.attr("processPath").unwrap_or_default();
    let arguments = e.attr("arguments").unwrap_or_default();
    if process.contains("%LAUNCHER_PATH%") || arguments.contains("%LAUNCHER_ARGS%") {
        return vec![warning(
            src,
            e.start..e.end,
            "This is the development web.config (%LAUNCHER_PATH%, set by Visual Studio): IIS cannot start the app with it. Publish the app (dotnet publish) and deploy the web.config from the publish output.".into(),
            Warning,
        )];
    }
    let relative = |p: &str| -> Option<String> {
        let p = p.trim().trim_matches('"');
        let p = p.strip_prefix(".\\").or_else(|| p.strip_prefix("./")).unwrap_or(p);
        // Absolute paths and environment variables are outside this folder.
        if p.is_empty() || p.contains(':') || p.starts_with('\\') || p.starts_with('/') || p.contains('%') {
            return None;
        }
        Some(p.replace('\\', "/"))
    };
    let is_dotnet = {
        let p = process.trim().to_ascii_lowercase();
        p == "dotnet" || p.ends_with("\\dotnet.exe") || p.ends_with("/dotnet") || p == "dotnet.exe"
    };
    let program = if is_dotnet {
        let first = arguments.trim();
        let first = if let Some(rest) = first.strip_prefix('"') {
            rest.split('"').next().unwrap_or_default()
        } else {
            first.split_whitespace().next().unwrap_or_default()
        };
        first.to_ascii_lowercase().ends_with(".dll").then(|| first.to_string())
    } else {
        Some(process.to_string()).filter(|p| p.to_ascii_lowercase().ends_with(".exe"))
    };
    let Some(program) = program else { return Vec::new() };
    let Some(rel) = relative(&program) else { return Vec::new() };
    if exists(&rel) {
        return Vec::new();
    }
    vec![warning(
        src,
        e.start..e.end,
        format!(
            "{rel} is not in this folder, but the web.config starts it: the site fails with 500.30 / 502.5 (\"process failure\"). Is the publish output complete, or was the app renamed?"
        ),
        Warning,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<configuration>\r\n  <appSettings>\r\n    <add key=\"a\" value=\"1\" />\r\n  </appSettings>\r\n  <system.webServer>\r\n    <handlers>\r\n      <add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" />\r\n    </handlers>\r\n    <aspNetCore processPath=\"dotnet\" arguments=\".\\Api.dll\" />\r\n  </system.webServer>\r\n</configuration>\r\n";

    #[test]
    fn wraps_and_keeps_everything_else() {
        assert_eq!(inheritance(PARENT).unwrap(), Inheritance::Inherited(vec!["system.webServer".into()]));
        let out = exclude_from_children(PARENT).unwrap().unwrap();
        assert_eq!(
            out,
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<configuration>\r\n  <appSettings>\r\n    <add key=\"a\" value=\"1\" />\r\n  </appSettings>\r\n  <location path=\".\" inheritInChildApplications=\"false\">\r\n    <system.webServer>\r\n      <handlers>\r\n        <add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" />\r\n      </handlers>\r\n      <aspNetCore processPath=\"dotnet\" arguments=\".\\Api.dll\" />\r\n    </system.webServer>\r\n  </location>\r\n</configuration>\r\n"
        );
        // Done once: nothing left to wrap.
        assert_eq!(inheritance(&out).unwrap(), Inheritance::Excluded);
        assert_eq!(exclude_from_children(&out).unwrap(), None);
    }

    #[test]
    fn dotnet_publish_output_is_already_excluded() {
        let published = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n  <location path=\".\" inheritInChildApplications=\"false\">\n    <system.webServer>\n      <handlers>\n        <add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" />\n      </handlers>\n    </system.webServer>\n  </location>\n</configuration>\n";
        assert_eq!(inheritance(published).unwrap(), Inheritance::Excluded);
        assert_eq!(exclude_from_children(published).unwrap(), None);
    }

    #[test]
    fn both_sections_tabs_and_self_closing() {
        let src = "<configuration>\n\t<system.web>\n\t\t<compilation debug=\"false\" />\n\t</system.web>\n\t<system.webServer />\n</configuration>\n";
        let out = exclude_from_children(src).unwrap().unwrap();
        assert_eq!(
            out,
            "<configuration>\n\t<location path=\".\" inheritInChildApplications=\"false\">\n\t\t<system.web>\n\t\t\t<compilation debug=\"false\" />\n\t\t</system.web>\n\t</location>\n\t<location path=\".\" inheritInChildApplications=\"false\">\n\t\t<system.webServer />\n\t</location>\n</configuration>\n"
        );
    }

    #[test]
    fn nothing_to_inherit_and_broken_files() {
        assert_eq!(inheritance("<configuration><appSettings /></configuration>").unwrap(), Inheritance::Excluded);
        assert!(inheritance("<configuration><system.webServer></configuration>").is_err());
        // A section in another element is not top-level.
        assert_eq!(
            inheritance("<configuration><location path=\"api\"><system.webServer /></location></configuration>").unwrap(),
            Inheritance::Excluded
        );
    }

    #[test]
    fn webdav_and_put_delete() {
        let api = "<configuration>\n  <system.webServer>\n    <handlers>\n      <remove name=\"ExtensionlessUrlHandler-Integrated-4.0\" />\n      <add name=\"ExtensionlessUrlHandler-Integrated-4.0\" path=\"*.\" verb=\"GET,POST,PUT,DELETE\" type=\"System.Web.Handlers.TransferRequestHandler\" />\n    </handlers>\n  </system.webServer>\n</configuration>\n";
        let issue = webdav_issue(api, Some(true)).unwrap();
        assert!(issue.message.starts_with("PUT is allowed here, but IIS's WebDAV Publishing is installed"), "{}", issue.message);
        assert!(issue.message.contains("<remove name=\"WebDAVModule\" />") && issue.message.contains("<remove name=\"WebDAV\" />"));
        assert_eq!(issue.line, 4);
        assert!(api[issue.range.clone()].starts_with("<add name=\"ExtensionlessUrlHandler"));
        // Not installed: nothing to say. Unknown (no IIS here): said as a possibility.
        assert!(webdav_issue(api, Some(false)).is_none());
        assert!(webdav_issue(api, None).unwrap().message.contains("If the server has"));

        // Already taken out: fine. Half taken out: says what is missing.
        let fixed = api.replace("<handlers>\n", "<modules>\n      <remove name=\"WebDAVModule\" />\n    </modules>\n    <handlers>\n      <remove name=\"WebDAV\" />\n");
        assert!(webdav_issue(&fixed, Some(true)).is_none());
        let half = api.replace("<handlers>\n", "<modules>\n      <remove name=\"WebDAVModule\" />\n    </modules>\n    <handlers>\n");
        assert!(webdav_issue(&half, Some(true)).unwrap().message.contains("the module is already removed"));

        // Request filtering allowing DELETE counts too; GET/POST only does not.
        let filter = "<configuration><system.webServer><security><requestFiltering><verbs><add verb=\"DELETE\" allowed=\"true\" /></verbs></requestFiltering></security></system.webServer></configuration>";
        assert!(webdav_issue(filter, Some(true)).unwrap().message.starts_with("DELETE"));
        assert!(webdav_issue(&api.replace("GET,POST,PUT,DELETE", "GET,POST"), Some(true)).is_none());
    }

    #[test]
    fn other_reasons_for_405_and_404_6() {
        // Wants PUT/DELETE (WebDAV removed), handler stops at POST, filtering denies.
        let src = "<configuration>\n  <system.web />\n  <system.webServer>\n    <modules><remove name=\"WebDAVModule\" /></modules>\n    <handlers>\n      <remove name=\"WebDAV\" />\n      <add name=\"ExtensionlessUrlHandler-Integrated-4.0\" path=\"*.\" verb=\"GET,HEAD,POST\" type=\"System.Web.Handlers.TransferRequestHandler\" />\n    </handlers>\n    <security><requestFiltering><verbs allowUnlisted=\"false\"><add verb=\"GET\" allowed=\"true\" /><add verb=\"DELETE\" allowed=\"false\" /></verbs></requestFiltering></security>\n  </system.webServer>\n</configuration>\n";
        assert!(webdav_removed(src));
        let issues = verb_issues(src);
        let msgs: Vec<&str> = issues.iter().map(|i| i.message.as_str()).collect();
        assert_eq!(issues.len(), 3, "{msgs:#?}");
        assert!(msgs[0].starts_with("ExtensionlessUrlHandler-Integrated-4.0 allows GET, HEAD, POST but not PUT or DELETE"));
        assert!(msgs[1].contains("allowUnlisted=\"false\") and PUT is not listed"));
        assert!(msgs[2].starts_with("Request filtering denies DELETE"));
        assert!(src[issues[0].range.clone()].starts_with("<add name=\"ExtensionlessUrlHandler"));

        // verb="*" and everything allowed: nothing to say.
        let ok = src
            .replace("verb=\"GET,HEAD,POST\"", "verb=\"*\"")
            .replace("allowUnlisted=\"false\"", "allowUnlisted=\"true\"")
            .replace("<add verb=\"DELETE\" allowed=\"false\" />", "");
        assert!(verb_issues(&ok).is_empty(), "{:#?}", verb_issues(&ok));

        // Classic ASP.NET relying on the server's default handler.
        let default = "<configuration><system.web /><system.webServer><modules><remove name=\"WebDAVModule\" /></modules><handlers><remove name=\"WebDAV\" /></handlers></system.webServer></configuration>";
        let i = verb_issues(default);
        assert_eq!(i.len(), 1);
        assert!(i[0].message.contains("allows only GET, HEAD, POST and DEBUG"));
        // ASP.NET Core accepts every verb: nothing.
        let core = default.replace("<handlers>", "<handlers><add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" />");
        assert!(verb_issues(&core).is_empty());
        // Nobody wants PUT/DELETE: nothing.
        assert!(verb_issues("<configuration><system.web /><system.webServer /></configuration>").is_empty());
    }

    #[test]
    fn what_the_server_lacks() {
        let cfg = "<configuration><system.webServer>\n<handlers><add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" /></handlers>\n<aspNetCore processPath=\"dotnet\" arguments=\".\\Contoso.Api.dll\" hostingModel=\"inprocess\" />\n<rewrite><rules><rule name=\"api\"><match url=\"^api/(.*)\" /><action type=\"Rewrite\" url=\"http://localhost:5000/{R:1}\" /></rule></rules></rewrite>\n<applicationInitialization doAppInitAfterRestart=\"true\" />\n</system.webServer></configuration>";
        let bare = ServerFacts {
            modules: Some(vec!["StaticFileModule".into(), "DefaultDocumentModule".into()]),
            proxy_enabled: None,
            runtimes: Some(vec![]),
            netfx_release: Some(533320),
        };
        let msgs: Vec<String> = server_issues(cfg, &bare, None).into_iter().map(|i| i.message).collect();
        assert_eq!(msgs.len(), 4, "{msgs:#?}");
        assert!(msgs.iter().any(|m| m.contains("URL Rewrite")));
        assert!(msgs.iter().any(|m| m.contains("Application Initialization")));
        assert!(msgs.iter().any(|m| m.contains("Application Request Routing (ARR 3.0), which is not installed")));
        assert!(msgs.iter().any(|m| m.contains("ASP.NET Core Module (AspNetCoreModuleV2) is not installed")));

        // Everything installed, but ARR's proxy off, and the runtime too old.
        let full = ServerFacts {
            modules: Some(
                ["RewriteModule", "ApplicationRequestRouting", "AspNetCoreModuleV2", "ApplicationInitializationModule"]
                    .map(String::from)
                    .to_vec(),
            ),
            proxy_enabled: Some(false),
            runtimes: Some(vec![
                ("Microsoft.AspNetCore.App".into(), "6.0.36".into()),
                ("Microsoft.NETCore.App".into(), "8.0.11".into()),
            ]),
            netfx_release: None,
        };
        let rc = r#"{"runtimeOptions":{"tfm":"net8.0","frameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.0"},{"name":"Microsoft.AspNetCore.App","version":"8.0.0"}]}}"#;
        let msgs: Vec<String> = server_issues(cfg, &full, Some(rc)).into_iter().map(|i| i.message).collect();
        assert_eq!(msgs.len(), 2, "{msgs:#?}");
        assert!(msgs[0].contains("ARR's proxy is switched off"));
        assert!(msgs[1].starts_with("The app needs Microsoft.AspNetCore.App 8.0.0 (or a later 8.0.x), but this server has 6.0.36"));
        // With the runtime and the proxy: nothing.
        let mut ok = full.clone();
        ok.proxy_enabled = Some(true);
        ok.runtimes.as_mut().unwrap().push(("Microsoft.AspNetCore.App".into(), "8.0.11".into()));
        assert!(server_issues(cfg, &ok, Some(rc)).is_empty());
        // Unknown modules (not an administrator): no guesses.
        assert!(server_issues(cfg, &ServerFacts::default(), None).is_empty());
        // Roll-forward: a later minor of the same major is fine by default.
        assert!(runtime_ok("8.0.0", "Minor", &["8.1.2".into()]));
        assert!(!runtime_ok("8.0.5", "Minor", &["8.0.4".into(), "9.0.0".into()]));
        assert!(runtime_ok("8.0.5", "LatestMajor", &["9.0.0".into()]));
    }

    #[test]
    fn dotnet_framework_version() {
        let cfg = "<configuration><system.web><compilation targetFramework=\"4.8\" /></system.web></configuration>";
        let old = ServerFacts { netfx_release: Some(461808), ..Default::default() };
        let i = server_issues(cfg, &old, None);
        assert_eq!(i.len(), 1);
        assert!(i[0].message.contains(".NET Framework 4.8"));
        let new = ServerFacts { netfx_release: Some(533320), ..Default::default() };
        assert!(server_issues(cfg, &new, None).is_empty());
    }

    #[test]
    fn the_program_must_be_there() {
        let cfg = "<configuration><system.webServer><aspNetCore processPath=\"dotnet\" arguments=\".\\Contoso.Api.dll\" /></system.webServer></configuration>";
        let i = file_issues(cfg, |p| p == "Other.dll");
        assert_eq!(i.len(), 1);
        assert!(i[0].message.starts_with("Contoso.Api.dll is not in this folder"));
        assert!(file_issues(cfg, |p| p == "Contoso.Api.dll").is_empty());
        let exe = "<configuration><system.webServer><aspNetCore processPath=\".\\Contoso.Api.exe\" /></system.webServer></configuration>";
        assert_eq!(file_issues(exe, |_| false).len(), 1);
        let dev = "<configuration><system.webServer><aspNetCore processPath=\"%LAUNCHER_PATH%\" arguments=\"%LAUNCHER_ARGS%\" /></system.webServer></configuration>";
        assert!(file_issues(dev, |_| true)[0].message.contains("development web.config"));
        // Absolute paths are someone else's business.
        let abs = "<configuration><system.webServer><aspNetCore processPath=\"C:\\apps\\api.exe\" /></system.webServer></configuration>";
        assert!(file_issues(abs, |_| false).is_empty());
    }

    /// Apply an issue's fix and check the result again.
    fn fixed(src: &str, issue: &crate::Issue) -> String {
        issue.fix.as_ref().expect("a fix").apply(src)
    }

    #[test]
    fn fixes_put_lines_in_place_and_order() {
        // WebDAV: no <modules>, <handlers> with an <add>: the <remove> goes
        // first in <handlers>, a <modules> section is made; CRLF and the
        // <location> wrapper kept.
        let src = "<configuration>\r\n  <location path=\".\" inheritInChildApplications=\"false\">\r\n    <system.webServer>\r\n      <handlers>\r\n        <add name=\"X\" path=\"*.\" verb=\"GET,POST,PUT,DELETE\" type=\"T\" />\r\n      </handlers>\r\n    </system.webServer>\r\n  </location>\r\n</configuration>\r\n";
        let issue = webdav_issue(src, Some(true)).unwrap();
        let out = fixed(src, &issue);
        assert_eq!(
            out,
            "<configuration>\r\n  <location path=\".\" inheritInChildApplications=\"false\">\r\n    <system.webServer>\r\n      <modules>\r\n        <remove name=\"WebDAVModule\" />\r\n      </modules>\r\n      <handlers>\r\n        <remove name=\"WebDAV\" />\r\n        <add name=\"X\" path=\"*.\" verb=\"GET,POST,PUT,DELETE\" type=\"T\" />\r\n      </handlers>\r\n    </system.webServer>\r\n  </location>\r\n</configuration>\r\n"
        );
        assert!(webdav_issue(&out, Some(true)).is_none());
        assert_eq!(inheritance(&out).unwrap(), Inheritance::Excluded);

        // A self-closing <modules /> is opened up.
        let src2 = "<configuration>\n  <system.webServer>\n    <modules />\n    <handlers>\n      <remove name=\"WebDAV\" />\n      <add name=\"X\" verb=\"PUT\" path=\"*\" type=\"T\" />\n    </handlers>\n  </system.webServer>\n</configuration>\n";
        let out2 = fixed(src2, &webdav_issue(src2, Some(true)).unwrap());
        assert!(out2.contains("    <modules>\n      <remove name=\"WebDAVModule\" />\n    </modules>\n"), "{out2}");
        assert!(webdav_issue(&out2, Some(true)).is_none());

        // Verb list, request filtering (add and flip): each fix clears its issue.
        let src3 = "<configuration>\n  <system.web />\n  <system.webServer>\n    <modules><remove name=\"WebDAVModule\" /></modules>\n    <handlers>\n      <remove name=\"WebDAV\" />\n      <add name=\"ExtensionlessUrlHandler-Integrated-4.0\" path=\"*.\" verb=\"GET,HEAD,POST\" type=\"T\" />\n    </handlers>\n    <security>\n      <requestFiltering>\n        <verbs allowUnlisted=\"false\">\n          <add verb=\"GET\" allowed=\"true\" />\n          <add verb=\"DELETE\" allowed=\"false\" />\n        </verbs>\n      </requestFiltering>\n    </security>\n  </system.webServer>\n</configuration>\n";
        let mut text = src3.to_string();
        for _ in 0..5 {
            let issues = verb_issues(&text);
            let Some(i) = issues.first() else { break };
            text = fixed(&text, i);
        }
        assert!(verb_issues(&text).is_empty(), "{text}");
        assert!(text.contains("verb=\"GET,HEAD,POST,PUT,DELETE\""));
        assert!(text.contains("        <verbs allowUnlisted=\"false\">\n          <add verb=\"PUT\" allowed=\"true\" />\n"), "{text}");
        assert!(text.contains("<add verb=\"DELETE\" allowed=\"true\" />"));

        // Classic ASP.NET relying on the default handler: re-added, remove first.
        let classic = "<configuration>\n  <system.web />\n  <system.webServer>\n    <modules><remove name=\"WebDAVModule\" /></modules>\n    <handlers><remove name=\"WebDAV\" /></handlers>\n  </system.webServer>\n</configuration>\n";
        let out4 = fixed(classic, &verb_issues(classic)[0]);
        let r = out4.find("<remove name=\"ExtensionlessUrlHandler-Integrated-4.0\" />").unwrap();
        let a = out4.find("<add name=\"ExtensionlessUrlHandler-Integrated-4.0\"").unwrap();
        assert!(r < a, "{out4}");
        assert!(verb_issues(&out4).is_empty(), "{out4}");
    }
}
