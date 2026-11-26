//! An icon per kind of file (tabs, sidebar, title bar): `{}` JSON, `</>`
//! XML, a cog for `.config`, and so on, each in its own colour. Our own small
//! SVGs, served by path next to gpui_kit's icons, so each is drawn once and
//! cached like theirs.

use std::borrow::Cow;
use std::path::Path;

use gpui_kit::component::{ActiveTheme as _, Icon, IconName};
use gpui_kit::{App, AssetSource, SharedString, Styled as _};
use np_core::FileKind;

macro_rules! svg {
    ($($body:literal),*) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#,
            $($body,)*
            "</svg>"
        )
    };
}

const ICONS: &[(&str, &str)] = &[
    ("np-icons/json.svg", svg!(
        r#"<path d="M8 3H7a2 2 0 0 0-2 2v4a2 2 0 0 1-2 2 2 2 0 0 1 2 2v4a2 2 0 0 0 2 2h1"/>"#,
        r#"<path d="M16 3h1a2 2 0 0 1 2 2v4a2 2 0 0 0 2 2 2 2 0 0 0-2 2v4a2 2 0 0 1-2 2h-1"/>"#
    )),
    ("np-icons/xml.svg", svg!(
        r#"<polyline points="8 6 2 12 8 18"/><polyline points="16 6 22 12 16 18"/><line x1="14" y1="4" x2="10" y2="20"/>"#
    )),
    ("np-icons/config.svg", svg!(
        r#"<circle cx="12" cy="12" r="3"/><circle cx="12" cy="12" r="7"/>"#,
        r#"<path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9l2.1 2.1M17 17l2.1 2.1M4.9 19.1 7 17M17 7l2.1-2.1"/>"#
    )),
    ("np-icons/yaml.svg", svg!(r#"<path d="M4 6h9M8 12h12M8 18h8"/><circle cx="4.5" cy="12" r="0.5"/><circle cx="4.5" cy="18" r="0.5"/>"#)),
    ("np-icons/log.svg", svg!(
        r#"<path d="M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9z"/><path d="M14 3v6h6"/><path d="M8 13h8M8 17h5"/>"#
    )),
    ("np-icons/sql.svg", svg!(
        r#"<ellipse cx="12" cy="5" rx="8" ry="3"/><path d="M4 5v14c0 1.7 3.6 3 8 3s8-1.3 8-3V5"/><path d="M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3"/>"#
    )),
    ("np-icons/shell.svg", svg!(r#"<polyline points="4 7 9 12 4 17"/><line x1="12" y1="17" x2="20" y2="17"/>"#)),
    ("np-icons/md.svg", svg!(
        r#"<rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 15V9l3 3 3-3v6"/><path d="M17 9v6M15 13l2 2 2-2"/>"#
    )),
    ("np-icons/keyvalue.svg", svg!(
        r#"<path d="M4 7h9M19 7h1M4 17h3M13 17h7"/><circle cx="16" cy="7" r="2.5"/><circle cx="10" cy="17" r="2.5"/>"#
    )),
    ("np-icons/table.svg", svg!(r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 10h18M3 15h18M9 4v16"/>"#)),
];

/// gpui_kit's icons, and ours under `np-icons/`.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if path == "np-icons/app-icon.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/icon-1024.png"))));
        }
        if let Some((_, svg)) = ICONS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(svg.as_bytes())));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut out = gpui_kit::assets::Assets.list(path)?;
        out.extend(ICONS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)));
        Ok(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Json,
    Xml,
    Config,
    Yaml,
    Log,
    Sql,
    Shell,
    Markdown,
    KeyValue,
    Table,
    Text,
}

fn look(name: &str, kind: FileKind) -> Look {
    let name = name.to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    match ext {
        "config" => Look::Config,
        "log" | "out" => Look::Log,
        "sql" => Look::Sql,
        "ps1" | "psm1" | "psd1" | "cmd" | "bat" | "sh" => Look::Shell,
        "md" | "markdown" => Look::Markdown,
        "env" | "ini" | "properties" | "conf" | "cfg" | "toml" => Look::KeyValue,
        "csv" | "tsv" => Look::Table,
        _ if name == ".env" || name.starts_with(".env.") => Look::KeyValue,
        _ => match kind {
            FileKind::Json => Look::Json,
            FileKind::Xml => Look::Xml,
            FileKind::Yaml => Look::Yaml,
            FileKind::Other => Look::Text,
        },
    }
}

/// The icon for a file named `name` (or an untitled one of `kind`).
pub fn file_icon(path: Option<&Path>, kind: FileKind, cx: &App) -> Icon {
    let name = path.and_then(|p| p.file_name()).map(|n| n.to_string_lossy()).unwrap_or_default();
    let t = cx.theme();
    let (file, color) = match look(&name, kind) {
        Look::Json => ("json", t.yellow),
        Look::Xml => ("xml", t.magenta),
        Look::Config => ("config", t.blue),
        Look::Yaml => ("yaml", t.red),
        Look::Log => ("log", t.muted_foreground),
        Look::Sql => ("sql", t.cyan),
        Look::Shell => ("shell", t.blue),
        Look::Markdown => ("md", t.muted_foreground),
        Look::KeyValue => ("keyvalue", t.green),
        Look::Table => ("table", t.green),
        Look::Text => return Icon::new(IconName::File).text_color(t.muted_foreground),
    };
    Icon::empty().path(format!("np-icons/{file}.svg")).text_color(color)
}

#[cfg(test)]
mod tests {
    use super::{ICONS, Look, look};
    use np_core::FileKind;

    #[test]
    fn looks_by_name_then_kind() {
        assert_eq!(look("web.config", FileKind::Xml), Look::Config);
        assert_eq!(look("NLog.config", FileKind::Xml), Look::Config);
        assert_eq!(look("appsettings.json", FileKind::Json), Look::Json);
        assert_eq!(look("site.xml", FileKind::Xml), Look::Xml);
        assert_eq!(look(".env.production", FileKind::Other), Look::KeyValue);
        assert_eq!(look("deploy.ps1", FileKind::Other), Look::Shell);
        assert_eq!(look("notes.txt", FileKind::Other), Look::Text);
    }

    #[test]
    fn every_icon_is_an_svg() {
        for (p, svg) in ICONS {
            assert!(p.starts_with("np-icons/") && p.ends_with(".svg"));
            assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"), "{p}");
        }
    }
}
