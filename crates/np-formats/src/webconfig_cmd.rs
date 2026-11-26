//! Typed commands for web.config: `.put` on a line of its own (then Tab, or
//! pick it from the menu that opens on the `.`) writes what IIS needs for
//! that job, in the right sections, and removes the command line.
//!
//! Every command only adds what is missing (running it twice changes
//! nothing), puts `<remove>` before the `<add>` of the same entry (so an
//! entry the server or a parent site already defines is not added twice,
//! which IIS refuses with 500.19), and keeps the file's indentation and line
//! endings.

use std::ops::Range;

use crate::Edit;
use crate::webconfig::{Elem, attr_value_range, child, elements, insert_first, line_indent, style, web_server_at};

/// One command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    /// What is typed, without the dot: `put`.
    pub name: &'static str,
    /// One line for the menu.
    pub title: &'static str,
    /// What to know before using it.
    pub note: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "put",
        title: "Allow PUT and DELETE",
        note: "Removes the WebDAV module and handler (they answer PUT and DELETE with 405). A classic ASP.NET site also gets the extensionless handler for every verb.",
    },
    Command {
        name: "https",
        title: "Redirect HTTP to HTTPS",
        note: "A URL Rewrite rule (301 to https://, same host and path). Needs the URL Rewrite module on the server, or the site fails with 500.19.",
    },
    Command {
        name: "spa",
        title: "Single-page app: unknown paths serve index.html",
        note: "A URL Rewrite rule after any others: real files, folders and /api/ are left alone. Needs URL Rewrite. In a sub-application, change url=\"/\" to its path (url=\"/app/\").",
    },
    Command {
        name: "headers",
        title: "Security headers",
        note: "X-Content-Type-Options, X-Frame-Options and Referrer-Policy, and no X-Powered-By.",
    },
    Command {
        name: "upload",
        title: "Allow uploads up to 100 MB",
        note: "IIS request filtering (and httpRuntime for classic ASP.NET). ASP.NET Core also limits the body in the app (IISServerOptions.MaxRequestBodySize, 30 MB by default).",
    },
    Command {
        name: "stdout",
        title: "Turn on ASP.NET Core stdout logging",
        note: "Writes to .\\logs\\stdout. The logs folder must exist and the pool's identity must be able to write to it. Turn it off again when done: the files are never cleaned up.",
    },
    Command {
        name: "mime",
        title: "MIME types for .woff2, .webmanifest and .json",
        note: "Without them IIS answers 404 for these files.",
    },
    Command {
        name: "noinherit",
        title: "Keep these settings from child applications",
        note: "Wraps system.webServer and system.web in <location path=\".\" inheritInChildApplications=\"false\">, so a sub-application does not get this site's handlers and modules twice (500.19).",
    },
];

/// The command typed on the line holding `offset`: the line has only
/// `.name` (or the start of one) on it. Returns the line's byte range
/// (with its newline) and what was typed after the dot.
pub fn typed_at(src: &str, offset: usize) -> Option<(Range<usize>, String)> {
    if offset > src.len() || !src.is_char_boundary(offset) {
        return None;
    }
    let start = src[..offset].rfind('\n').map_or(0, |i| i + 1);
    let end = src[offset..].find('\n').map_or(src.len(), |i| offset + i);
    let word = src[start..end].trim();
    let typed = word.strip_prefix('.')?;
    // Dots too (`.mp4.mime`), and a path for `.exclude.api/v2`.
    if !typed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '/' | '_')) {
        return None;
    }
    // The whole line, newline included, so removing it leaves no gap.
    let end = if end < src.len() { end + 1 } else { end };
    Some((start..end, typed.to_ascii_lowercase()))
}

/// The commands whose name starts with `typed`.
pub fn matching(typed: &str) -> Vec<&'static Command> {
    COMMANDS.iter().filter(|c| c.name.starts_with(typed)).collect()
}

/// A command as the menu offers it: the fixed ones, and `.mp4.mime` (one
/// or more extensions, then `mime`) for any extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// What `run` takes: `put`, or `mime:mp4,webm`.
    pub key: String,
    /// `.put`, `.mp4.mime`.
    pub label: String,
    pub title: String,
    pub note: String,
}

/// What can be run for `typed` (the text after the dot).
pub fn choices(typed: &str) -> Vec<Choice> {
    let mut out: Vec<Choice> = matching(typed)
        .into_iter()
        .map(|c| Choice { key: c.name.into(), label: format!(".{}", c.name), title: c.title.into(), note: c.note.into() })
        .collect();
    if let Some(path) = typed.strip_prefix("exclude.").map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()) {
        out.push(Choice {
            key: format!("exclude:{path}"),
            label: format!(".exclude.{path}"),
            title: format!("Single-page app: leave /{path} to the app"),
            note: format!(
                "Adds a condition to the SPA fallback rule so /{path} (and everything under it) is not answered with index.html: the app or a real file there handles it."
            ),
        });
    }
    if let Some(exts) = mime_extensions(typed) {
        let types: Vec<(String, &str)> = exts.iter().map(|e| (e.clone(), mime_type(e).unwrap_or("application/octet-stream"))).collect();
        let unknown: Vec<&str> = exts.iter().filter(|e| mime_type(e).is_none()).map(String::as_str).collect();
        let title = format!(
            "MIME type{} {}",
            if types.len() > 1 { "s:" } else { ":" },
            types.iter().map(|(e, m)| format!(".{e} {m}")).collect::<Vec<_>>().join(", ")
        );
        let note = if unknown.is_empty() {
            "A <remove> and a <mimeMap> in <staticContent> for each, so IIS serves the files instead of answering 404.".to_string()
        } else {
            format!(
                "Not a type Sightframe knows: .{} gets application/octet-stream (a download). Change mimeType if the browser should show it.",
                unknown.join(", .")
            )
        };
        out.push(Choice {
            key: format!("mime:{}", exts.join(",")),
            label: format!(".{}.mime", exts.join(".")),
            title,
            note,
        });
    }
    out
}

/// The extensions of a `.mp4.mime` command being typed: `mp4.mime`,
/// `mp4.webm.mi`, or a bare `mp4` when it is a known type.
fn mime_extensions(typed: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = typed.split('.').collect();
    let ok = |e: &&str| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric());
    let exts: Vec<&str> = match parts.as_slice() {
        [one] if mime_type(one).is_some() && matching(one).is_empty() => vec![*one],
        [exts @ .., last] if !exts.is_empty() && !last.is_empty() && "mime".starts_with(last) => exts.to_vec(),
        // `.mp4.` while typing the rest.
        [exts @ .., last] if !exts.is_empty() && last.is_empty() => exts.to_vec(),
        _ => return None,
    };
    exts.iter().all(ok).then(|| exts.iter().map(|e| e.to_ascii_lowercase()).collect())
}

/// The MIME type IIS should send for a file extension (without the dot).
pub fn mime_type(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "oga" | "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "json" | "map" => "application/json",
        "jsonld" => "application/ld+json",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "txt" | "log" | "md5" | "sha1" | "sha256" | "sha512" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "vtt" => "text/vtt",
        "ics" => "text/calendar",
        "yaml" | "yml" => "application/yaml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "gz" => "application/gzip",
        "apk" => "application/vnd.android.package-archive",
        "glb" => "model/gltf-binary",
        "gltf" => "model/gltf+json",
        _ => return None,
    })
}

/// A starting web.config, typed as `!core` (or picked from the list `!`
/// opens) in an empty file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    Core,
    Framework,
    Static,
    Spa,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TemplateInfo {
    pub name: &'static str,
    pub template: Template,
    pub title: &'static str,
    pub note: &'static str,
}

pub const TEMPLATES: &[TemplateInfo] = &[
    TemplateInfo {
        name: "core",
        template: Template::Core,
        title: "ASP.NET Core (in-process)",
        note: "What dotnet publish writes: the ASP.NET Core Module runs the app's .dll, settings kept from child applications. Needs the ASP.NET Core Hosting Bundle on the server.",
    },
    TemplateInfo {
        name: "framework",
        template: Template::Framework,
        title: "ASP.NET on .NET Framework 4.8",
        note: "compilation and httpRuntime for 4.8; the pool runs .NET CLR v4.0.",
    },
    TemplateInfo {
        name: "static",
        template: Template::Static,
        title: "Static site",
        note: "MIME types IIS lacks (.woff2, .webmanifest, .json). The pool can be No Managed Code.",
    },
    TemplateInfo {
        name: "spa",
        template: Template::Spa,
        title: "Single-page app (Angular, React, Vue)",
        note: "The static site, plus a URL Rewrite rule sending unknown paths to index.html (files, folders and /api/ left alone). Needs URL Rewrite. In a sub-application, change url=\"/\" to its path.",
    },
];

/// The template being typed in an otherwise empty file (`!`, `!co`,
/// `!webconfig`): the whole text's range and what follows the `!`.
pub fn template_typed(src: &str) -> Option<(Range<usize>, String)> {
    let t = src.trim();
    let word = t.strip_prefix('!')?;
    if !word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.') {
        return None;
    }
    Some((0..src.len(), word.to_ascii_lowercase()))
}

/// The templates for what was typed after `!`; `!webconfig` (or the start
/// of it) lists them all.
pub fn template_choices(typed: &str) -> Vec<&'static TemplateInfo> {
    if "webconfig".starts_with(typed) || typed == "web.config" {
        return TEMPLATES.iter().collect();
    }
    TEMPLATES.iter().filter(|t| t.name.starts_with(typed)).collect()
}

/// The text of a template. `app`: the ASP.NET Core app's assembly name
/// (`Contoso.Api`), when known. `nl`: the line ending.
pub fn template(t: Template, app: Option<&str>, nl: &str) -> String {
    let mime = [
        "      <staticContent>",
        "        <remove fileExtension=\".woff2\" />",
        "        <mimeMap fileExtension=\".woff2\" mimeType=\"font/woff2\" />",
        "        <remove fileExtension=\".webmanifest\" />",
        "        <mimeMap fileExtension=\".webmanifest\" mimeType=\"application/manifest+json\" />",
        "        <remove fileExtension=\".json\" />",
        "        <mimeMap fileExtension=\".json\" mimeType=\"application/json\" />",
        "      </staticContent>",
    ];
    let mut lines: Vec<String> = vec!["<?xml version=\"1.0\" encoding=\"utf-8\"?>".into(), "<configuration>".into()];
    match t {
        Template::Core => {
            let app = app.filter(|a| !a.is_empty()).unwrap_or("App");
            let app = app.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
            lines.extend(
                [
                    "  <location path=\".\" inheritInChildApplications=\"false\">".to_string(),
                    "    <system.webServer>".into(),
                    "      <handlers>".into(),
                    "        <add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" />".into(),
                    "      </handlers>".into(),
                    format!("      <aspNetCore processPath=\"dotnet\" arguments=\".\\{app}.dll\" stdoutLogEnabled=\"false\" stdoutLogFile=\".\\logs\\stdout\" hostingModel=\"inprocess\" />"),
                    "    </system.webServer>".into(),
                    "  </location>".into(),
                ],
            );
        }
        Template::Framework => lines.extend(
            [
                "  <system.web>",
                "    <compilation targetFramework=\"4.8\" />",
                "    <httpRuntime targetFramework=\"4.8\" />",
                "  </system.web>",
                "  <system.webServer>",
                "    <modules runAllManagedModulesForAllRequests=\"false\" />",
                "  </system.webServer>",
            ]
            .map(String::from),
        ),
        Template::Static | Template::Spa => {
            lines.push("  <system.webServer>".into());
            lines.extend(mime.iter().map(|l| l[2..].to_string()));
            if t == Template::Spa {
                lines.extend(
                    [
                        "    <rewrite>",
                        "      <rules>",
                        "        <rule name=\"SPA fallback\" stopProcessing=\"true\">",
                        "          <match url=\".*\" />",
                        "          <conditions logicalGrouping=\"MatchAll\">",
                        "            <add input=\"{REQUEST_FILENAME}\" matchType=\"IsFile\" negate=\"true\" />",
                        "            <add input=\"{REQUEST_FILENAME}\" matchType=\"IsDirectory\" negate=\"true\" />",
                        "            <add input=\"{REQUEST_URI}\" pattern=\"^/api/\" negate=\"true\" />",
                        "          </conditions>",
                        "          <action type=\"Rewrite\" url=\"/\" />",
                        "        </rule>",
                        "      </rules>",
                        "    </rewrite>",
                    ]
                    .map(String::from),
                );
            }
            lines.push("  </system.webServer>".into());
        }
    }
    lines.push("</configuration>".into());
    lines.join(nl) + nl
}

/// The result of running a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The whole new text.
    pub text: String,
    /// The one span of the old text that changed, and what replaces it
    /// (the command line's removal included).
    pub range: Range<usize>,
    pub replacement: String,
    /// Where the caret goes in the new text: where the command line was.
    pub caret: usize,
    /// Whether anything besides the command line changed.
    pub changed: bool,
}

/// Run command `name`, typed on the line `line` of `src` (as `typed_at`
/// returns it).
pub fn run(src: &str, name: &str, line: Range<usize>) -> Result<Applied, String> {
    // A command alone on its line takes the whole line with it, so no blank
    // line is left where it was typed.
    let line = whole_line(src, line);
    // Without the command line: that is what the edits are made on.
    let mut base = src.to_string();
    base.replace_range(line.clone(), "");
    let at = line.start;
    let edits = match name {
        "noinherit" => {
            return finish(src, &line, &base, crate::webconfig::exclude_from_children(&base)?.unwrap_or_else(|| base.clone()));
        }
        _ => plan(&base, name, at)?,
    };
    let text = crate::Fix { label: String::new(), edits }.apply(&base);
    finish(src, &line, &base, text)
}

/// `cmd` widened to its whole line (and the line break) when nothing else
/// is on that line.
fn whole_line(src: &str, cmd: Range<usize>) -> Range<usize> {
    let start = src[..cmd.start].rfind('\n').map_or(0, |i| i + 1);
    let end = src[cmd.end..].find('\n').map_or(src.len(), |i| cmd.end + i + 1);
    if src[start..cmd.start].trim().is_empty() && src[cmd.end..end].trim().is_empty() {
        start..end
    } else {
        cmd
    }
}

/// The single changed span between `src` and the result, and the caret.
fn finish(src: &str, line: &Range<usize>, base: &str, text: String) -> Result<Applied, String> {
    let changed = text != base;
    let prefix = src.bytes().zip(text.bytes()).take_while(|(a, b)| a == b).count();
    let prefix = floor_boundary(src, floor_boundary(&text, prefix));
    let max_suffix = (src.len() - prefix).min(text.len() - prefix);
    let suffix = src.bytes().rev().zip(text.bytes().rev()).take(max_suffix).take_while(|(a, b)| a == b).count();
    let mut s = suffix;
    while s > 0 && !(src.is_char_boundary(src.len() - s) && text.is_char_boundary(text.len() - s)) {
        s -= 1;
    }
    let range = prefix..src.len() - s;
    let replacement = text[prefix..text.len() - s].to_string();
    // The caret stays where the command line started; edits before it in
    // the file shift it.
    let shift = shift_before(base, &text, line.start);
    let caret = (line.start as isize + shift).clamp(0, text.len() as isize) as usize;
    let caret = floor_boundary(&text, caret);
    Ok(Applied { text, range, replacement, caret, changed })
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// How far `offset` in `base` moved in `text`: the length change of
/// everything before it (the two agree up to their first difference).
fn shift_before(base: &str, text: &str, offset: usize) -> isize {
    let prefix = base.bytes().zip(text.bytes()).take_while(|(a, b)| a == b).count();
    if offset <= prefix {
        return 0;
    }
    // Changes start before `offset`: the text after them is the same, so
    // the shift is the length difference measured from the end.
    let from_end = base.len() - offset;
    let suffix = base.bytes().rev().zip(text.bytes().rev()).take_while(|(a, b)| a == b).count();
    if from_end <= suffix {
        text.len() as isize - base.len() as isize
    } else {
        0
    }
}

/// An insertion, as a chain of elements under `<configuration>` (created
/// where missing) and lines to put inside the last one.
struct Add {
    chain: Vec<&'static str>,
    lines: Vec<String>,
    /// After the existing children instead of before them.
    last: bool,
}

fn plan(src: &str, name: &str, at: usize) -> Result<Vec<Edit>, String> {
    let els = elements(src).ok_or("web.config does not parse; fix its errors first")?;
    if !els.iter().any(|e| e.name == "configuration" && e.parents.is_empty()) {
        return Err("No <configuration> element: is this a web.config?".into());
    }
    let has = |name: &str, parent: &str, key: &str, value: &str| {
        els.iter().any(|e| {
            e.name == name && e.parent() == parent && e.attr(key).is_some_and(|v| v.eq_ignore_ascii_case(value))
        })
    };
    let core = els.iter().any(|e| e.name == "aspNetCore");
    let mut adds: Vec<Add> = Vec::new();
    let mut edits: Vec<Edit> = Vec::new();
    let arm = if name.starts_with("mime:") {
        "mime:"
    } else if name.starts_with("exclude:") {
        "exclude:"
    } else {
        name
    };
    match arm {
        "put" => {
            if !has("remove", "modules", "name", "WebDAVModule") {
                adds.push(Add { chain: vec!["system.webServer", "modules"], lines: vec![r#"<remove name="WebDAVModule" />"#.into()], last: false });
            }
            let mut handlers = Vec::new();
            if !has("remove", "handlers", "name", "WebDAV") {
                handlers.push(r#"<remove name="WebDAV" />"#.to_string());
            }
            // Classic ASP.NET: the server's extensionless handler allows
            // GET, HEAD, POST and DEBUG only.
            if !core && !has("add", "handlers", "name", "ExtensionlessUrlHandler-Integrated-4.0") {
                handlers.push(r#"<remove name="ExtensionlessUrlHandler-Integrated-4.0" />"#.into());
                handlers.push(r#"<add name="ExtensionlessUrlHandler-Integrated-4.0" path="*." verb="*" type="System.Web.Handlers.TransferRequestHandler" preCondition="integratedMode,runtimeVersionv4.0" />"#.into());
            }
            if !handlers.is_empty() {
                adds.push(Add { chain: vec!["system.webServer", "handlers"], lines: handlers, last: false });
            }
        }
        "https" => {
            let present = els.iter().any(|e| e.name == "add" && e.attr("input").is_some_and(|v| v.eq_ignore_ascii_case("{HTTPS}")));
            if !present {
                adds.push(Add {
                    chain: vec!["system.webServer", "rewrite", "rules"],
                    lines: vec![
                        "<rule name=\"HTTPS redirect\" stopProcessing=\"true\">\n  <match url=\"(.*)\" />\n  <conditions>\n    <add input=\"{HTTPS}\" pattern=\"off\" ignoreCase=\"true\" />\n  </conditions>\n  <action type=\"Redirect\" url=\"https://{HTTP_HOST}/{R:1}\" redirectType=\"Permanent\" />\n</rule>".into(),
                    ],
                    last: false,
                });
            }
        }
        "exclude:" => {
            let path = name.trim_start_matches("exclude:").trim_matches('/');
            let rule = els
                .iter()
                .find(|e| e.name == "rule" && e.attr("name").is_some_and(|n| n.eq_ignore_ascii_case("SPA fallback")))
                .ok_or("No single-page app rule here: run .spa first, then .exclude")?;
            let conditions = els
                .iter()
                .find(|e| e.name == "conditions" && e.start > rule.start && e.start < rule.content_end)
                .ok_or("The SPA fallback rule has no <conditions>")?;
            let pattern = format!("^/{}(/|$)", regex_escape(path));
            let present = els.iter().any(|e| {
                e.name == "add"
                    && e.start > conditions.start
                    && e.start < conditions.content_end
                    && e.attr("pattern").is_some_and(|p| p.eq_ignore_ascii_case(&pattern) || p.eq_ignore_ascii_case(&format!("^/{path}/")))
            });
            if !present {
                let pattern = pattern.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
                edits.push(insert_last(src, conditions, &[format!(r#"<add input="{{REQUEST_URI}}" pattern="{pattern}" negate="true" />"#)]));
            }
        }
        "spa" => {
            if !has("rule", "rules", "name", "SPA fallback") {
                adds.push(Add {
                    chain: vec!["system.webServer", "rewrite", "rules"],
                    lines: vec![
                        "<rule name=\"SPA fallback\" stopProcessing=\"true\">\n  <match url=\".*\" />\n  <conditions logicalGrouping=\"MatchAll\">\n    <add input=\"{REQUEST_FILENAME}\" matchType=\"IsFile\" negate=\"true\" />\n    <add input=\"{REQUEST_FILENAME}\" matchType=\"IsDirectory\" negate=\"true\" />\n    <add input=\"{REQUEST_URI}\" pattern=\"^/api/\" negate=\"true\" />\n  </conditions>\n  <action type=\"Rewrite\" url=\"/\" />\n</rule>".into(),
                    ],
                    // After an HTTPS redirect: this rule stops processing.
                    last: true,
                });
            }
        }
        "headers" => {
            let mut lines = Vec::new();
            if !has("remove", "customHeaders", "name", "X-Powered-By") {
                lines.push(r#"<remove name="X-Powered-By" />"#.to_string());
            }
            for (header, value) in [
                ("X-Content-Type-Options", "nosniff"),
                ("X-Frame-Options", "SAMEORIGIN"),
                ("Referrer-Policy", "strict-origin-when-cross-origin"),
            ] {
                if !has("add", "customHeaders", "name", header) {
                    lines.push(format!(r#"<remove name="{header}" />"#));
                    lines.push(format!(r#"<add name="{header}" value="{value}" />"#));
                }
            }
            if !lines.is_empty() {
                adds.push(Add { chain: vec!["system.webServer", "httpProtocol", "customHeaders"], lines, last: false });
            }
        }
        "upload" => {
            const BYTES: u64 = 100 * 1024 * 1024;
            match els.iter().find(|e| e.name == "requestLimits" && e.parent() == "requestFiltering") {
                Some(el) => {
                    let now = el.attr("maxAllowedContentLength").and_then(|v| v.parse::<u64>().ok());
                    if now.is_none_or(|n| n < BYTES) {
                        edits.push(set_attr(src, el, "maxAllowedContentLength", &BYTES.to_string()));
                    }
                }
                None => adds.push(Add {
                    chain: vec!["system.webServer", "security", "requestFiltering"],
                    lines: vec![format!(r#"<requestLimits maxAllowedContentLength="{BYTES}" />"#)],
                    last: false,
                }),
            }
            if !core {
                // Classic ASP.NET's own limit, in KB.
                const KB: u64 = 100 * 1024;
                match els.iter().find(|e| e.name == "httpRuntime" && e.parent() == "system.web") {
                    Some(el) => {
                        let now = el.attr("maxRequestLength").and_then(|v| v.parse::<u64>().ok());
                        if now.is_none_or(|n| n < KB) {
                            edits.push(set_attr(src, el, "maxRequestLength", &KB.to_string()));
                        }
                    }
                    None => adds.push(Add { chain: vec!["system.web"], lines: vec![format!(r#"<httpRuntime maxRequestLength="{KB}" />"#)], last: false }),
                }
            }
        }
        "stdout" => {
            let el = els
                .iter()
                .find(|e| e.name == "aspNetCore")
                .ok_or("No <aspNetCore> element: stdout logging is for ASP.NET Core sites")?;
            if !el.attr("stdoutLogEnabled").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                edits.push(set_attr(src, el, "stdoutLogEnabled", "true"));
            }
            if el.attr("stdoutLogFile").is_none_or(|v| v.trim().is_empty()) {
                edits.push(set_attr(src, el, "stdoutLogFile", ".\\logs\\stdout"));
            }
        }
        "mime" | "mime:" => {
            let list: Vec<(String, String)> = match name.strip_prefix("mime:") {
                Some(exts) => exts
                    .split(',')
                    .filter(|e| !e.is_empty())
                    .map(|e| (format!(".{e}"), mime_type(e).unwrap_or("application/octet-stream").to_string()))
                    .collect(),
                None => [("woff2", "font/woff2"), ("webmanifest", "application/manifest+json"), ("json", "application/json")]
                    .iter()
                    .map(|(e, m)| (format!(".{e}"), m.to_string()))
                    .collect(),
            };
            let mut lines = Vec::new();
            for (ext, mime) in list {
                if !has("mimeMap", "staticContent", "fileExtension", &ext) {
                    lines.push(format!(r#"<remove fileExtension="{ext}" />"#));
                    lines.push(format!(r#"<mimeMap fileExtension="{ext}" mimeType="{mime}" />"#));
                }
            }
            if !lines.is_empty() {
                adds.push(Add { chain: vec!["system.webServer", "staticContent"], lines, last: false });
            }
        }
        other => return Err(format!(".{other} is not a web.config command")),
    }
    edits.extend(resolve(src, &els, at, adds)?);
    // Two edits at one place would apply in either order: they never
    // overlap here (attribute edits touch start tags, insertions follow
    // them), but keep a stable order.
    edits.sort_by_key(|e| (e.range.start, e.range.end));
    Ok(edits)
}

/// Turn the insertions into edits: walk each chain from `<configuration>`
/// (from the `<system.webServer>` holding `at` when there are several),
/// create what is missing, and merge insertions into the same element.
fn resolve(src: &str, els: &[Elem], at: usize, adds: Vec<Add>) -> Result<Vec<Edit>, String> {
    let root = els.iter().find(|e| e.name == "configuration" && e.parents.is_empty()).ok_or("No <configuration> element")?;
    let (_, unit) = style(src);
    // Target element (by start offset) → (first, last) blocks.
    let mut groups: Vec<(usize, Vec<String>, Vec<String>)> = Vec::new();
    for add in adds {
        let mut cur = root;
        let mut rest: &[&str] = &add.chain;
        if rest.first() == Some(&"system.webServer")
            && let Some(ws) = web_server_at(els, at)
        {
            cur = ws;
            rest = &rest[1..];
        }
        while let Some((first, more)) = rest.split_first() {
            match child(els, cur, first) {
                Some(c) => {
                    cur = c;
                    rest = more;
                }
                None => break,
            }
        }
        // Missing elements from `rest` on: one nested block.
        let block = if rest.is_empty() {
            add.lines.clone()
        } else {
            let mut inner: Vec<String> = add.lines.clone();
            for name in rest.iter().rev() {
                let body: Vec<String> = inner.iter().map(|l| indent_block(l, &unit)).collect();
                inner = vec![format!("<{name}>\n{}\n</{name}>", body.join("\n"))];
            }
            inner
        };
        let ix = els.iter().position(|e| std::ptr::eq(e, cur)).unwrap_or(0);
        let key = els[ix].start;
        let last = add.last && rest.is_empty();
        match groups.iter_mut().find(|g| g.0 == key) {
            Some(g) => {
                if last { g.2.extend(block) } else { g.1.extend(block) }
            }
            None => groups.push((key, if last { Vec::new() } else { block.clone() }, if last { block } else { Vec::new() })),
        }
    }
    let mut edits = Vec::new();
    for (key, first, last) in groups {
        let el = els.iter().find(|e| e.start == key).expect("grouped by element");
        if !first.is_empty() && !last.is_empty() && el.self_closing {
            edits.push(insert_first(src, el, &[first, last].concat()));
            continue;
        }
        if !first.is_empty() {
            edits.push(insert_first(src, el, &first));
        }
        if !last.is_empty() {
            edits.push(insert_last(src, el, &last));
        }
    }
    Ok(edits)
}

/// A path as a regular expression: everything but letters, digits, `/`,
/// `-` and `_` escaped.
fn regex_escape(path: &str) -> String {
    let mut out = String::new();
    for c in path.chars() {
        if !(c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_')) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Indent every line of a block one step.
fn indent_block(block: &str, unit: &str) -> String {
    block.split('\n').map(|l| format!("{unit}{l}")).collect::<Vec<_>>().join("\n")
}

/// Insert `lines` as the last children of `el` (before `</el>`).
fn insert_last(src: &str, el: &Elem, lines: &[String]) -> Edit {
    if el.self_closing {
        return insert_first(src, el, lines);
    }
    let (nl, unit) = style(src);
    let indent = line_indent(src, el.start);
    let child = format!("{indent}{unit}");
    let body: String = lines.iter().map(|l| format!("{nl}{child}{}", l.replace('\n', &format!("{nl}{child}")))).collect();
    // Back over the whitespace before `</el>`, so the new lines go after
    // the last child's line and `</el>` keeps its own.
    let close = el.content_end;
    let trimmed = src[el.end..close].trim_end_matches([' ', '\t', '\r', '\n']).len() + el.end;
    Edit { range: trimmed..trimmed, text: body }
}

/// Set attribute `key` of `el`'s start tag to `value`, adding it when absent.
fn set_attr(src: &str, el: &Elem, key: &str, value: &str) -> Edit {
    let escaped = value.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    if let Some(r) = attr_value_range(src, el, key) {
        return Edit { range: r, text: escaped };
    }
    let tag = &src[el.start..el.end];
    // Before `/>` or `>`, after the last attribute.
    let close = if el.self_closing { tag.rfind("/>").unwrap_or(tag.len() - 1) } else { tag.len() - 1 };
    let mut at = el.start + close;
    while at > el.start && src.as_bytes()[at - 1].is_ascii_whitespace() {
        at -= 1;
    }
    Edit { range: at..at, text: format!(" {key}=\"{escaped}\"") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_command_alone_on_its_line_leaves_no_blank_line() {
        let src = "<configuration>\r\n  <system.webServer>\r\n  </system.webServer>\r\n  .headers\r\n</configuration>\r\n";
        let at = src.find(".headers").unwrap();
        let a = super::run(src, "headers", at..at + 8).unwrap();
        assert!(!a.text.lines().any(|l| l.trim().is_empty()), "{}", a.text);
        assert!(!a.text.contains(".headers"));
    }

    use super::*;

    const CORE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n  <location path=\".\" inheritInChildApplications=\"false\">\n    <system.webServer>\n      <handlers>\n        <add name=\"aspNetCore\" path=\"*\" verb=\"*\" modules=\"AspNetCoreModuleV2\" resourceType=\"Unspecified\" />\n      </handlers>\n      .CMD\n      <aspNetCore processPath=\"dotnet\" arguments=\".\\Api.dll\" stdoutLogEnabled=\"false\" hostingModel=\"inprocess\" />\n    </system.webServer>\n  </location>\n</configuration>\n";

    const CLASSIC: &str = "<configuration>\n  <system.web>\n    <compilation targetFramework=\"4.8\" />\n  </system.web>\n  .CMD\n</configuration>\n";

    fn go(template: &str, cmd: &str) -> Applied {
        let src = template.replace(".CMD", &format!(".{cmd}"));
        let at = src.find(&format!(".{cmd}")).unwrap();
        let (line, typed) = typed_at(&src, at + 1).unwrap();
        assert_eq!(typed, cmd);
        let a = run(&src, cmd, line).unwrap();
        // The one span really turns the old text into the new.
        let mut check = src.clone();
        check.replace_range(a.range.clone(), &a.replacement);
        assert_eq!(check, a.text);
        assert!(!a.text.contains(&format!(".{cmd}")), "the command line is gone");
        assert!(crate::xml::check(&a.text).issues.iter().all(|i| i.severity != crate::Severity::Error), "still well-formed:\n{}", a.text);
        a
    }

    #[test]
    fn put_takes_webdav_out_and_twice_changes_nothing() {
        let a = go(CORE, "put");
        assert!(a.text.contains("<modules>\n        <remove name=\"WebDAVModule\" />\n      </modules>"), "{}", a.text);
        assert!(a.text.contains("<handlers>\n        <remove name=\"WebDAV\" />\n        <add name=\"aspNetCore\""), "remove first:\n{}", a.text);
        assert!(!a.text.contains("Extensionless"), "ASP.NET Core needs no extensionless handler");
        // Again on the result: only the command line goes.
        let again = a.text.replacen("    </system.webServer>", "      .put\n    </system.webServer>", 1);
        let at = again.find(".put").unwrap();
        let (line, _) = typed_at(&again, at).unwrap();
        let b = run(&again, "put", line).unwrap();
        assert!(!b.changed);
        assert_eq!(b.text, a.text);
    }

    #[test]
    fn put_on_classic_asp_net_opens_the_extensionless_handler() {
        let a = go(CLASSIC, "put");
        assert!(a.text.contains("<system.webServer>"), "created:\n{}", a.text);
        assert!(a.text.contains("<remove name=\"ExtensionlessUrlHandler-Integrated-4.0\" />"));
        assert!(a.text.contains("verb=\"*\" type=\"System.Web.Handlers.TransferRequestHandler\""));
    }

    #[test]
    fn https_comes_before_spa() {
        let a = go(CORE, "spa");
        let src = a.text.replacen("      <aspNetCore", "      .https\n      <aspNetCore", 1);
        let at = src.find(".https").unwrap();
        let (line, _) = typed_at(&src, at).unwrap();
        let b = run(&src, "https", line).unwrap();
        let https = b.text.find("HTTPS redirect").unwrap();
        let spa = b.text.find("SPA fallback").unwrap();
        assert!(https < spa, "the redirect must run first:\n{}", b.text);
        assert_eq!(b.text.matches("<rules>").count(), 1);
    }

    #[test]
    fn headers_upload_mime_and_stdout() {
        let h = go(CORE, "headers");
        assert!(h.text.contains("<httpProtocol>\n        <customHeaders>\n          <remove name=\"X-Powered-By\" />"), "{}", h.text);
        assert!(h.text.contains("<remove name=\"X-Frame-Options\" />\n          <add name=\"X-Frame-Options\" value=\"SAMEORIGIN\" />"));
        let u = go(CLASSIC, "upload");
        assert!(u.text.contains("maxAllowedContentLength=\"104857600\""));
        assert!(u.text.contains("<httpRuntime maxRequestLength=\"102400\" />"), "{}", u.text);
        let u = go(CORE, "upload");
        assert!(!u.text.contains("httpRuntime"), "ASP.NET Core has no httpRuntime");
        let m = go(CORE, "mime");
        assert!(m.text.contains("<mimeMap fileExtension=\".woff2\" mimeType=\"font/woff2\" />"));
        let s = go(CORE, "stdout");
        assert!(s.text.contains("stdoutLogEnabled=\"true\""));
        assert!(s.text.contains("stdoutLogFile=\".\\logs\\stdout\""), "{}", s.text);
        assert!(run(&CLASSIC.replace(".CMD", ".stdout"), "stdout", typed_at(&CLASSIC.replace(".CMD", ".stdout"), CLASSIC.find(".CMD").unwrap()).unwrap().0).is_err());
    }

    #[test]
    fn noinherit_wraps_and_the_caret_stays() {
        let a = go(CLASSIC, "noinherit");
        assert!(a.text.contains("<location path=\".\" inheritInChildApplications=\"false\">"));
        assert!(a.caret <= a.text.len());
    }

    #[test]
    fn any_extension_gets_its_mime_type() {
        let c = choices("mp4");
        assert_eq!(c.last().unwrap().label, ".mp4.mime");
        assert!(c.last().unwrap().title.contains("video/mp4"));
        let c = choices("mp4.webm.mime");
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].key, "mime:mp4,webm");
        assert!(choices("xyz.mime")[0].note.contains("application/octet-stream"));
        assert!(choices("xyz").is_empty(), "an unknown bare word is no command");
        assert!(choices("pu").iter().all(|c| c.key != "mime:pu"));
        let src = CORE.replace(".CMD", ".mp4.webm.mime");
        let at = src.find(".mp4").unwrap();
        let (line, typed) = typed_at(&src, at + 1).unwrap();
        let key = &choices(&typed)[0].key;
        let a = run(&src, key, line).unwrap();
        assert!(a.text.contains("<staticContent>\n        <remove fileExtension=\".mp4\" />\n        <mimeMap fileExtension=\".mp4\" mimeType=\"video/mp4\" />\n        <remove fileExtension=\".webm\" />"), "{}", a.text);
    }

    #[test]
    fn exclude_keeps_a_path_out_of_the_spa_rule() {
        let spa = go(CORE, "spa").text;
        let with = |cmd: &str| spa.replacen("      <aspNetCore", &format!("      .{cmd}\n      <aspNetCore"), 1);
        let src = with("exclude.swagger");
        let at = src.find(".exclude").unwrap();
        let (line, typed) = typed_at(&src, at + 1).unwrap();
        let c = choices(&typed);
        assert_eq!(c[0].key, "exclude:swagger");
        let a = run(&src, &c[0].key, line).unwrap();
        assert!(
            a.text.contains("pattern=\"^/api/\" negate=\"true\" />\n              <add input=\"{REQUEST_URI}\" pattern=\"^/swagger(/|$)\" negate=\"true\" />"),
            "after the others:\n{}",
            a.text
        );
        // Nested paths, and dots escaped.
        let src = with("exclude.api/v2.1");
        let (line, typed) = typed_at(&src, src.find(".exclude").unwrap() + 1).unwrap();
        let a = run(&src, &choices(&typed)[0].key, line).unwrap();
        assert!(a.text.contains(r#"pattern="^/api/v2\.1(/|$)""#), "{}", a.text);
        // /api/ is there already.
        let src = with("exclude.api");
        let (line, typed) = typed_at(&src, src.find(".exclude").unwrap() + 1).unwrap();
        assert!(!run(&src, &choices(&typed)[0].key, line).unwrap().changed);
        // No SPA rule: says what to do.
        let src = CORE.replace(".CMD", ".exclude.swagger");
        let (line, typed) = typed_at(&src, src.find(".exclude").unwrap() + 1).unwrap();
        assert!(run(&src, &choices(&typed)[0].key, line).unwrap_err().contains(".spa first"));
    }

    #[test]
    fn templates_are_well_formed_and_name_the_app() {
        for t in TEMPLATES {
            let text = template(t.template, Some("Contoso.Api"), "\r\n");
            assert!(crate::xml::check(&text).issues.iter().all(|i| i.severity != crate::Severity::Error), "{}:\n{text}", t.name);
            assert!(!text.replace("\r\n", "").contains('\n'), "line endings kept");
        }
        assert!(template(Template::Core, Some("Contoso.Api"), "\n").contains("arguments=\".\\Contoso.Api.dll\""));
        assert!(template(Template::Spa, None, "\n").contains("SPA fallback"));
        assert_eq!(template_typed("  !co\n").unwrap().1, "co");
        assert!(template_typed("<configuration/>\n!core").is_none(), "only in an empty file");
        assert_eq!(template_choices("webconfig").len(), TEMPLATES.len());
        assert_eq!(template_choices("sp")[0].name, "spa");
    }

    #[test]
    fn only_a_line_of_its_own_is_a_command() {
        assert!(typed_at("<a>\n  .pu\n</a>", 7).is_some());
        assert!(typed_at("<a value=\".put\" />", 12).is_none());
        assert_eq!(matching("u").len(), 1);
        assert_eq!(matching("").len(), COMMANDS.len());
    }
}
