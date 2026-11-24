//! Smaller workspace features: sidebar folders, welcome screen and recent
//! files, theme picker, font zoom, resizable edges, tab context menu and
//! Windows Explorer integration.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_track::Rules;

use crate::workspace::{TabItem, Workspace};

/// A tab-menu action.
type TabAction = Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

// ----- folders ---------------------------------------------------------------------

pub struct FolderView {
    pub root: PathBuf,
    /// Relative paths of the config/text files inside (same allowlist as
    /// tracking).
    pub files: Vec<String>,
    pub collapsed: bool,
}

const FOLDER_FILE_LIMIT: usize = 500;

fn list(root: &Path) -> Vec<String> {
    np_track::list_files(root, &Rules::default(), FOLDER_FILE_LIMIT)
}

/// Drag payloads for the two resizable edges.
#[derive(Clone)]
pub struct ResizeSidebar;
#[derive(Clone)]
pub struct ResizePanel;

impl Render for ResizeSidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}
impl Render for ResizePanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub const MIN_SIDE: f32 = 160.;
pub const MAX_SIDE: f32 = 640.;

impl Workspace {
    /// Restore the folders remembered from last time.
    /// Restore the folders remembered from last time (listed in the
    /// background by `refresh_folders`).
    pub(crate) fn restore_folders(&mut self, cx: &mut Context<Self>) {
        self.folders = self
            .settings
            .folders
            .iter()
            .map(PathBuf::from)
            .map(|root| FolderView {
                files: Vec::new(),
                root,
                collapsed: false,
            })
            .collect();
        self.refresh_folders(cx);
    }

    /// Show a folder's config files in the sidebar (dropping a folder, File ▸
    /// Open Folder…, or passing a folder on the command line).
    pub(crate) fn add_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let folder = np_core::clean_path(&folder);
        if !self.folders.iter().any(|f| f.root == folder) {
            self.folders.push(FolderView {
                files: Vec::new(),
                root: folder.clone(),
                collapsed: false,
            });
            self.refresh_folders(cx);
            self.settings.folders = self
                .folders
                .iter()
                .map(|f| f.root.display().to_string())
                .collect();
            self.settings.save();
        }
        if !self.settings.sidebar {
            self.settings.sidebar = true;
            self.settings.save();
        }
        cx.notify();
    }

    pub(crate) fn remove_folder(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.folders.retain(|f| f.root != root);
        self.settings.folders = self
            .folders
            .iter()
            .map(|f| f.root.display().to_string())
            .collect();
        self.settings.save();
        cx.notify();
    }

    /// Re-list folder contents and the tracked-folder list, off the UI
    /// thread. Runs on the watcher tick and when a folder is added.
    pub(crate) fn refresh_folders(&mut self, cx: &mut Context<Self>) {
        if self.folders_scanning {
            return;
        }
        self.folders_scanning = true;
        let roots: Vec<PathBuf> = self.folders.iter().map(|f| f.root.clone()).collect();
        let store = self.track_store.clone();
        cx.spawn(async move |this, cx| {
            let (listed, tracked) = cx
                .background_spawn(async move {
                    let listed: Vec<(PathBuf, Vec<String>)> = roots
                        .into_iter()
                        .map(|r| {
                            let f = list(&r);
                            (r, f)
                        })
                        .collect();
                    let tracked = store
                        .map(|s| np_track::Tracker::tracked_roots(&s))
                        .unwrap_or_default();
                    (listed, tracked)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.folders_scanning = false;
                let mut changed = this.tracked_roots != tracked;
                this.tracked_roots = tracked;
                for (root, files) in listed {
                    if let Some(f) = this.folders.iter_mut().find(|f| f.root == root)
                        && f.files != files
                    {
                        f.files = files;
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Open Folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for p in paths {
                    this.add_folder(p, cx);
                }
            });
        })
        .detach();
    }

    // ----- theme ---------------------------------------------------------------------

    pub(crate) fn set_theme(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        crate::theme::apply(name.as_deref(), cx);
        self.settings.theme = name;
        self.settings.save();
        cx.notify();
    }

    pub(crate) fn theme_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity();
        let themes = crate::theme::list(cx);
        let current = self.settings.theme.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme().clone();
            let row = |id: ElementId,
                       label: String,
                       selected: bool,
                       choice: Option<String>,
                       ws: Entity<Workspace>| {
                Button::new(id)
                    .ghost()
                    .small()
                    .w_full()
                    .selected(selected)
                    .label(label)
                    .on_click(move |_, _, cx| {
                        let choice = choice.clone();
                        ws.update(cx, |this, cx| this.set_theme(choice, cx));
                    })
            };
            let mut light = v_flex().gap_0p5().flex_1();
            let mut dark = v_flex().gap_0p5().flex_1();
            for (i, (name, is_dark)) in themes.iter().enumerate() {
                let selected = current.as_deref() == Some(name.as_ref());
                let b = row(
                    ("theme", i).into(),
                    name.to_string(),
                    selected,
                    Some(name.to_string()),
                    ws.clone(),
                );
                if *is_dark {
                    dark = dark.child(b);
                } else {
                    light = light.child(b);
                }
            }
            let heading = |t: &str| {
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(t.to_string())
            };
            dialog.title("Theme").w(px(520.)).child(
                v_flex()
                    .gap_3()
                    .child(row(
                        "theme-system".into(),
                        "NotePad Pro (follows system light/dark)".into(),
                        current.is_none(),
                        None,
                        ws.clone(),
                    ))
                    .child(
                        h_flex()
                            .gap_4()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(heading("LIGHT"))
                                    .child(light),
                            )
                            .child(v_flex().flex_1().gap_1().child(heading("DARK")).child(dark)),
                    ),
            )
        });
    }

    // ----- font size -------------------------------------------------------------------

    pub(crate) fn editor_font_size(&self, cx: &App) -> Pixels {
        self.settings
            .font_size
            .map(px)
            .unwrap_or(cx.theme().mono_font_size)
    }

    pub(crate) fn zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        let now = self.editor_font_size(cx).as_f32();
        let next = if delta == 0. {
            None
        } else {
            Some((now + delta).clamp(8., 32.))
        };
        self.settings.font_size = next;
        self.settings.save();
        cx.notify();
    }

    // ----- welcome ------------------------------------------------------------------------

    /// Shown over an empty Untitled tab: quick actions, recent files and a
    /// drop hint. Typing (the editor keeps focus) makes it go away.
    pub(crate) fn render_welcome(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let doc = self.active_doc()?;
        if doc.path.is_some() || doc.dirty || doc.editor.read(cx).text().len() > 0 {
            return None;
        }
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let action = |id: &'static str, icon: IconName, label: &'static str, keys: &'static str| {
            h_flex()
                .id(id)
                .w(px(340.))
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(theme.secondary_hover))
                .child(Icon::new(icon).small().text_color(muted))
                .child(div().flex_1().text_sm().child(label))
                .child(div().text_xs().text_color(muted).child(keys))
        };
        let mut recent = v_flex().gap_0p5().w(px(340.));
        let entries: Vec<PathBuf> = self
            .settings
            .recent
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .take(8)
            .collect();
        for (i, p) in entries.iter().enumerate() {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let folder = p.parent().map(np_core::display_path).unwrap_or_default();
            let env = np_core::detect_environment(p);
            let path = p.clone();
            recent = recent.child(
                h_flex()
                    .id(("recent", i))
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_path(path.clone(), window, cx);
                    }))
                    .child(div().text_sm().child(name))
                    .when_some(env, |el, e| el.child(crate::chrome::env_badge(e, &theme)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(folder),
                    ),
            );
        }
        let has_recent = !entries.is_empty();

        Some(
            div()
                .id("welcome")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .pt(px(72.))
                .bg(theme.background)
                // Clicking the empty space starts typing in the editor.
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(doc) = this.active_doc() {
                        let editor = doc.editor.clone();
                        editor.update(cx, |s, cx| s.focus(window, cx));
                    }
                }))
                .child(
                    v_flex()
                        .gap_6()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("NotePad Pro"))
                                .child(div().text_sm().text_color(muted).child(
                                    "Start typing, or open a config file. Everything stays on this machine.",
                                )),
                        )
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(action("w-open", IconName::FolderOpen, "Open file…", "⌘O").on_click(
                                    cx.listener(|this, _, window, cx| this.prompt_open(window, cx)),
                                ))
                                .child(action("w-folder", IconName::Folder, "Open folder…", "").on_click(
                                    cx.listener(|this, _, window, cx| this.open_folder_dialog(window, cx)),
                                ))
                                .child(action("w-track", IconName::Inbox, "Track a site folder…", "").on_click(
                                    cx.listener(|this, _, window, cx| this.track_folder_dialog(window, cx)),
                                ))
                                .child(action("w-theme", IconName::Palette, "Choose theme…", "").on_click(
                                    cx.listener(|this, _, window, cx| this.theme_dialog(window, cx)),
                                )),
                        )
                        .when(has_recent, |el| {
                            el.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .px_3()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(muted)
                                            .child("RECENT"),
                                    )
                                    .child(recent),
                            )
                        })
                        .child(div().px_3().text_xs().text_color(muted).child(
                            "Tip: drop files or a site folder anywhere in this window.",
                        )),
                )
                .into_any_element(),
        )
    }

    // ----- tab context menu ------------------------------------------------------------

    pub(crate) fn tab_menu(&self, id: u64, menu: PopupMenu, cx: &App) -> PopupMenu {
        let ws = self.weak.clone();
        let path = self.doc(id).and_then(|d| d.path.clone());
        let is_doc = self.doc(id).is_some();
        let _ = cx;
        let item = |label: &str, f: TabAction| {
            let ws = ws.clone();
            PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
                let _ = ws.update(cx, |this, cx| f(this, window, cx));
            })
        };
        let mut menu = menu
            .item(item(
                "Close",
                Box::new(move |this, window, cx| this.close_tab_id(id, window, cx)),
            ))
            .item(item(
                "Close others",
                Box::new(move |this, window, cx| {
                    // Close everything saved; unsaved tabs stay open (one
                    // save prompt per tab would stack dialogs).
                    let others: Vec<u64> = this
                        .tabs
                        .iter()
                        .filter(|t| t.id() != id)
                        .filter(|t| !matches!(t, TabItem::Doc(d) if d.dirty))
                        .map(TabItem::id)
                        .collect();
                    let kept = this.tabs.len() - 1 - others.len();
                    for o in others {
                        this.close_tab_id(o, window, cx);
                    }
                    if kept > 0 {
                        this.notify_info(
                            format!("{kept} tab(s) with unsaved changes were left open."),
                            window,
                            cx,
                        );
                    }
                }),
            ))
            .item(item(
                "Close saved",
                Box::new(|this, window, cx| {
                    let clean: Vec<u64> = this
                        .tabs
                        .iter()
                        .filter(|t| {
                            matches!(t, TabItem::Compare(_))
                                || matches!(t, TabItem::Doc(d) if !d.dirty)
                        })
                        .map(TabItem::id)
                        .collect();
                    for c in clean {
                        this.close_tab_id(c, window, cx);
                    }
                }),
            ));
        if let Some(p) = path {
            let (p1, p2) = (p.clone(), p.clone());
            menu = menu
                .separator()
                .item(item(
                    "Copy full path",
                    Box::new(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(p1.display().to_string()))
                    }),
                ))
                .item(item(
                    reveal_label(),
                    Box::new(move |_, _, cx| cx.reveal_path(&p2)),
                ));
        }
        if is_doc {
            menu = menu.separator().item(item(
                "Compare with…",
                Box::new(move |this, window, cx| {
                    if let Some(ix) = this.index_of(id) {
                        this.activate(ix, window, cx);
                    }
                    this.compare_with_tab_dialog(window, cx);
                }),
            ));
        }
        menu
    }
}

fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(windows) {
        "Show in Explorer"
    } else {
        "Show in folder"
    }
}

// ----- sidebar folders section -------------------------------------------------------

pub(crate) fn render_folders(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    if ws.folders.is_empty() {
        return None;
    }
    let theme = cx.theme().clone();
    let muted = theme.muted_foreground;
    let active = ws.active_doc().and_then(|d| d.path.clone());
    let tracked = &ws.tracked_roots;
    let mut col = v_flex().px_1().pb_2();
    for (fi, f) in ws.folders.iter().enumerate() {
        let root = f.root.clone();
        let name = {
            let mut parts: Vec<String> = root
                .components()
                .rev()
                .take(2)
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            parts.reverse();
            parts.join(std::path::MAIN_SEPARATOR_STR)
        };
        let env = np_core::detect_environment(&root.join("x"));
        let is_tracked = tracked.contains(&root);
        let (r1, r2, r3) = (root.clone(), root.clone(), root.clone());
        let tip = np_core::display_path(&root);
        col = col.child(
            h_flex()
                .id(("folder", fi))
                .group("folder-head")
                .h(px(26.))
                .mt_1()
                .px_1()
                .gap_1()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(theme.sidebar_accent.opacity(0.5)))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(f) = this.folders.iter_mut().find(|f| f.root == r1) {
                        f.collapsed = !f.collapsed;
                    }
                    cx.notify();
                }))
                .child(
                    Icon::new(if f.collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    })
                    .xsmall()
                    .text_color(muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(name),
                )
                .when_some(env, |el, e| el.child(crate::chrome::env_badge(e, &theme)))
                .child(
                    div()
                        .invisible()
                        .group_hover("folder-head", |s| s.visible())
                        .child(
                            h_flex()
                                .when(!is_tracked, |el| {
                                    el.child(
                                        Button::new(("folder-track", fi))
                                            .icon(IconName::Inbox)
                                            .ghost()
                                            .xsmall()
                                            .tooltip("Track this folder (checkpoints, restore)")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.start_tracking(r2.clone(), window, cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new(("folder-close", fi))
                                        .icon(IconName::Close)
                                        .ghost()
                                        .xsmall()
                                        .tooltip("Remove from sidebar (files are not touched)")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.remove_folder(&r3, cx);
                                        })),
                                ),
                        ),
                ),
        );
        if f.collapsed {
            continue;
        }
        if f.files.is_empty() {
            col = col.child(
                div()
                    .pl_6()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child("No config or text files here."),
            );
        }
        for (i, rel) in f.files.iter().enumerate() {
            let abs = root.join(rel);
            let is_active = active.as_deref() == Some(abs.as_path());
            let (dir, file) = match rel.rsplit_once('/') {
                Some((d, n)) => (format!("{d}/"), n.to_string()),
                None => (String::new(), rel.clone()),
            };
            col = col.child(
                h_flex()
                    .id(("folder-file", fi * 10_000 + i))
                    .h(px(24.))
                    .pl_5()
                    .pr_1()
                    .gap_1()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_sm()
                    .when(is_active, |el| el.bg(theme.sidebar_accent))
                    .when(!is_active, |el| {
                        el.hover(|s| s.bg(theme.sidebar_accent.opacity(0.5)))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_path(abs.clone(), window, cx);
                    }))
                    .when(!dir.is_empty(), |el| {
                        el.child(div().text_xs().text_color(muted).child(dir))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(file),
                    ),
            );
        }
        if f.files.len() >= FOLDER_FILE_LIMIT {
            col = col.child(
                div()
                    .pl_5()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("Showing the first {FOLDER_FILE_LIMIT} files.")),
            );
        }
    }
    Some(
        v_flex()
            .child(
                div()
                    .px_2()
                    .pt_2()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child("FOLDERS"),
            )
            .child(col)
            .into_any_element(),
    )
}

// ----- Windows Explorer integration ------------------------------------------------------

/// Extensions NotePad Pro offers itself for in "Open with".
#[cfg_attr(not(windows), allow(dead_code))]
pub const WINDOWS_EXTENSIONS: [&str; 10] = [
    ".config", ".json", ".xml", ".yaml", ".yml", ".txt", ".ini", ".env", ".toml", ".log",
];

/// `reg.exe` commands that add (or with `remove`, delete) per-user Explorer
/// entries: "Open with NotePad Pro" on files and folders, and NotePad Pro in
/// the "Open with" list for config extensions. Per-user (HKCU): no admin.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_registry_commands(exe: &str, remove: bool) -> Vec<Vec<String>> {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let classes = r"HKCU\Software\Classes";
    let open_file = format!("\"{exe}\" \"%1\"");
    let open_dir = format!("\"{exe}\" \"%V\"");
    let icon = format!("\"{exe}\",0");
    let keys = [
        (
            format!(r"{classes}\*\shell\NotePadPro"),
            "Open with NotePad Pro",
            open_file.clone(),
        ),
        (
            format!(r"{classes}\Directory\shell\NotePadPro"),
            "Open folder in NotePad Pro",
            open_dir.clone(),
        ),
        (
            format!(r"{classes}\Directory\Background\shell\NotePadPro"),
            "Open folder in NotePad Pro",
            open_dir,
        ),
    ];
    let progid = format!(r"{classes}\NotePadPro.Config");
    if remove {
        let mut out: Vec<Vec<String>> = keys
            .iter()
            .map(|(k, _, _)| s(&["delete", k, "/f"]))
            .collect();
        out.push(s(&["delete", &progid, "/f"]));
        for ext in WINDOWS_EXTENSIONS {
            out.push(s(&[
                "delete",
                &format!(r"{classes}\{ext}\OpenWithProgids"),
                "/v",
                "NotePadPro.Config",
                "/f",
            ]));
        }
        return out;
    }
    let mut out = Vec::new();
    for (key, label, cmd) in &keys {
        out.push(s(&["add", key, "/ve", "/d", label, "/f"]));
        out.push(s(&["add", key, "/v", "Icon", "/d", &icon, "/f"]));
        out.push(s(&[
            "add",
            &format!(r"{key}\command"),
            "/ve",
            "/d",
            cmd,
            "/f",
        ]));
    }
    out.push(s(&[
        "add",
        &progid,
        "/ve",
        "/d",
        "Config file (NotePad Pro)",
        "/f",
    ]));
    out.push(s(&[
        "add",
        &format!(r"{progid}\DefaultIcon"),
        "/ve",
        "/d",
        &icon,
        "/f",
    ]));
    out.push(s(&[
        "add",
        &format!(r"{progid}\shell\open\command"),
        "/ve",
        "/d",
        &open_file,
        "/f",
    ]));
    for ext in WINDOWS_EXTENSIONS {
        out.push(s(&[
            "add",
            &format!(r"{classes}\{ext}\OpenWithProgids"),
            "/v",
            "NotePadPro.Config",
            "/t",
            "REG_NONE",
            "/f",
        ]));
    }
    out
}

impl Workspace {
    /// Add or remove the Explorer entries (Windows only).
    pub(crate) fn windows_explorer_integration(
        &mut self,
        remove: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(windows)]
        {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let mut failed = 0;
            for args in windows_registry_commands(&exe, remove) {
                let ok = std::process::Command::new("reg")
                    .args(&args)
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if !ok && !remove {
                    failed += 1;
                }
            }
            if failed > 0 {
                self.notify_error(format!("{failed} registry change(s) failed."), window, cx);
            } else if remove {
                self.notify_info("Removed NotePad Pro from the Explorer menu.", window, cx);
            } else {
                self.notify_info(
                    "Added “Open with NotePad Pro” to Explorer (on Windows 11 it is under “Show more options”). To make it the default for .config or .json, use Settings ▸ Default apps.",
                    window,
                    cx,
                );
            }
        }
        #[cfg(not(windows))]
        {
            let _ = remove;
            self.notify_info(
                "Explorer integration is only available on Windows.",
                window,
                cx,
            );
        }
    }

    pub(crate) fn open_default_apps(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("cmd")
                .args(["/c", "start", "", "ms-settings:defaultapps"])
                .spawn();
            let _ = (window, cx);
        }
        #[cfg(not(windows))]
        self.notify_info(
            "On macOS: select a .config or .json file in Finder, Get Info ▸ Open with ▸ NotePad Pro ▸ Change All.",
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::windows_registry_commands;

    #[test]
    fn registry_commands_are_per_user_and_quoted() {
        let add = windows_registry_commands(r"C:\Apps\notepadpro.exe", false);
        assert!(add.iter().all(|a| a[1].starts_with(r"HKCU\")));
        assert!(
            add.iter()
                .any(|a| a.contains(&r#""C:\Apps\notepadpro.exe" "%1""#.to_string()))
        );
        assert!(
            add.iter()
                .any(|a| a[1].ends_with(r"\.config\OpenWithProgids"))
        );
        let remove = windows_registry_commands(r"C:\Apps\notepadpro.exe", true);
        assert!(
            remove
                .iter()
                .all(|a| a[0] == "delete" && a.last().unwrap() == "/f")
        );
    }
}
