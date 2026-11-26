//! Add the fields NLog targets often leave out (exception details, call
//! site, request URL, trace id, machine, …) to a target in NLog.config.
//!
//! A target writes its fields in one of three shapes:
//!
//! * **Database**: one `<parameter name="@x" layout="…">` per column, and
//!   the `commandText` `INSERT INTO t (A, B) VALUES (@a, @b)` that uses
//!   them. Adding a field adds the parameter *and* the column to the
//!   insert (a parameter the insert does not use does nothing). Text
//!   columns are cut to their size with `${substring}`: SQL Server refuses
//!   a value that is too long, and NLog then loses the whole row.
//! * **JsonLayout**: one `<attribute name="x" layout="…">` per property.
//! * **Plain layout**: `layout="${longdate}|${level}|${message}"`, where a
//!   field is appended with the same separator. A File or Console target
//!   with no layout uses NLog's default, which is written out first.
//!
//! Everything else in the file stays byte for byte; the result is one text
//! for the editor to put in as one undo step.

use std::ops::Range;

use crate::nlog::{Config, parse};
use crate::{Edit, Fix};

/// A field that can be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldDef {
    pub id: &'static str,
    /// Shown on the chip: "Exception (full)".
    pub label: &'static str,
    pub group: &'static str,
    /// Column / property name.
    pub column: &'static str,
    /// The layout for a database column or JSON property.
    pub layout: &'static str,
    /// The layout appended to a plain text layout, when it differs
    /// (an exception on its own line only when there is one).
    pub plain: Option<&'static str>,
    /// The length of a text column: the value is cut to fit (SQL Server
    /// refuses a longer one, and NLog then loses the whole row).
    pub size: Option<u32>,
    /// `dbType` for the parameter.
    pub db_type: Option<&'static str>,
    /// Text that shows the target already writes it (lowercase).
    pub detect: &'static [&'static str],
    /// The NuGet package its layout renderer comes from, when not NLog itself.
    pub package: Option<&'static str>,
    /// What it is for, in one line.
    pub hint: &'static str,
}

#[allow(clippy::too_many_arguments)]
const fn f(
    id: &'static str,
    label: &'static str,
    group: &'static str,
    column: &'static str,
    layout: &'static str,
    size: Option<u32>,
    detect: &'static [&'static str],
    hint: &'static str,
) -> FieldDef {
    FieldDef {
        id,
        label,
        group,
        column,
        layout,
        plain: None,
        size,
        db_type: None,
        detect,
        package: None,
        hint,
    }
}

const WEB: Option<&str> = Some("NLog.Web.AspNetCore");

/// The fields offered, in groups.
pub const FIELDS: &[FieldDef] = &[
    FieldDef {
        db_type: Some("DateTime2"),
        ..f(
            "time",
            "Time (UTC)",
            "Basics",
            "LoggedAtUtc",
            "${date:universalTime=true:format=o}",
            None,
            &["${date", "${longdate"],
            "When it happened, in UTC (sorts across servers and time zones).",
        )
    },
    f(
        "level",
        "Level",
        "Basics",
        "Level",
        "${level}",
        Some(16),
        &["${level"],
        "Trace … Fatal.",
    ),
    f(
        "logger",
        "Logger",
        "Basics",
        "Logger",
        "${logger}",
        Some(256),
        &["${logger"],
        "The class or category that logged it.",
    ),
    f(
        "message",
        "Message",
        "Basics",
        "Message",
        "${message}",
        Some(4000),
        &["${message"],
        "The log message.",
    ),
    FieldDef {
        plain: Some("${onexception:inner=${newline}${exception:format=tostring}}"),
        ..f(
            "exception",
            "Exception (full)",
            "Errors",
            "Exception",
            "${exception:format=tostring}",
            None,
            &[
                "${exception:format=tostring",
                "${exception:format=@",
                "withexception=true",
            ],
            "Type, message, stack trace and inner exceptions: what you need to fix an error.",
        )
    },
    f(
        "exception-type",
        "Exception type",
        "Errors",
        "ExceptionType",
        "${exception:format=type}",
        Some(256),
        &["${exception:format=type"],
        "Just the type (SqlException), to group and count errors.",
    ),
    f(
        "exception-message",
        "Exception message",
        "Errors",
        "ExceptionMessage",
        "${exception:format=message}",
        Some(4000),
        &["${exception:format=message"],
        "The exception's own message, without the stack trace.",
    ),
    f(
        "stacktrace",
        "Call stack",
        "Errors",
        "StackTrace",
        "${stacktrace:topFrames=10}",
        Some(4000),
        &["${stacktrace"],
        "Where the log call came from, also for warnings without an exception (slower).",
    ),
    f(
        "callsite",
        "Call site",
        "Source",
        "CallSite",
        "${callsite}",
        Some(512),
        &["${callsite}", "${callsite:"],
        "Class.Method that logged it (slower: NLog reads the stack).",
    ),
    f(
        "callsite-line",
        "Line number",
        "Source",
        "CallSiteLine",
        "${callsite-linenumber}",
        None,
        &["${callsite-linenumber"],
        "Source line of the call (needs the .pdb files deployed).",
    ),
    FieldDef {
        package: WEB,
        ..f(
            "url",
            "Request URL",
            "Request",
            "RequestUrl",
            "${aspnet-request-url:IncludeQueryString=true}",
            Some(2048),
            &["${aspnet-request-url"],
            "Which page or API call it happened in.",
        )
    },
    FieldDef {
        package: WEB,
        ..f(
            "method",
            "HTTP method",
            "Request",
            "RequestMethod",
            "${aspnet-request-method}",
            Some(16),
            &["${aspnet-request-method"],
            "GET, POST, PUT, DELETE…",
        )
    },
    FieldDef {
        package: WEB,
        ..f(
            "status",
            "Response status",
            "Request",
            "StatusCode",
            "${aspnet-response-statuscode}",
            None,
            &["${aspnet-response-statuscode"],
            "The HTTP status sent back (once the response has started).",
        )
    },
    FieldDef {
        package: WEB,
        ..f(
            "trace",
            "Request id",
            "Request",
            "TraceId",
            "${aspnet-traceidentifier}",
            Some(128),
            &[
                "${aspnet-traceidentifier",
                "${scopeproperty:traceid",
                "${activity:",
            ],
            "One id for every line of one request: find them all together.",
        )
    },
    FieldDef {
        package: WEB,
        ..f(
            "user",
            "User",
            "Request",
            "UserName",
            "${aspnet-user-identity}",
            Some(256),
            &["${aspnet-user-identity"],
            "Who was signed in.",
        )
    },
    FieldDef {
        package: WEB,
        ..f(
            "ip",
            "Client IP",
            "Request",
            "ClientIp",
            "${aspnet-request-ip}",
            Some(64),
            &["${aspnet-request-ip"],
            "The caller's address (behind a proxy: the proxy's, unless forwarded headers are on).",
        )
    },
    FieldDef {
        package: WEB,
        ..f(
            "action",
            "Controller / action",
            "Request",
            "Action",
            "${aspnet-mvc-controller}.${aspnet-mvc-action}",
            Some(256),
            &["${aspnet-mvc-action"],
            "Which controller and action handled it.",
        )
    },
    f(
        "machine",
        "Server name",
        "Server",
        "MachineName",
        "${machinename}",
        Some(128),
        &["${machinename", "${hostname"],
        "Which server of a farm wrote it.",
    ),
    f(
        "process",
        "Process id",
        "Server",
        "ProcessId",
        "${processid}",
        None,
        &["${processid"],
        "Tells a recycled worker process from the one before it.",
    ),
    f(
        "thread",
        "Thread id",
        "Server",
        "ThreadId",
        "${threadid}",
        None,
        &["${threadid"],
        "Separates requests running at the same time.",
    ),
    f(
        "environment",
        "Environment",
        "Server",
        "Environment",
        "${environment:ASPNETCORE_ENVIRONMENT}",
        Some(32),
        &[
            "${environment:aspnetcore_environment",
            "${environment:variable=aspnetcore_environment",
        ],
        "Production, Staging… when several environments share one log.",
    ),
    f(
        "app",
        "App version",
        "Server",
        "AppVersion",
        "${assembly-version}",
        Some(64),
        &["${assembly-version"],
        "Which release wrote it (before or after a deployment).",
    ),
];

/// NLog's default layout for File and Console targets.
pub const DEFAULT_LAYOUT: &str =
    "${longdate}|${level:uppercase=true}|${logger}|${message:withexception=true}";

/// How a target writes its fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// `INSERT INTO table (columns)`: what could be read of `commandText`.
    Database {
        table: Option<String>,
        columns: Vec<String>,
    },
    /// The `<layout xsi:type="JsonLayout">` element (index into elements).
    Json { layout: usize },
    /// A `layout="…"` attribute (or none yet: NLog's default).
    Plain { layout: Option<String> },
    /// A `<layout>…</layout>` child holding a plain layout (index into
    /// elements, and its text).
    PlainElement { element: usize, layout: String },
}

/// A target that can take fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editable {
    /// Index into [`Config::targets`].
    pub target: usize,
    /// `“database” (Database)`.
    pub label: String,
    pub shape: Shape,
    /// The columns or properties it has (`(name, layout)`), or the
    /// renderers of a plain layout (`("", "${level}")`).
    pub columns: Vec<(String, String)>,
    /// `FIELDS` ids it already writes (switched-off columns count too, so
    /// they are switched back on rather than added twice).
    pub present: Vec<&'static str>,
    /// Columns or properties switched off: kept in an `<!-- off: … -->`
    /// comment, and (database) `NULL /*@name*/` in the insert.
    pub off: Vec<Off>,
}

/// A switched-off column: its name, layout and the comment holding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Off {
    pub name: String,
    pub layout: String,
    pub span: Range<usize>,
}

/// The marker that switches a column off.
const OFF: &str = "<!-- off: ";

/// `name="…"` in a bit of XML (first match, unescaped).
fn attr_in(xml: &str, name: &str) -> Option<String> {
    let at = xml.find(&format!(" {name}=\""))? + name.len() + 3;
    let end = at + xml[at..].find('"')?;
    Some(
        quick_xml::escape::unescape(&xml[at..end])
            .map(|v| v.into_owned())
            .unwrap_or_else(|_| xml[at..end].to_string()),
    )
}

/// Switched-off columns inside `range` of `src`.
fn off_columns(src: &str, range: Range<usize>) -> Vec<Off> {
    let mut out = Vec::new();
    let mut from = range.start;
    while let Some(rel) = src.get(from..range.end).and_then(|t| t.find(OFF)) {
        let start = from + rel;
        let Some(end_rel) = src[start..range.end].find("-->") else {
            break;
        };
        let end = start + end_rel + 3;
        let inner = &src[start + OFF.len()..start + end_rel];
        if let Some(name) = attr_in(inner, "name") {
            out.push(Off {
                name,
                layout: attr_in(inner, "layout").unwrap_or_default(),
                span: start..end,
            });
        }
        from = end;
    }
    out
}

/// The text without XML comments.
fn strip_comments(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

fn targets_text(src: &str, cfg: &Config, t: usize) -> String {
    let e = &cfg.elements[cfg.targets[t].element];
    src.get(e.span.clone()).unwrap_or("").to_ascii_lowercase()
}

/// The targets that write fields (not wrappers), and what they hold.
pub fn editable(src: &str) -> Vec<Editable> {
    let Some(cfg) = parse(src) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (ti, t) in cfg.targets.iter().enumerate() {
        let e = &cfg.elements[t.element];
        let name = t
            .name
            .clone()
            .or_else(|| t.wrapper.and_then(|w| cfg.targets[w].name.clone()))
            .unwrap_or_else(|| "(unnamed)".into());
        let kind = e.attr("type").map(|a| a.value.clone()).unwrap_or_default();
        let json = cfg.elements.iter().position(|c| {
            c.parent == Some(t.element)
                && c.is("layout")
                && c.attr("type")
                    .is_some_and(|a| a.value.eq_ignore_ascii_case("JsonLayout"))
        });
        let shape = if t.kind == "database" {
            let (table, columns) = command_text(src, &cfg, t.element)
                .and_then(|(_, raw)| parse_insert(&raw))
                .map(|i| (Some(i.table), i.columns))
                .unwrap_or((None, Vec::new()));
            Shape::Database { table, columns }
        } else if let Some(j) = json {
            Shape::Json { layout: j }
        } else if let Some(child) = cfg
            .elements
            .iter()
            .position(|c| c.parent == Some(t.element) && c.is("layout"))
        {
            // `<layout>${longdate}|…</layout>`; a typed one (CsvLayout,
            // XmlLayout…) is not something fields are appended to.
            let c = &cfg.elements[child];
            match (&c.text, c.attr("type")) {
                (Some((raw, _)), None) => Shape::PlainElement {
                    element: child,
                    layout: quick_xml::escape::unescape(raw)
                        .map(|v| v.into_owned())
                        .unwrap_or_else(|_| raw.clone()),
                },
                _ => continue,
            }
        } else if let Some(l) = e.attr("layout") {
            Shape::Plain {
                layout: Some(l.value.clone()),
            }
        } else if matches!(t.kind.as_str(), "file" | "console" | "coloredconsole") {
            Shape::Plain { layout: None }
        } else {
            continue;
        };
        let columns: Vec<(String, String)> = match &shape {
            Shape::Plain { .. } | Shape::PlainElement { .. } => {
                let l = match &shape {
                    Shape::Plain { layout: Some(l) } | Shape::PlainElement { layout: l, .. } => {
                        l.clone()
                    }
                    _ => DEFAULT_LAYOUT.to_string(),
                };
                // Top-level renderers only (not the ones nested inside).
                let all = crate::nlog::renderers(&l, 0);
                all.iter()
                    .filter(|r| {
                        !all.iter().any(|o| {
                            o.range != r.range
                                && o.range.start <= r.range.start
                                && r.range.end <= o.range.end
                        })
                    })
                    .map(|r| (String::new(), l[r.range.clone()].to_string()))
                    .collect()
            }
            _ => t
                .columns
                .iter()
                .map(|(n, l, _)| (n.clone(), l.clone()))
                .collect(),
        };
        let text = match &shape {
            Shape::Plain { layout: None } => DEFAULT_LAYOUT.to_ascii_lowercase(),
            _ => targets_text(src, &cfg, ti),
        };
        let present = FIELDS
            .iter()
            .filter(|f| f.detect.iter().any(|d| text.contains(d)))
            .map(|f| f.id)
            .collect();
        let off = match &shape {
            Shape::Database { .. } => off_columns(src, e.span.clone()),
            Shape::Json { layout } => off_columns(src, cfg.elements[*layout].span.clone()),
            _ => Vec::new(),
        };
        out.push(Editable {
            target: ti,
            label: format!("\u{201c}{name}\u{201d} ({kind})"),
            shape,
            columns,
            present,
            off,
        });
    }
    out
}

/// `commandText`: its byte range (raw, as written) and decoded text.
fn command_text(src: &str, cfg: &Config, element: usize) -> Option<(Range<usize>, String)> {
    let e = &cfg.elements[element];
    if let Some(a) = e.attr("commandText")
        && a.span.end > a.span.start
    {
        return Some((a.span.clone(), a.value.clone()));
    }
    let child = cfg
        .elements
        .iter()
        .find(|c| c.parent == Some(element) && c.is("commandText"))?;
    let (raw, span) = child.text.clone()?;
    let _ = src;
    Some((
        span,
        quick_xml::escape::unescape(&raw)
            .map(|c| c.into_owned())
            .unwrap_or(raw),
    ))
}

/// `INSERT INTO dbo.Logs (A, [B]) VALUES (@a, @b)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Insert {
    pub table: String,
    pub columns: Vec<String>,
    /// Byte offsets (in the text parsed) of the `)` closing the column list
    /// and the values list, and whether names are in brackets.
    pub columns_end: usize,
    pub values_end: usize,
    pub bracketed: bool,
}

/// Read an `INSERT INTO … (…) VALUES (…)` statement.
pub fn parse_insert(sql: &str) -> Option<Insert> {
    let lower = sql.to_ascii_lowercase();
    let at = lower.find("insert")?;
    let rest = &lower[at + 6..];
    let into = rest.trim_start();
    let mut i = at + 6 + (rest.len() - into.len());
    if into.starts_with("into") {
        i += 4;
    }
    let open = i + lower[i..].find('(')?;
    let table = sql[i..open].trim().to_string();
    if table.is_empty() {
        return None;
    }
    let close = matching_paren(sql, open)?;
    let columns: Vec<String> = sql[open + 1..close]
        .split(',')
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    let v = close + lower[close..].find("values")?;
    let vopen = v + lower[v..].find('(')?;
    let vclose = matching_paren(sql, vopen)?;
    Some(Insert {
        table,
        bracketed: columns.iter().any(|c| c.starts_with('[')),
        columns,
        columns_end: close,
        values_end: vclose,
    })
}

fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote = false;
    for (i, c) in s[open..].char_indices() {
        match c {
            '\'' => quote = !quote,
            '(' if !quote => depth += 1,
            ')' if !quote => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// What adding fields does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The whole file with the fields added.
    pub text: String,
    /// One line per change: "Added parameter @Exception".
    pub changes: Vec<String>,
    /// Things to know: a package to install, a commandText that could
    /// not be changed.
    pub notes: Vec<String>,
}

fn esc(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// Leading whitespace of the line `at` is on.
fn indent_at(src: &str, at: usize) -> String {
    let start = src[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    src[start..at]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect()
}

/// A field to add: from [`FIELDS`] or typed by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewField {
    pub label: String,
    /// Column (database) name.
    pub column: String,
    /// JSON property name.
    pub json_name: String,
    pub layout: String,
    /// The layout for a plain text layout, when it differs.
    pub plain: Option<String>,
    pub size: Option<u32>,
    pub db_type: Option<String>,
}

impl From<&FieldDef> for NewField {
    fn from(f: &FieldDef) -> Self {
        NewField {
            label: f.label.to_string(),
            column: f.column.to_string(),
            json_name: f.column[..1].to_ascii_lowercase() + &f.column[1..],
            layout: f.layout.to_string(),
            plain: f.plain.map(str::to_string),
            size: f.size,
            db_type: f.db_type.map(str::to_string),
        }
    }
}

/// A field of the user's own: a name (letters, digits, `_`) and any layout
/// (`${event-properties:item=OrderId}`). `size` cuts a text column.
pub fn custom_field(name: &str, layout: &str, size: Option<u32>) -> Result<NewField, String> {
    let name = name.trim().trim_start_matches('@');
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(
            "A name of letters, digits and _ (it becomes the column or property name)".into(),
        );
    }
    let layout = layout.trim();
    if layout.is_empty() {
        return Err("A layout, e.g. ${event-properties:item=OrderId}".into());
    }
    if layout.contains("--") {
        return Err(
            "A layout with -- cannot be switched off later (XML comments cannot hold it)".into(),
        );
    }
    Ok(NewField {
        label: name.to_string(),
        column: name.to_string(),
        json_name: name.to_string(),
        layout: layout.to_string(),
        plain: None,
        size,
        db_type: None,
    })
}

/// The layout for a column of `size` characters: cut to fit.
fn sized(f: &NewField) -> String {
    match f.size {
        Some(n) => format!("${{substring:inner={}:length={n}}}", f.layout),
        None => f.layout.clone(),
    }
}

/// Insert `lines` (already indented, one element each) as the last
/// children of element `el`: after its last child named `after`, or
/// before its end tag, turning `<x … />` into `<x …>…</x>` when needed.
fn insert_children(
    src: &str,
    cfg: &Config,
    el: usize,
    after: &str,
    lines: &[String],
    edits: &mut Vec<Edit>,
) {
    let e = &cfg.elements[el];
    let base = indent_at(src, e.tag.start);
    let child_indent = cfg
        .elements
        .iter()
        .find(|c| c.parent == Some(el))
        .map(|c| indent_at(src, c.tag.start))
        .unwrap_or_else(|| format!("{base}  "));
    let block = |ind: &str| {
        lines
            .iter()
            .map(|l| format!("{ind}{l}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some(last) = cfg
        .elements
        .iter()
        .rfind(|c| c.parent == Some(el) && c.is(after))
    {
        let ind = indent_at(src, last.tag.start);
        edits.push(Edit {
            range: last.span.end..last.span.end,
            text: format!("\n{}", block(&ind)),
        });
        return;
    }
    // Self-closing: `<target … />`.
    if e.span == e.tag {
        let tag = &src[e.tag.clone()];
        let close = tag
            .rfind("/>")
            .map(|i| e.tag.start + i)
            .unwrap_or(e.tag.end - 1);
        let trim = src[..close].trim_end().len();
        edits.push(Edit {
            range: trim..e.tag.end,
            text: format!(
                ">\n{}\n{base}</{}>",
                block(&child_indent),
                local_tag(src, e.tag.start)
            ),
        });
        return;
    }
    let end_tag = src[..e.span.end].rfind("</").unwrap_or(e.span.end);
    let line_start = src[..end_tag].rfind('\n').map(|i| i + 1).unwrap_or(0);
    if src[line_start..end_tag].trim().is_empty() {
        edits.push(Edit {
            range: line_start..line_start,
            text: format!("{}\n", block(&child_indent)),
        });
    } else {
        edits.push(Edit {
            range: end_tag..end_tag,
            text: format!("\n{}\n{base}", block(&child_indent)),
        });
    }
}

/// The element name as written after `<` (with its prefix).
fn local_tag(src: &str, tag_start: usize) -> &str {
    let rest = &src[tag_start + 1..];
    let n = rest
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    &rest[..n]
}

/// Add `ids` (from [`FIELDS`]) to target `target` (index into the parsed
/// config's targets). Fields it already writes are skipped.
pub fn add_fields(src: &str, target: usize, ids: &[&str]) -> Result<Plan, String> {
    let info = editable(src)
        .into_iter()
        .find(|e| e.target == target)
        .ok_or("This target does not take fields")?;
    let fields: Vec<NewField> = ids
        .iter()
        .filter_map(|id| FIELDS.iter().find(|f| f.id == *id))
        .filter(|f| !info.present.contains(&f.id))
        .map(NewField::from)
        .collect();
    if fields.is_empty() {
        return Err("Nothing to add: the target already writes these".into());
    }
    add(src, target, &fields)
}

/// Add `fields` (built-in or [`custom_field`]) to target `target`.
pub fn add(src: &str, target: usize, fields: &[NewField]) -> Result<Plan, String> {
    let cfg = parse(src).ok_or("NLog.config does not parse")?;
    let info = editable(src)
        .into_iter()
        .find(|e| e.target == target)
        .ok_or("This target does not take fields")?;
    if fields.is_empty() {
        return Ok(Plan {
            text: src.to_string(),
            ..Default::default()
        });
    }
    let t = &cfg.targets[target];
    let mut edits: Vec<Edit> = Vec::new();
    let mut plan = Plan::default();
    match &info.shape {
        Shape::Database { .. } => {
            // Column names not already in the insert.
            let insert = command_text(src, &cfg, t.element)
                .and_then(|(span, text)| Some((span, parse_insert(&text)?)));
            // Names already used: the insert's columns and the parameters
            // (a second @Exception would make every insert fail).
            let mut taken: Vec<String> = match &insert {
                Some((_, i)) => i
                    .columns
                    .iter()
                    .map(|c| c.trim_matches(['[', ']']).to_ascii_lowercase())
                    .collect(),
                None => Vec::new(),
            };
            taken.extend(
                t.columns
                    .iter()
                    .map(|(n, _, _)| n.trim_start_matches('@').to_ascii_lowercase()),
            );
            taken.extend(
                info.off
                    .iter()
                    .map(|o| o.name.trim_start_matches('@').to_ascii_lowercase()),
            );
            let mut names: Vec<(String, &NewField)> = Vec::new();
            for f in fields {
                let mut name = f.column.clone();
                let mut n = 2;
                while taken.contains(&name.to_ascii_lowercase())
                    || names.iter().any(|(x, _)| x.eq_ignore_ascii_case(&name))
                {
                    name = format!("{}{n}", f.column);
                    n += 1;
                }
                names.push((name, f));
            }
            let lines: Vec<String> = names
                .iter()
                .map(|(name, f)| {
                    let mut l =
                        format!("<parameter name=\"@{name}\" layout=\"{}\"", esc(&sized(f)));
                    if let Some(d) = &f.db_type {
                        l.push_str(&format!(" dbType=\"{d}\""));
                    }
                    if let Some(n) = f.size {
                        l.push_str(&format!(" size=\"{n}\""));
                    }
                    l.push_str(" />");
                    l
                })
                .collect();
            insert_children(src, &cfg, t.element, "parameter", &lines, &mut edits);
            for (name, _) in &names {
                plan.changes.push(format!("Added parameter @{name}"));
            }
            match &insert {
                Some((span, i)) => {
                    // The decoded text and the raw one differ only where
                    // entities are; the offsets are found again in the raw.
                    let raw = &src[span.clone()];
                    let raw_insert =
                        parse_insert(raw).filter(|r| r.columns.len() == i.columns.len());
                    match raw_insert {
                        Some(r) => {
                            let col = |n: &str| if r.bracketed { format!("[{n}]") } else { n.to_string() };
                            let cols: String = names.iter().map(|(n, _)| format!(", {}", col(n))).collect();
                            let vals: String = names.iter().map(|(n, _)| format!(", @{n}")).collect();
                            edits.push(Edit {
                                range: span.start + r.columns_end..span.start + r.columns_end,
                                text: cols,
                            });
                            edits.push(Edit {
                                range: span.start + r.values_end..span.start + r.values_end,
                                text: vals,
                            });
                            plan.changes.push(format!(
                                "Added {} to the INSERT in commandText",
                                names.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
                            ));
                        }
                        None => plan.notes.push("commandText could not be changed here: add the columns and @parameters to it yourself.".into()),
                    }
                }
                None => {
                    plan.notes.push("No INSERT … VALUES commandText found (a stored procedure?): pass the new @parameters to it yourself.".into());
                }
            }
        }
        Shape::Json { layout } => {
            let mut used: Vec<String> = t
                .columns
                .iter()
                .map(|(n, _, _)| n.to_ascii_lowercase())
                .chain(info.off.iter().map(|o| o.name.to_ascii_lowercase()))
                .collect();
            let lines: Vec<String> = fields
                .iter()
                .map(|f| {
                    let base = f.json_name.clone();
                    let mut name = base.clone();
                    let mut n = 2;
                    while used.contains(&name.to_ascii_lowercase()) {
                        name = format!("{base}{n}");
                        n += 1;
                    }
                    used.push(name.to_ascii_lowercase());
                    format!(
                        "<attribute name=\"{name}\" layout=\"{}\" />",
                        esc(&f.layout)
                    )
                })
                .collect();
            insert_children(src, &cfg, *layout, "attribute", &lines, &mut edits);
            for f in fields {
                plan.changes
                    .push(format!("Added JSON property {}", f.json_name));
            }
        }
        Shape::PlainElement { element, layout } => {
            let sep = if layout.contains('|') { "|" } else { " " };
            let mut add = String::new();
            for f in fields {
                if f.plain.is_none() {
                    add.push_str(sep);
                }
                add.push_str(f.plain.as_deref().unwrap_or(&f.layout));
                plan.changes
                    .push(format!("Appended {} to the layout", f.label));
            }
            let Some((_, span)) = cfg.elements[*element].text.clone() else {
                return Err("The layout element has no text".into());
            };
            edits.push(Edit {
                range: span.end..span.end,
                text: esc(&add),
            });
        }
        Shape::Plain { layout } => {
            let e = &cfg.elements[t.element];
            let base = layout.clone().unwrap_or_else(|| DEFAULT_LAYOUT.to_string());
            let sep = if base.contains('|') { "|" } else { " " };
            let mut add = String::new();
            for f in fields {
                let l = f.plain.as_deref().unwrap_or(&f.layout);
                // The exception on its own line needs no separator.
                if f.plain.is_none() {
                    add.push_str(sep);
                }
                add.push_str(l);
                plan.changes
                    .push(format!("Appended {} to the layout", f.label));
            }
            match e.attr("layout") {
                Some(a) => {
                    // Before a trailing `${onexception…}` / newline would be
                    // nicer; at the end is always right.
                    edits.push(Edit {
                        range: a.span.end..a.span.end,
                        text: esc(&add),
                    });
                }
                None => {
                    let at = e
                        .attr("type")
                        .map(|a| a.span.end + 1)
                        .unwrap_or(e.tag.start + 1 + local_tag(src, e.tag.start).len());
                    edits.push(Edit {
                        range: at..at,
                        text: format!(" layout=\"{}\"", esc(&format!("{base}{add}"))),
                    });
                    plan.changes
                        .insert(0, "Wrote out NLog's default layout".into());
                }
            }
        }
    }
    plan.text = Fix {
        label: String::new(),
        edits,
    }
    .apply(src);
    if parse(&plan.text).is_none() {
        return Err("The change would break the XML; nothing was changed".into());
    }
    Ok(plan)
}

/// Whole-word `@name` (case-insensitive) in `text`: byte ranges.
fn param_uses(text: &str, name: &str) -> Vec<Range<usize>> {
    let lower = text.to_ascii_lowercase();
    let needle = format!("@{}", name.trim_start_matches('@').to_ascii_lowercase());
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'@';
    let b = lower.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(&needle) {
        let s = from + rel;
        let e = s + needle.len();
        let before_ok = s == 0 || !word(b[s - 1]) || (s >= 2 && &lower[s - 2..s] == "/*");
        let after_ok = e == b.len() || !word(b[e]);
        // Already switched off: `NULL /*@name*/`.
        let commented = s >= 2 && &lower[s - 2..s] == "/*";
        if before_ok && after_ok && !commented {
            out.push(s..e);
        }
        from = e;
    }
    out
}

/// Switch column `name` (`@Exception`, or a JSON property) of a target off
/// or back on. Off keeps it in an `<!-- off: … -->` comment and, for a
/// database target, puts `NULL /*@Exception*/` in its place in the
/// command, so the column stays and gets NULL; on puts both back as they
/// were.
pub fn set_enabled(src: &str, target: usize, name: &str, on: bool) -> Result<Plan, String> {
    let cfg = parse(src).ok_or("NLog.config does not parse")?;
    let info = editable(src)
        .into_iter()
        .find(|e| e.target == target)
        .ok_or("This target does not take fields")?;
    let t = &cfg.targets[target];
    let mut edits = Vec::new();
    let mut plan = Plan::default();
    let (container, child) = match info.shape {
        Shape::Database { .. } => (t.element, "parameter"),
        Shape::Json { layout } => (layout, "attribute"),
        _ => return Err("Parts of a text layout are removed, not switched off".into()),
    };
    let short = name.trim_start_matches('@');
    if on {
        let off = info
            .off
            .iter()
            .find(|o| o.name.trim_start_matches('@').eq_ignore_ascii_case(short))
            .ok_or("That column is not switched off")?;
        let inner = src[off.span.start + OFF.len()..off.span.end - 3]
            .trim_end()
            .to_string();
        edits.push(Edit {
            range: off.span.clone(),
            text: inner,
        });
        plan.changes.push(format!("Switched {name} back on"));
    } else {
        let el = cfg
            .elements
            .iter()
            .find(|c| {
                c.parent == Some(container)
                    && c.is(child)
                    && c.attr("name").is_some_and(|a| {
                        a.value.trim_start_matches('@').eq_ignore_ascii_case(short)
                    })
            })
            .ok_or("No such column in this target")?;
        let xml = &src[el.span.clone()];
        if xml.contains("--") {
            return Err(
                "This column's XML contains --, which a comment cannot hold: remove it instead"
                    .into(),
            );
        }
        edits.push(Edit {
            range: el.span.clone(),
            text: format!("{OFF}{xml} -->"),
        });
        plan.changes
            .push(format!("Switched {name} off (kept in a comment)"));
    }
    // The command: `@x` ↔ `NULL /*@x*/`.
    if child == "parameter"
        && let Some((span, _)) = command_text(src, &cfg, t.element)
    {
        let raw = &src[span.clone()];
        let pname = format!("@{short}");
        if on {
            let lower = raw.to_ascii_lowercase();
            let marker = format!("null /*{}*/", pname.to_ascii_lowercase());
            let mut from = 0;
            let mut n = 0;
            while let Some(rel) = lower[from..].find(&marker) {
                let s = from + rel;
                let original = &raw[s + 7..s + 7 + pname.len()];
                edits.push(Edit {
                    range: span.start + s..span.start + s + marker.len(),
                    text: original.to_string(),
                });
                from = s + marker.len();
                n += 1;
            }
            if n > 0 {
                plan.changes
                    .push(format!("Put {pname} back in commandText"));
            }
        } else {
            let uses = param_uses(raw, short);
            for r in &uses {
                let written = &raw[r.clone()];
                edits.push(Edit {
                    range: span.start + r.start..span.start + r.end,
                    text: format!("NULL /*{written}*/"),
                });
            }
            if uses.is_empty() {
                plan.notes
                    .push(format!("commandText does not use {pname}."));
            } else {
                plan.changes
                    .push(format!("commandText writes NULL instead of {pname}"));
            }
        }
    }
    plan.text = Fix {
        label: String::new(),
        edits,
    }
    .apply(src);
    if parse(&plan.text).is_none() {
        return Err("The change would break the XML; nothing was changed".into());
    }
    Ok(plan)
}

/// One edit that turns `old` into `new` (the changed middle), for a quick fix.
pub fn minimal_edit(old: &str, new: &str) -> Edit {
    let prefix = old
        .char_indices()
        .zip(new.chars())
        .find(|((_, a), b)| a != b)
        .map(|((i, _), _)| i)
        .unwrap_or(old.len().min(new.len()));
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0;
    let (ob, nb) = (old.as_bytes(), new.as_bytes());
    while suffix < max_suffix && ob[ob.len() - 1 - suffix] == nb[nb.len() - 1 - suffix] {
        suffix += 1;
    }
    // Keep the cut on character boundaries.
    while suffix > 0
        && !(old.is_char_boundary(old.len() - suffix) && new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }
    Edit {
        range: prefix..old.len() - suffix,
        text: new[prefix..new.len() - suffix].to_string(),
    }
}

/// Targets that drop exceptions: an error's type and stack trace are lost.
/// `(target index, start tag range, label, fix)`; the fix appends
/// `${exception:format=tostring}` to plain and JSON layouts (a database
/// target's column is added in the editor, which shows the change).
pub fn exception_gaps(src: &str) -> Vec<(usize, Range<usize>, String, Option<Fix>)> {
    let Some(cfg) = parse(src) else {
        return Vec::new();
    };
    editable(src)
        .into_iter()
        // Any `${exception…}` writes it (the editor's tick is stricter:
        // only the full form).
        .filter(|e| {
            let text = match e.shape {
                Shape::Plain { layout: None } => DEFAULT_LAYOUT.to_ascii_lowercase(),
                // A switched-off exception column does not write it.
                _ => strip_comments(&targets_text(src, &cfg, e.target)),
            };
            !text.contains("${exception") && !text.contains("withexception=true")
        })
        .map(|e| {
            let tag = cfg.elements[cfg.targets[e.target].element].tag.clone();
            let fix = match e.shape {
                Shape::Database { .. } => None,
                _ => add_fields(src, e.target, &["exception"]).ok().map(|p| Fix {
                    label: "Add ${exception:format=tostring} to this target".into(),
                    edits: vec![minimal_edit(src, &p.text)],
                }),
            };
            (e.target, tag, e.label, fix)
        })
        .collect()
}

#[cfg(test)]
#[path = "nlog_edit_tests.rs"]
mod tests;
