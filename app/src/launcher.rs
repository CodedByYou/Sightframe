//! The command launcher (⌘⇧P / Ctrl+Shift+P): one search box over every
//! command, the ones that fit the open file first, and generators for keys,
//! secrets and passwords. Built when it opens and dropped when it closes:
//! nothing is kept in memory in between.

use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::{IconName, WindowExt as _};
use gpui_kit::*;
use np_core::FileKind;

use crate::actions::*;
use crate::workspace::Workspace;

/// What a launcher entry does.
enum Run {
    /// An app command, as its menu item would run it.
    Action(Box<dyn Action>),
    Generate(Gen),
    /// The IIS site tab, with this application shown (appcmd id).
    IisSite { site: String, app_id: String },
    IisPool(String),
}

impl Clone for Run {
    fn clone(&self) -> Self {
        match self {
            Run::Action(a) => Run::Action(a.boxed_clone()),
            Run::Generate(g) => Run::Generate(*g),
            Run::IisSite { site, app_id } => Run::IisSite { site: site.clone(), app_id: app_id.clone() },
            Run::IisPool(p) => Run::IisPool(p.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gen {
    Guid,
    Base64Secret,
    HexKey,
    Password,
    MachineKey,
}

impl Gen {
    fn make(self) -> Result<(String, &'static str), String> {
        use np_core::secrets as s;
        Ok(match self {
            Gen::Guid => (s::guid()?, "a new GUID"),
            Gen::Base64Secret => (s::base64_secret(32)?, "a random 32-byte secret (Base64)"),
            Gen::HexKey => (s::hex_key(32)?, "a random 32-byte key (hex)"),
            Gen::Password => (s::password(24)?, "a 24-character password"),
            Gen::MachineKey => (s::machine_key()?, "a <machineKey>"),
        })
    }
}

struct Entry {
    label: SharedString,
    icon: IconName,
    keywords: &'static [&'static str],
    run: Run,
}

fn act(label: &'static str, icon: IconName, keywords: &'static [&'static str], action: impl Action) -> Entry {
    Entry { label: label.into(), icon, keywords, run: Run::Action(Box::new(action)) }
}

fn generate(label: &'static str, keywords: &'static [&'static str], g: Gen) -> Entry {
    Entry { label: label.into(), icon: IconName::Asterisk, keywords, run: Run::Generate(g) }
}

/// Which of `folders` holds `path`, the deepest one first (an application
/// below a site sits in a folder of its own, often inside the site's).
/// Compared without case and with either slash, as Windows does.
fn deepest<'a>(folders: impl Iterator<Item = (usize, &'a std::path::Path)>, path: &std::path::Path) -> Option<usize> {
    let norm = |p: &std::path::Path| {
        let s = p.to_string_lossy().replace('\\', "/").to_lowercase();
        s.trim_end_matches('/').to_string()
    };
    let file = norm(path);
    folders
        .filter_map(|(i, f)| {
            let f = norm(f);
            (!f.is_empty() && file.len() > f.len() && file.starts_with(&f) && file.as_bytes()[f.len()] == b'/')
                .then_some((f.len(), i))
        })
        .max()
        .map(|(_, i)| i)
}

/// "Open its site / pool" for a file inside an IIS application's folder.
/// Uses what the IIS tab last read: nothing is read for this, and with the
/// tab not opened yet there is nothing to offer.
fn iis_entries(ws: &Workspace, path: &std::path::Path) -> Vec<Entry> {
    let Some(v) = ws.iis_view() else { return Vec::new() };
    let Some(server) = v.server.as_ref() else { return Vec::new() };
    // Application folders, then virtual directories (`/assets` → its own
    // folder, anywhere), each with the application it belongs to.
    let mut folders: Vec<(usize, std::path::PathBuf)> =
        v.files.iter().enumerate().map(|(i, f)| (i, f.folder.clone())).collect();
    for vd in &server.vdirs {
        if let Some(i) = server.apps.iter().position(|a| a.appcmd_id() == vd.app) {
            folders.push((i, np_iis_manager::local_path(&v.source, &vd.physical_path)));
        }
    }
    let Some(ix) = deepest(folders.iter().map(|(i, f)| (*i, f.as_path())), path) else {
        return Vec::new();
    };
    let Some(app) = server.apps.get(ix) else { return Vec::new() };
    let site = ws.site_title(&app.site);
    let where_ = if app.path == "/" { String::new() } else { format!(", application {}", app.path) };
    vec![
        Entry {
            label: format!("Open Its IIS Site: {site}{where_}").into(),
            icon: IconName::Globe,
            keywords: &["iis", "site", "application", "bindings"],
            run: Run::IisSite { site: app.site.clone(), app_id: app.appcmd_id() },
        },
        Entry {
            label: format!("Open Its Application Pool: {}", app.pool).into(),
            icon: IconName::Network,
            keywords: &["iis", "pool", "recycle", "w3wp", "worker"],
            run: Run::IisPool(app.pool.clone()),
        },
    ]
}

/// The groups, for the open file (if any).
fn groups(ws: &Workspace, cx: &App) -> Vec<(&'static str, Vec<Entry>)> {
    let doc = ws.active_doc();
    let kind = doc.map(|d| d.kind);
    let web_config = doc
        .and_then(|d| d.path.as_deref())
        .and_then(|p| p.file_name())
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("web.config"));
    let has_conn = doc.is_some_and(|d| !d.conn_strings.is_empty());
    let structured = matches!(kind, Some(FileKind::Json | FileKind::Xml | FileKind::Yaml));
    let _ = cx;

    let mut out = Vec::new();
    out.push((
        if doc.is_some() { "Generate (inserted at the caret)" } else { "Generate (copied)" },
        vec![
            generate("New GUID", &["uuid", "guid", "id", "random"], Gen::Guid),
            generate("Random secret (Base64, 32 bytes)", &["jwt", "signing", "hmac", "key", "secret", "token", "random", "base64"], Gen::Base64Secret),
            generate("Random key (hex, 32 bytes)", &["key", "aes", "encryption", "random", "hex"], Gen::HexKey),
            generate("Strong password (24 characters, safe in config files)", &["password", "pwd", "random", "secret"], Gen::Password),
        ],
    ));
    // An XML element: for XML files (and the clipboard), never into a JSON
    // or YAML string.
    if !matches!(kind, Some(FileKind::Json | FileKind::Yaml)) {
        out[0].1.push(generate(
            "ASP.NET machineKey (web.config)",
            &["machinekey", "validation", "decryption", "farm", "viewstate", "forms"],
            Gen::MachineKey,
        ));
    }
    if doc.is_some() {
        let mut file = vec![
            act("Find and Replace", IconName::Search, &["search", "replace"], FindReplace),
            act("Go to Line…", IconName::ArrowRight, &["line", "jump"], GoToLine),
            act("Toggle Word Wrap", IconName::Replace, &["wrap", "lines"], ToggleWordWrap),
            act("Compare with Saved Version", IconName::Copy, &["diff", "compare", "disk"], CompareWithSaved),
            act("Compare with File…", IconName::Copy, &["diff", "compare"], CompareWithFile),
            act("Compare with Open Tab…", IconName::Copy, &["diff", "compare", "tab"], CompareWithTab),
            act("Take Snapshot…", IconName::Calendar, &["history", "checkpoint", "snapshot"], TakeSnapshot),
            act("Copy Path", IconName::Copy, &["path", "file name"], CopyPath),
            act("Copy View as Image", IconName::Copy, &["screenshot", "image", "picture", "clipboard", "capture", "snapshot"], CopyViewAsImage),
            act("Reveal in Folder", IconName::FolderOpen, &["finder", "explorer", "folder"], RevealInFolder),
        ];
        if structured {
            file.splice(
                0..0,
                [
                    act("Format Document", IconName::Replace, &["indent", "pretty", "beautify"], FormatDocument),
                    act("Fold All", IconName::ChevronUp, &["collapse", "fold"], FoldAll),
                    act("Unfold All", IconName::ChevronDown, &["expand", "unfold"], UnfoldAll),
                    act("Compare Section With…", IconName::Copy, &["diff", "section", "block"], CompareSectionWith),
                    act("Select Block for Compare", IconName::Copy, &["diff", "block", "selection"], SelectBlockForCompare),
                ],
            );
        }
        if kind == Some(FileKind::Json) {
            file.insert(1, act("Minify", IconName::Minus, &["compact", "one line"], MinifyDocument));
            file.insert(2, act("Expand Object to Lines", IconName::ChevronDown, &["expand"], ExpandNode));
            file.insert(3, act("Collapse Object to One Line", IconName::ChevronUp, &["collapse"], CollapseNode));
        }
        if matches!(kind, Some(FileKind::Json | FileKind::Xml)) {
            if has_conn {
                file.insert(0, act("Edit Connection String… (and Test connection)", IconName::Settings, &["connection", "database", "sql", "test", "ping", "dns", "port", "certificate"], EditConnectionString));
            }
            file.push(act("Add Connection String…", IconName::Plus, &["connection", "database", "sql"], AddConnectionString));
        }
        if web_config {
            file.insert(0, act("web.config Commands… (.put, .https, .spa, …)", IconName::Inspector, &["iis", "put", "https", "spa", "mime", "headers", "upload"], ShowWebConfigCommands));
        }
        out.push(("This file", file));
    }
    if let Some(path) = doc.and_then(|d| d.path.as_deref()) {
        let iis = iis_entries(ws, path);
        if !iis.is_empty() {
            out.push(("IIS (this file's application)", iis));
        }
    }
    out.push((
        "Open",
        vec![
            act("IIS Pools and Sites", IconName::Network, &["iis", "pool", "site", "recycle", "w3wp"], OpenIisManager),
            act("Windows Services", IconName::Settings2, &["service", "windows", "start", "stop"], OpenServices),
            act("Find in Folder…", IconName::Search, &["grep", "search", "files"], FindInFolder),
            act("Health Panel", IconName::CircleCheck, &["problems", "errors", "warnings"], ShowHealth),
            act("Keys Panel", IconName::Menu, &["keys", "settings", "values"], ShowKeys),
            act("Tree Panel (JSON and XML)", IconName::ChevronDown, &["tree", "outline", "structure", "object", "json", "xml"], ShowTree),
            act("Markdown Preview", IconName::Eye, &["markdown", "preview", "md", "mermaid", "diagram", "readme"], ShowPreview),
            act("History Panel", IconName::Calendar, &["snapshots", "versions"], ShowHistory),
            act("Changes (tracked folder)", IconName::RefreshCw, &["changes", "deploy", "tracked"], ShowChanges),
            act("Saved Connections…", IconName::Settings, &["library", "connection"], SavedConnections),
            act("Open Files Sidebar", IconName::PanelLeft, &["sidebar", "files"], ToggleSidebar),
        ],
    ));
    out.push((
        "Files",
        vec![
            act("New Tab", IconName::Plus, &["new", "untitled"], NewFile),
            act("Open File…", IconName::FolderOpen, &["open"], OpenFile),
            act("Open Folder…", IconName::FolderOpen, &["open", "folder"], OpenFolder),
            act("Track Folder…", IconName::FolderOpen, &["track", "checkpoint", "deploy"], TrackFolder),
            act("Save", IconName::Check, &["save"], Save),
            act("Save As…", IconName::Check, &["save"], SaveAs),
            act("Save All", IconName::Check, &["save"], SaveAll),
            act("Reopen Closed Tab", IconName::Undo, &["reopen", "closed"], ReopenClosedTab),
            act("Close Tab", IconName::Close, &["close"], CloseTab),
        ],
    ));
    // IIS, services and log tabs: the picture is under Files.
    if doc.is_none() {
        out.last_mut().expect("Files").1.push(act("Copy View as Image", IconName::Copy, &["screenshot", "image", "picture", "clipboard", "capture", "snapshot"], CopyViewAsImage));
    }
    out.push((
        "Settings",
        vec![
            act("Theme…", IconName::Palette, &["color", "theme", "dark", "light"], ChooseTheme),
            act("Toggle Light / Dark", IconName::Moon, &["dark", "light"], ToggleTheme),
            act("Toggle Read-Only Mode (IIS and services)", IconName::Inspector, &["readonly", "safe", "production", "lock"], ToggleReadOnly),
            act("Toggle Keys in Path Bar", IconName::ChevronRight, &["breadcrumb", "path"], TogglePathBarKeys),
            act("Toggle JSON Tab Snippets", IconName::Asterisk, &["tab", "snippet", "json"], ToggleJsonSnippets),
            act("Toggle web.config Commands", IconName::Asterisk, &["webconfig", "commands"], ToggleWebConfigCommands),
            act("About Sightframe", IconName::Info, &["about", "version", "help"], ShowAbout),
            act("Zoom In", IconName::Plus, &["font", "bigger"], ZoomIn),
            act("Zoom Out", IconName::Minus, &["font", "smaller"], ZoomOut),
            act("Actual Size", IconName::Maximize, &["font", "reset", "zoom"], ZoomReset),
        ],
    ));
    out
}

impl Workspace {
    /// Open the launcher.
    pub(crate) fn open_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups = groups(self, cx);
        // What each (section, row) runs, in the palette's coordinates.
        let runs: Vec<Vec<Run>> = groups.iter().map(|(_, items)| items.iter().map(|e| e.run.clone()).collect()).collect();
        let state = cx.new(|cx| CommandState::new(window, cx));
        let ws = cx.entity().downgrade();
        let built: Vec<CommandGroup> = groups
            .into_iter()
            .map(|(label, items)| {
                CommandGroup::new().label(label).items(
                    items.into_iter().map(|e| CommandItem::new().label(e.label).icon(e.icon).keywords(e.keywords.iter().copied())),
                )
            })
            .collect();
        let s2 = state.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let (ws, runs) = (ws.clone(), runs.clone());
            let mut palette = Command::new(&s2)
                .placeholder("Type a command: generate, compare, IIS, theme…")
                .max_h(px(420.))
                .bordered(false)
                .on_cancel(|window, cx| window.close_dialog(cx))
                .on_confirm(move |ix, window, cx| {
                    let Some(run) = runs.get(ix.section).and_then(|r| r.get(ix.row)).cloned() else { return };
                    window.close_dialog(cx);
                    let _ = ws.update(cx, |this, cx| this.launcher_run(run, window, cx));
                });
            for g in &built {
                palette = palette.group(g.clone());
            }
            dialog.w(px(600.)).p_0().child(palette)
        });
        state.update(cx, |s, cx| s.focus(window, cx));
        // Probe: NOTEPADPRO_PROBE_LAUNCHER=<query> types it in.
        if let Ok(q) = std::env::var("NOTEPADPRO_PROBE_LAUNCHER") {
            state.update(cx, |s, cx| s.set_query(q, window, cx));
        }
    }

    fn launcher_run(&mut self, run: Run, window: &mut Window, cx: &mut Context<Self>) {
        match run {
            Run::Action(action) => {
                // Back to the editor (or the window) first: the action goes
                // where its menu item would send it.
                match self.active_doc() {
                    Some(d) => d.editor.update(cx, |s, cx| s.focus(window, cx)),
                    None => window.focus(&self.focus_handle, cx),
                }
                window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
            }
            Run::IisSite { site, app_id } => {
                self.iis_open_site_tab(site, window, cx);
                if self.iis_view().is_some_and(|v| v.selected_app.as_deref() != Some(app_id.as_str())) {
                    self.iis_select_app(app_id, cx);
                }
            }
            Run::IisPool(pool) => {
                self.open_iis_manager(window, cx);
                if !self.settings.iis_by_pool {
                    self.settings.iis_by_pool = true;
                    self.settings_dirty = true;
                }
                self.iis_select(pool, cx);
            }
            Run::Generate(g) => match g.make() {
                Err(e) => self.notify_error(e, window, cx),
                Ok((text, what)) => match self.active_doc().map(|d| d.editor.clone()) {
                    Some(editor) => {
                        editor.update(cx, |s, cx| {
                            use gpui_kit::EntityInputHandler as _;
                            s.replace_text_in_range(None, &text, window, cx);
                            s.focus(window, cx);
                        });
                        self.notify_info(format!("Inserted {what} at the caret."), window, cx);
                    }
                    None if std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some() => {
                        // Probe runs never touch the clipboard.
                        println!("launcher generated {} chars", text.len());
                    }
                    None => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        self.notify_info(format!("Copied {what}: no file is open to insert it into."), window, cx);
                    }
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::deepest;
    use std::path::Path;

    #[test]
    fn deepest_folder_holding_the_file() {
        let folders = [Path::new(r"C:\inetpub\Api"), Path::new(r"C:\inetpub\Api\v1"), Path::new(r"C:\inetpub\Api2")];
        let at = |p: &str| deepest(folders.iter().copied().enumerate(), Path::new(p));
        assert_eq!(at(r"c:\INETPUB\api\web.config"), Some(0));
        assert_eq!(at(r"C:\inetpub\Api\v1\appsettings.json"), Some(1));
        assert_eq!(at(r"C:/inetpub/Api2/web.config"), Some(2));
        assert_eq!(at(r"C:\inetpub\Api3\web.config"), None);
        assert_eq!(at(r"C:\inetpub\Api"), None);
    }
}
