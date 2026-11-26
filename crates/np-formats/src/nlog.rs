//! NLog.config: its targets, rules and variables, the settings its layouts
//! read from other config files, and the mistakes that make NLog log
//! nothing without saying so.
//!
//! Layouts can read the app's configuration:
//!
//! * `${configsetting:item=ConnectionStrings.Default}` (NLog.Extensions.Logging)
//!   reads `IConfiguration`: appsettings*.json, environment variables, other
//!   JSON files the app adds. `.` separates sections (`\.` is a literal dot);
//!   `name=` is accepted as an older spelling of `item=`.
//! * `${connectionStrings:name=Default}` and a Database target's
//!   `connectionStringName` read `ConfigurationManager.ConnectionStrings`.
//! * `${appsetting:item=Key}` reads `ConfigurationManager.AppSettings`.
//! * `${environment:variable=NAME}` reads an environment variable.
//! * `${var:name}` / `${name}` use a `<variable>`, which may hold any of the
//!   above.
//!
//! [`parse`] finds them all with their byte ranges; [`check`] resolves them
//! against [`Sources`] and reports what would go wrong.

use std::ops::Range;

use crate::config_sources::{Lookup, Origin, Resolution, Sources};
use crate::{Edit, Fix, Issue, LineIndex, Severity, xml};

/// One attribute: its name, unescaped value, and the byte range of the
/// value as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    pub name: String,
    pub value: String,
    pub span: Range<usize>,
}

/// One element of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    /// Local name as written (`target`, `logger`), without a prefix.
    pub name: String,
    pub attrs: Vec<Attr>,
    /// Byte range of the start tag `<…>`.
    pub tag: Range<usize>,
    /// Byte range of the whole element.
    pub span: Range<usize>,
    pub parent: Option<usize>,
    /// Text content as written (raw, entities kept) and its range.
    pub text: Option<(String, Range<usize>)>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs
            .iter()
            .find(|a| local(&a.name).eq_ignore_ascii_case(name))
    }
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Index into [`Config::elements`].
    pub element: usize,
    pub name: Option<String>,
    /// `xsi:type` (or `type`), lowercased: `file`, `database`, `asyncwrapper`.
    pub kind: String,
    /// The wrapper target around it (`AsyncWrapper`), index into `targets`.
    pub wrapper: Option<usize>,
    /// Named columns: Database `<parameter>`, JsonLayout `<attribute>`
    /// (`name`, layout, element index).
    pub columns: Vec<(String, String, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub element: usize,
    /// Each target named in `writeTo`, with its byte range.
    pub write_to: Vec<(String, Range<usize>)>,
}

/// Which store a layout reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    ConfigSetting,
    ConnectionStrings,
    AppSetting,
    Environment,
    Variable,
}

/// A layout renderer (or `connectionStringName`) that reads a value from
/// somewhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub kind: RefKind,
    /// The key as written (`ConnectionStrings.Default`, `Default`).
    pub key: String,
    /// What it looks up (`None` for a variable, or a key built from another
    /// layout, which cannot be known here).
    pub lookup: Option<Lookup>,
    /// It has a `default=`, so a missing value is not an outage.
    pub has_default: bool,
    /// Byte range of `${…}` (or of the attribute value).
    pub range: Range<usize>,
    /// The text of `${…}` as written.
    pub text: String,
    /// Where: `target "db" › connectionString`, `variable "cs"`.
    pub context: String,
    /// Index into `Config::elements` of the element it is in.
    pub element: usize,
    /// It (or a variable holding it) is a Database target's connection.
    pub db_connection: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub elements: Vec<Element>,
    /// The `<nlog>` element.
    pub root: Option<usize>,
    /// `(name, element)` of each `<variable>`.
    pub variables: Vec<(String, usize)>,
    pub targets: Vec<Target>,
    pub rules: Vec<Rule>,
    /// `<include>`: targets may be defined in another file.
    pub includes: bool,
    pub references: Vec<Reference>,
}

struct Collect<'a> {
    src: &'a str,
    out: Vec<Element>,
    stack: Vec<usize>,
}

impl xml::Visitor for Collect<'_> {
    fn open(&mut self, e: &xml::Elem, _empty: bool) {
        let tag = xml::tag_range(self.src, e.offset);
        let attrs = e
            .attrs
            .iter()
            .map(|(k, v)| Attr {
                name: k.clone(),
                value: v.clone(),
                span: xml::attr_value_span(self.src, tag.clone(), k).unwrap_or(0..0),
            })
            .collect();
        self.out.push(Element {
            name: local(&e.name).to_string(),
            attrs,
            tag: tag.clone(),
            span: tag,
            parent: self.stack.last().copied(),
            text: None,
        });
        self.stack.push(self.out.len() - 1);
    }
    fn close(&mut self, end: usize) {
        if let Some(i) = self.stack.pop() {
            self.out[i].span.end = end;
        }
    }
    fn text(&mut self, text: &str, offset: usize) {
        if let Some(&i) = self.stack.last()
            && !text.trim().is_empty()
        {
            let lead = text.len() - text.trim_start().len();
            let start = offset + lead;
            let t = text.trim();
            self.out[i].text = Some((t.to_string(), start..start + t.len()));
        }
    }
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Is this text an NLog configuration (an `NLog.config`, or a web.config
/// with an `<nlog>` section)?
pub fn is_nlog(file_name: Option<&str>, text: &str) -> bool {
    let named = file_name.is_some_and(|n| {
        let n = n.to_ascii_lowercase();
        n.starts_with("nlog") && n.ends_with(".config")
    });
    named || text.contains("<nlog")
}

/// Read an NLog configuration. `None` when the XML is not well-formed or
/// has no `<nlog>` element.
pub fn parse(src: &str) -> Option<Config> {
    let mut c = Collect {
        src,
        out: Vec::new(),
        stack: Vec::new(),
    };
    if !xml::visit(src, &mut c) {
        return None;
    }
    let elements = c.out;
    let root = elements.iter().position(|e| e.is("nlog"))?;
    let mut cfg = Config {
        elements,
        root: Some(root),
        ..Default::default()
    };
    let inside = |cfg: &Config, mut i: usize| loop {
        if i == root {
            return true;
        }
        match cfg.elements[i].parent {
            Some(p) => i = p,
            None => return false,
        }
    };
    let n = cfg.elements.len();
    // Targets first (rules and references name them).
    let mut target_of = vec![None; n];
    for i in 0..n {
        if !inside(&cfg, i) {
            continue;
        }
        let e = &cfg.elements[i];
        if e.is("include") {
            cfg.includes = true;
        }
        if e.is("variable")
            && let Some(name) = e.attr("name")
        {
            cfg.variables.push((name.value.clone(), i));
        }
        let parent_is_targets = e.parent.is_some_and(|p| {
            let pe = &cfg.elements[p];
            pe.is("targets") || pe.is("target") || pe.is("wrapper-target")
        });
        if (e.is("target") || e.is("wrapper-target") || e.is("compound-target"))
            && parent_is_targets
        {
            let kind = e
                .attr("type")
                .map(|a| a.value.to_ascii_lowercase())
                .unwrap_or_default();
            let wrapper = e.parent.and_then(|p| target_of[p]);
            target_of[i] = Some(cfg.targets.len());
            cfg.targets.push(Target {
                element: i,
                name: e.attr("name").map(|a| a.value.clone()),
                kind,
                wrapper,
                columns: Vec::new(),
            });
        }
    }
    // Columns: `<parameter>` (Database) and `<attribute>` (JsonLayout) under a target.
    for i in 0..n {
        let e = &cfg.elements[i];
        if !(e.is("parameter") || e.is("attribute") || e.is("column")) {
            continue;
        }
        let mut up = e.parent;
        while let Some(p) = up {
            if let Some(t) = target_of[p] {
                let name = e.attr("name").map(|a| a.value.clone()).unwrap_or_default();
                let layout = e
                    .attr("layout")
                    .map(|a| a.value.clone())
                    .unwrap_or_default();
                cfg.targets[t].columns.push((name, layout, i));
                break;
            }
            up = cfg.elements[p].parent;
        }
    }
    for i in 0..n {
        let e = &cfg.elements[i];
        if e.is("logger")
            && inside(&cfg, i)
            && e.parent.is_some_and(|p| cfg.elements[p].is("rules"))
            && let Some(w) = e.attr("writeTo")
        {
            cfg.rules.push(Rule {
                element: i,
                write_to: split_names(src, w),
            });
        }
    }
    cfg.references = references(src, &cfg, &target_of, root);
    Some(cfg)
}

/// `writeTo="file, db"` → each name and its range (located in the raw
/// value; names have no entities in practice).
fn split_names(src: &str, a: &Attr) -> Vec<(String, Range<usize>)> {
    let raw = src.get(a.span.clone()).unwrap_or("");
    let mut out = Vec::new();
    let mut at = 0;
    for part in raw.split(',') {
        let lead = part.len() - part.trim_start().len();
        let name = part.trim();
        if !name.is_empty() {
            let s = a.span.start + at + lead;
            out.push((name.to_string(), s..s + name.len()));
        }
        at += part.len() + 1;
    }
    out
}

/// A `${name:…}` in a layout: its range and parameters (`None` key for the
/// positional one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renderer {
    pub range: Range<usize>,
    pub name: String,
    pub params: Vec<(Option<String>, String)>,
}

impl Renderer {
    pub fn param(&self, names: &[&str]) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| match k {
                Some(k) => names.iter().any(|n| k.eq_ignore_ascii_case(n)),
                None => false,
            })
            .or_else(|| self.params.iter().find(|(k, _)| k.is_none()))
            .map(|(_, v)| v.as_str())
    }
    fn named(&self, names: &[&str]) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| {
                k.as_deref()
                    .is_some_and(|k| names.iter().any(|n| k.eq_ignore_ascii_case(n)))
            })
            .map(|(_, v)| v.as_str())
    }
}

/// Every layout renderer in `raw` (nested ones too), with ranges offset by
/// `base`. Braces are matched by depth; inside a renderer `\` escapes the
/// next character.
pub fn renderers(raw: &str, base: usize) -> Vec<Renderer> {
    let b = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    // Outside a renderer `\` is plain text (`D:\logs\${shortdate}.log`).
    while i + 1 < b.len() {
        if b[i] == b'$' && b[i + 1] == b'{' {
            if let Some(end) = matching(b, i + 2) {
                let inner = &raw[i + 2..end];
                let parts = split_top(inner, b':');
                let name = parts
                    .first()
                    .map(|p| p.trim().to_string())
                    .unwrap_or_default();
                let params = parts
                    .iter()
                    .skip(1)
                    .map(|p| match find_top(p, b'=') {
                        Some(eq) => (Some(p[..eq].trim().to_string()), unescape(&p[eq + 1..])),
                        None => (None, unescape(p)),
                    })
                    .collect();
                out.push(Renderer {
                    range: base + i..base + end + 1,
                    name,
                    params,
                });
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

/// Index of the `}` closing a `${` whose content starts at `from`.
fn matching(b: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = from;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'$' if b.get(i + 1) == Some(&b'{') => {
                depth += 1;
                i += 1;
            }
            b'}' if depth == 0 => return Some(i),
            b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split at `sep` outside nested `${…}` and escapes.
fn split_top(s: &str, sep: u8) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let (mut depth, mut start, mut i) = (0usize, 0usize, 0usize);
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'$' if b.get(i + 1) == Some(&b'{') => {
                depth += 1;
                i += 1;
            }
            b'}' if depth > 0 => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

fn find_top(s: &str, c: u8) -> Option<usize> {
    let parts = split_top(s, c);
    (parts.len() > 1).then(|| parts[0].len())
}

/// `\:` → `:`, `\}` → `}`; `\.` is kept (it means something to configsetting).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\'
            && let Some(&n) = it.peek()
            && n != '.'
        {
            out.push(n);
            it.next();
            continue;
        }
        out.push(c);
    }
    out
}

/// `ConnectionStrings.Default` → `ConnectionStrings:Default`; `\.` stays a
/// dot.
pub fn config_key(item: &str) -> String {
    let mut out = String::new();
    let mut it = item.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' if it.peek() == Some(&'.') => {
                out.push('.');
                it.next();
            }
            '.' => out.push(':'),
            c => out.push(c),
        }
    }
    out
}

fn decode(s: &str) -> String {
    quick_xml::escape::unescape(s)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| s.to_string())
}

fn references(src: &str, cfg: &Config, target_of: &[Option<usize>], root: usize) -> Vec<Reference> {
    let mut out = Vec::new();
    // Which element is a Database target's connection string.
    let is_db = |i: usize| target_of[i].is_some_and(|t| cfg.targets[t].kind == "database");
    let ctx = |i: usize, what: &str| -> String {
        let e = &cfg.elements[i];
        let mut up = Some(i);
        while let Some(u) = up {
            if let Some(t) = target_of[u] {
                let name = cfg.targets[t]
                    .name
                    .clone()
                    .or_else(|| {
                        cfg.targets[t]
                            .wrapper
                            .and_then(|w| cfg.targets[w].name.clone())
                    })
                    .unwrap_or_else(|| cfg.targets[t].kind.clone());
                let inner = if u == i {
                    what.to_string()
                } else {
                    format!("{} › {what}", e.name)
                };
                return format!("target \u{201c}{name}\u{201d} › {inner}");
            }
            if cfg.elements[u].is("variable") {
                let n = cfg.elements[u]
                    .attr("name")
                    .map(|a| a.value.as_str())
                    .unwrap_or("");
                return format!("variable \u{201c}{n}\u{201d}");
            }
            up = cfg.elements[u].parent;
        }
        if i == root {
            format!("nlog › {what}")
        } else {
            format!("{} › {what}", e.name)
        }
    };
    for (i, e) in cfg.elements.iter().enumerate() {
        let db_target = is_db(i);
        let mut layouts: Vec<(String, Range<usize>, bool)> = Vec::new();
        for a in &e.attrs {
            if a.span.end > a.span.start {
                let conn = db_target && local(&a.name).eq_ignore_ascii_case("connectionString");
                layouts.push((a.name.clone(), a.span.clone(), conn));
            }
            // A Database target naming a <connectionStrings> entry.
            if db_target
                && local(&a.name).eq_ignore_ascii_case("connectionStringName")
                && !a.value.is_empty()
            {
                out.push(Reference {
                    kind: RefKind::ConnectionStrings,
                    key: a.value.clone(),
                    lookup: Some(Lookup::ConnectionString(a.value.clone())),
                    has_default: false,
                    range: a.span.clone(),
                    text: format!("connectionStringName=\"{}\"", a.value),
                    context: ctx(i, "connectionStringName"),
                    element: i,
                    db_connection: true,
                });
            }
        }
        if let Some((_, span)) = &e.text {
            // `<connectionString>…</connectionString>` inside a Database target.
            let conn = e.is("connectionString") && e.parent.is_some_and(is_db);
            layouts.push((e.name.clone(), span.clone(), conn));
        }
        for (what, span, conn) in layouts {
            let raw = &src[span.clone()];
            for r in renderers(raw, span.start) {
                let name = r.name.to_ascii_lowercase();
                let (kind, key) = match name.as_str() {
                    "configsetting" => (RefKind::ConfigSetting, r.param(&["item", "name"])),
                    "connectionstrings" | "connectionstring" => {
                        (RefKind::ConnectionStrings, r.param(&["name", "item"]))
                    }
                    "appsetting" | "appsettings" => {
                        (RefKind::AppSetting, r.param(&["item", "name"]))
                    }
                    "environment" | "env" => (RefKind::Environment, r.param(&["variable", "name"])),
                    "var" => (RefKind::Variable, r.param(&["name"])),
                    _ => {
                        // `${cs}`: a variable, when one is declared.
                        if r.params.is_empty()
                            && cfg
                                .variables
                                .iter()
                                .any(|(v, _)| v.eq_ignore_ascii_case(&r.name))
                        {
                            (RefKind::Variable, Some(r.name.as_str()))
                        } else {
                            continue;
                        }
                    }
                };
                let Some(key) = key.map(decode) else {
                    continue;
                };
                let dynamic = key.contains("${");
                let lookup = (!dynamic).then(|| match kind {
                    RefKind::ConfigSetting => Some(Lookup::Config(config_key(&key))),
                    RefKind::ConnectionStrings => Some(Lookup::ConnectionString(key.clone())),
                    RefKind::AppSetting => Some(Lookup::AppSetting(key.clone())),
                    RefKind::Environment => Some(Lookup::Environment(key.clone())),
                    RefKind::Variable => None,
                });
                out.push(Reference {
                    kind,
                    key,
                    lookup: lookup.flatten(),
                    has_default: r.named(&["default"]).is_some(),
                    text: src[r.range.clone()].to_string(),
                    range: r.range,
                    context: ctx(i, &what),
                    element: i,
                    db_connection: conn,
                });
            }
        }
    }
    // A variable used as a Database connection: what it reads is one too.
    let db_vars: Vec<String> = out
        .iter()
        .filter(|r| r.kind == RefKind::Variable && r.db_connection)
        .map(|r| r.key.to_ascii_lowercase())
        .collect();
    for r in &mut out {
        if r.kind == RefKind::Variable {
            continue;
        }
        let mut up = Some(r.element);
        while let Some(u) = up {
            let e = &cfg.elements[u];
            if e.is("variable") {
                if e.attr("name")
                    .is_some_and(|a| db_vars.contains(&a.value.to_ascii_lowercase()))
                {
                    r.db_connection = true;
                }
                break;
            }
            up = e.parent;
        }
    }
    out
}

/// What a reference resolves to, per environment (the running one first).
#[derive(Clone, Debug)]
pub struct Resolved {
    /// Index into [`Config::references`].
    pub reference: usize,
    pub per_env: Vec<Resolution>,
}

/// Resolve every reference that has a lookup.
pub fn resolve(cfg: &Config, sources: &Sources) -> Vec<Resolved> {
    let envs = sources.environments_to_check();
    cfg.references
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let l = r.lookup.as_ref()?;
            Some(Resolved {
                reference: i,
                per_env: envs.iter().map(|e| sources.resolve(l, e)).collect(),
            })
        })
        .collect()
}

/// Where a definition is, for messages: `appsettings.Production.json line 4`.
pub fn place(sources: &Sources, def: usize) -> String {
    format!(
        "{} line {}",
        sources.file_label(def),
        sources.defs[def].line + 1
    )
}

/// The health check of an NLog configuration, with the app's other config
/// files in `sources`. Messages never contain the values themselves (they
/// may be secrets); the UI shows those masked.
pub fn check(src: &str, sources: &Sources) -> Vec<Issue> {
    let Some(cfg) = parse(src) else {
        return Vec::new();
    };
    let index = LineIndex::new(src);
    let mut out = Vec::new();
    let mut push = |severity: Severity, range: Range<usize>, message: String, fix: Option<Fix>| {
        let (line, column) = index.position(range.start);
        out.push(Issue {
            severity,
            line,
            column,
            range,
            message,
            path: None,
            related: None,
            fix: fix.map(Box::new),
        });
    };
    let root = &cfg.elements[cfg.root.unwrap_or(0)];
    let (run_env, env_known) = sources.running_environment();
    let env_note = if env_known {
        format!("{run_env} (web.config ASPNETCORE_ENVIRONMENT)")
    } else {
        format!("{run_env} (assumed: web.config sets no ASPNETCORE_ENVIRONMENT; the server may)")
    };
    let no_files = sources.files.is_empty();

    // ----- references --------------------------------------------------------------
    let mut said_no_files = false;
    for res in resolve(&cfg, sources) {
        let r = &cfg.references[res.reference];
        let Some(lookup) = &r.lookup else { continue };
        let run = &res.per_env[0];
        let consequence = if r.db_connection {
            "The database target gets no connection string, so it logs nothing, and NLog reports no error unless its internal log is on."
        } else {
            "NLog puts an empty value in its place and reports no error."
        };
        // The server can still supply an IConfiguration key.
        let unless = match &r.lookup {
            Some(Lookup::Config(k)) => format!(
                " (Unless the app pool or the machine sets the environment variable {}.)",
                k.replace(':', "__")
            ),
            _ => String::new(),
        };
        if r.kind == RefKind::Environment {
            if !run.found() {
                push(
                    Severity::Info,
                    r.range.clone(),
                    format!(
                        "%{}% is not set in web.config's <environmentVariables>: it must come from the app pool or the machine, or {} is empty.",
                        r.key, r.text
                    ),
                    None,
                );
            }
            continue;
        }
        if no_files && !said_no_files {
            said_no_files = true;
            push(
                Severity::Info,
                r.range.clone(),
                "No appsettings*.json or web.config next to this file (or in its parent folder), so the settings it reads cannot be checked here.".into(),
                None,
            );
            continue;
        }
        if no_files {
            continue;
        }
        let what = lookup.label();
        let severity = if r.has_default {
            Severity::Info
        } else {
            Severity::Warning
        };
        if run.only_in_web_config {
            let defs = sources.defined(lookup);
            push(
                severity,
                r.range.clone(),
                format!(
                    "{what} is only in {}, but this is a .NET (Core) app: ConfigurationManager reads App.dll.config, not web.config. Use ${{configsetting:item={}}} with the value in appsettings.json.",
                    sources.file_label(defs[0]),
                    match lookup {
                        Lookup::ConnectionString(_) => format!("ConnectionStrings.{}", r.key),
                        _ => r.key.clone(),
                    }
                ),
                None,
            );
            continue;
        }
        if !run.found() {
            let message = if run.section {
                format!(
                    "{} names a section, not a value: {what} has keys under it. Name the value itself.",
                    r.text
                )
            } else {
                let elsewhere: Vec<String> = res
                    .per_env
                    .iter()
                    .skip(1)
                    .filter(|p| p.found())
                    .map(|p| p.environment.clone())
                    .collect();
                let looked = looked_in(sources, lookup);
                let mut m = format!(
                    "{} finds nothing for {env_note}: {what} is not in {looked}.",
                    r.text
                );
                if !elsewhere.is_empty() {
                    m.push_str(&format!(" Only {} set it.", elsewhere.join(", ")));
                }
                if !r.has_default {
                    m.push(' ');
                    m.push_str(consequence);
                    m.push_str(&unless);
                }
                m
            };
            push(severity, r.range.clone(), message, None);
            continue;
        }
        if run.ambiguous {
            let files: Vec<String> = run.candidates.iter().map(|&d| place(sources, d)).collect();
            push(
                Severity::Info,
                r.range.clone(),
                format!(
                    "{what} is set in {}: which one wins depends on the order Program.cs adds these files.",
                    files.join(" and ")
                ),
                None,
            );
        } else if let Some(w) = run.winner
            && sources.defs[w].value.trim().is_empty()
        {
            push(
                severity,
                r.range.clone(),
                format!(
                    "{} is empty for {env_note}: {} sets \"\" and nothing overrides it. {}",
                    r.text,
                    place(sources, w),
                    if r.has_default { "" } else { consequence }
                )
                .trim_end()
                .to_string(),
                None,
            );
        }
        // Other environments that lack it.
        let missing: Vec<String> = res
            .per_env
            .iter()
            .skip(1)
            .filter(|p| {
                !p.found()
                    || p.winner
                        .is_some_and(|w| sources.defs[w].value.trim().is_empty())
            })
            .map(|p| p.environment.clone())
            .collect();
        if !missing.is_empty() && !r.has_default {
            push(
                Severity::Info,
                r.range.clone(),
                format!(
                    "{what} is missing or empty for {}: logging there would lose it.",
                    missing.join(", ")
                ),
                None,
            );
        }
    }
    // Variables that do not exist.
    for r in cfg
        .references
        .iter()
        .filter(|r| r.kind == RefKind::Variable)
    {
        if !cfg
            .variables
            .iter()
            .any(|(v, _)| v.eq_ignore_ascii_case(&r.key))
            && !cfg.includes
        {
            push(
                Severity::Info,
                r.range.clone(),
                format!(
                    "{} uses variable \u{201c}{}\u{201d}, which no <variable> declares: it is empty unless the app sets it in code (LogManager.Configuration.Variables).",
                    r.text, r.key
                ),
                None,
            );
        }
    }

    // ----- targets -----------------------------------------------------------------
    let deps = sources.deps.as_deref().map(str::to_ascii_lowercase);
    for t in &cfg.targets {
        let e = &cfg.elements[t.element];
        let label = t
            .name
            .clone()
            .or_else(|| t.wrapper.and_then(|w| cfg.targets[w].name.clone()));
        let label = label
            .map(|n| format!("\u{201c}{n}\u{201d}"))
            .unwrap_or_else(|| "(unnamed)".into());
        if t.kind == "database" {
            let has_child = cfg.elements.iter().any(|c| {
                c.parent == Some(t.element) && c.is("connectionString") && c.text.is_some()
            });
            let has = ["connectionString", "connectionStringName", "dbHost"]
                .iter()
                .any(|a| e.attr(a).is_some_and(|a| !a.value.trim().is_empty()));
            if !has && !has_child {
                push(
                    Severity::Warning,
                    e.tag.clone(),
                    format!(
                        "Database target {label} has no connection string: every write fails, quietly. Add connectionString=\"${{configsetting:item=ConnectionStrings.Default}}\" (or your key)."
                    ),
                    None,
                );
            }
            // .NET: the default provider is System.Data.SqlClient.
            let provider = e.attr("dbProvider").map(|a| a.value.to_ascii_lowercase());
            let default_provider = provider.as_deref().is_none_or(|p| {
                matches!(
                    p,
                    "sqlserver" | "mssql" | "microsoft" | "system.data.sqlclient"
                )
            });
            if let Some(d) = &deps
                && default_provider
                && d.contains("\"microsoft.data.sqlclient/")
                && !d.contains("\"system.data.sqlclient/")
            {
                push(
                    Severity::Info,
                    e.tag.clone(),
                    format!(
                        "Database target {label} sets no dbProvider, and the app ships Microsoft.Data.SqlClient but not System.Data.SqlClient (its .deps.json). If your NLog.Database version defaults to System.Data.SqlClient, every write fails: set dbProvider=\"Microsoft.Data.SqlClient.SqlConnection, Microsoft.Data.SqlClient\" to be sure."
                    ),
                    None,
                );
            }
        }
    }
    // writeTo naming a target that does not exist.
    if !cfg.includes {
        for rule in &cfg.rules {
            for (name, range) in &rule.write_to {
                let known = cfg.targets.iter().any(|t| {
                    t.name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                });
                // `writeTo="*"` is not a thing, but wildcards in target names are not either.
                if !known {
                    push(
                        Severity::Warning,
                        range.clone(),
                        format!(
                            "writeTo names \u{201c}{name}\u{201d}, but no target has that name: these messages go nowhere."
                        ),
                        None,
                    );
                }
            }
        }
    }

    // ----- the <nlog> element ------------------------------------------------------
    let attr_true = |n: &str| {
        root.attr(n)
            .is_some_and(|a| a.value.trim().eq_ignore_ascii_case("true"))
    };
    let internal_file = root
        .attr("internalLogFile")
        .filter(|a| !a.value.trim().is_empty());
    let internal_level = root
        .attr("internalLogLevel")
        .map(|a| a.value.trim().to_string());
    let insert_at = root.tag.start + 1 + root_name_len(src, root.tag.start);
    match (&internal_file, internal_level.as_deref()) {
        (Some(f), None) | (Some(f), Some("Off" | "off" | "OFF")) => {
            let fix = match internal_level {
                None => Some(Fix {
                    label: "Add internalLogLevel=\"Warn\"".into(),
                    edits: vec![Edit {
                        range: insert_at..insert_at,
                        text: " internalLogLevel=\"Warn\"".into(),
                    }],
                }),
                Some(_) => root.attr("internalLogLevel").map(|a| Fix {
                    label: "Set internalLogLevel=\"Warn\"".into(),
                    edits: vec![Edit {
                        range: a.span.clone(),
                        text: "Warn".into(),
                    }],
                }),
            };
            let (severity, message) = if internal_level.is_some() {
                (
                    Severity::Warning,
                    "internalLogFile is set but internalLogLevel is Off: NLog writes nothing there. Use internalLogLevel=\"Warn\".",
                )
            } else {
                (
                    Severity::Info,
                    "internalLogFile is set without internalLogLevel: the internal log level defaults to Off, so the file may stay empty. Set internalLogLevel=\"Warn\" to be sure.",
                )
            };
            push(severity, f.span.clone(), message.into(), fix);
        }
        (None, _) if !attr_true("throwConfigExceptions") => {
            push(
                Severity::Info,
                root.tag.clone(),
                "When this file has a mistake, NLog stops logging and says nothing. Add an internal log (internalLogLevel=\"Warn\" internalLogFile=…) to see why, and throwConfigExceptions=\"true\" so a broken config fails the app's start instead of going quiet.".into(),
                Some(Fix {
                    label: "Add internalLogLevel=\"Warn\" internalLogFile=\"${basedir}/logs/nlog-internal.log\"".into(),
                    edits: vec![Edit {
                        range: insert_at..insert_at,
                        text: " internalLogLevel=\"Warn\" internalLogFile=\"${basedir}/logs/nlog-internal.log\"".into(),
                    }],
                }),
            );
        }
        _ => {}
    }
    // Targets that leave the exception out: an error is logged as its
    // message alone, without type or stack trace.
    for (_, tag, label, fix) in crate::nlog_edit::exception_gaps(src) {
        let how = if fix.is_some() {
            "Add ${exception:format=tostring} to its layout."
        } else {
            "Edit \u{203a} NLog Targets\u{2026} adds an Exception column."
        };
        push(
            Severity::Info,
            tag,
            format!(
                "Target {label} does not write exceptions: an error is logged without its type and stack trace. {how}"
            ),
            fix,
        );
    }
    if root.attr("autoReload").is_none() {
        push(
            Severity::Info,
            root.tag.clone(),
            "NLog reads this file once, at start: edits apply after an app pool recycle. autoReload=\"true\" picks them up while it runs.".into(),
            None,
        );
    }
    out.sort_by_key(|i| i.range.start);
    out
}

/// Length of the element name after `<` (`nlog`, `nlog:nlog`).
fn root_name_len(src: &str, tag_start: usize) -> usize {
    src[tag_start + 1..]
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(0)
}

/// `appsettings.json, appsettings.Production.json` (the files that could
/// have set `lookup`).
fn looked_in(sources: &Sources, lookup: &Lookup) -> String {
    let names: Vec<&str> = sources
        .files
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            sources.defs.iter().any(|d| {
                d.file == *i
                    && match lookup {
                        Lookup::Config(_) => {
                            matches!(d.origin, Origin::Json { .. } | Origin::EnvironmentVariable)
                        }
                        Lookup::ConnectionString(_) => {
                            matches!(d.origin, Origin::ConnectionString { .. })
                        }
                        Lookup::AppSetting(_) => matches!(d.origin, Origin::AppSetting { .. }),
                        Lookup::Environment(_) => d.origin == Origin::EnvironmentVariable,
                    }
            }) || matches!(lookup, Lookup::Config(_)) && f_is_json(&sources.files[*i].label)
        })
        .map(|(_, f)| f.label.as_str())
        .collect();
    if names.is_empty() {
        "any config file here".into()
    } else {
        names.join(", ")
    }
}

fn f_is_json(label: &str) -> bool {
    label.to_ascii_lowercase().ends_with(".json")
}

/// File targets' `fileName` (and the internal log): the attribute and its
/// value, for the log-folder checks.
pub fn file_paths(cfg: &Config) -> Vec<&Attr> {
    let mut out: Vec<&Attr> = cfg
        .targets
        .iter()
        .filter(|t| t.kind == "file")
        .filter_map(|t| cfg.elements[t.element].attr("fileName"))
        .collect();
    if let Some(r) = cfg.root
        && let Some(a) = cfg.elements[r].attr("internalLogFile")
    {
        out.push(a);
    }
    out
}

#[cfg(test)]
#[path = "nlog_tests.rs"]
mod tests;
