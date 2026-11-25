//! Window chrome: tab strip, open-files sidebar, path bar, banners, find
//! bar, go-to-line bar and status bar.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Editor, Input, RopeExt as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, Theme, TitleBar, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_core::{Environment, FileKind, LineEnding, Risk, TextEncoding};

use crate::actions::*;
use crate::panels::Panel;
use crate::workspace::{TabItem, Workspace};

/// Same height as the tab strip, so the sidebar header lines up with it.
const STRIP_HEIGHT: f32 = 32.;

fn sidebar_toggle(open: bool, cx: &mut Context<Workspace>) -> Button {
    Button::new("toggle-sidebar")
        .icon(if open {
            IconName::PanelLeftClose
        } else {
            IconName::PanelLeftOpen
        })
        .ghost()
        .small()
        .tooltip(if open {
            crate::actions::keys("Hide open files (⌘B)")
        } else {
            crate::actions::keys("Show open files (⌘B)")
        })
        .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
}

/// Languages offered in the status bar: (label, highlighter name, kind).
pub const LANGUAGES: [(&str, &str, FileKind); 15] = [
    ("Plain text", "text", FileKind::Other),
    ("JSON", "json", FileKind::Json),
    ("XML / .config", "xml", FileKind::Xml),
    ("YAML", "yaml", FileKind::Yaml),
    ("INI", "ini", FileKind::Other),
    ("TOML", "toml", FileKind::Other),
    ("PowerShell", "powershell", FileKind::Other),
    ("Batch (.bat, .cmd)", "batch", FileKind::Other),
    ("Shell", "bash", FileKind::Other),
    ("SQL", "sql", FileKind::Other),
    ("Markdown", "markdown", FileKind::Other),
    ("HTML / Razor", "html", FileKind::Other),
    ("CSS", "css", FileKind::Other),
    ("JavaScript", "javascript", FileKind::Other),
    ("C#", "c#", FileKind::Other),
];

/// Display name for a highlighter language.
fn language_label(syntax: &str) -> String {
    LANGUAGES
        .iter()
        .find(|(_, s, _)| s.eq_ignore_ascii_case(syntax))
        .map(|(l, _, _)| {
            l.split(" (")
                .next()
                .unwrap_or(l)
                .split(" /")
                .next()
                .unwrap_or(l)
                .to_string()
        })
        .unwrap_or_else(|| syntax.to_string())
}

pub fn risk_color(env: Environment, theme: &Theme) -> Hsla {
    match env.risk() {
        Risk::High => theme.danger,
        Risk::Medium => theme.warning,
        Risk::Low => theme.success,
    }
}

/// A compact coloured pill: red for production, amber for staging/UAT.
/// A quiet environment label: a coloured dot and the name, no box.
pub fn env_badge(env: Environment, theme: &Theme) -> Div {
    let c = risk_color(env, theme);
    h_flex()
        .flex_shrink_0()
        .gap_1()
        .items_center()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(c)
        .child(div().size(px(6.)).rounded_full().bg(c))
        .child(env.name())
}

/// A small coloured dot with the environment name on hover.
pub fn env_dot(id: impl Into<ElementId>, env: Environment, theme: &Theme) -> Stateful<Div> {
    let label = env.name();
    div()
        .id(id.into())
        .size(px(7.))
        .flex_shrink_0()
        .rounded_full()
        .bg(risk_color(env, theme))
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
}

fn kind_icon(kind: FileKind) -> IconName {
    match kind {
        FileKind::Json => IconName::FileText,
        FileKind::Xml => IconName::Settings2,
        FileKind::Yaml => IconName::FileText,
        FileKind::Other => IconName::File,
    }
}

impl Workspace {
    pub(crate) fn doc_paths(&self) -> Vec<Option<&Path>> {
        self.tabs
            .iter()
            .map(|t| match t {
                TabItem::Doc(d) => d.path.as_deref(),
                TabItem::Log(l) => Some(l.path.as_path()),
                TabItem::Compare(_) | TabItem::Iis(_) | TabItem::Search(_) => None,
            })
            .collect()
    }

    pub(crate) fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = np_core::tab_labels(&self.doc_paths());
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;

        let toggle = (!self.settings.sidebar).then(|| sidebar_toggle(false, cx));
        let ws_entity = cx.entity();
        let tabs = self.tabs.iter().enumerate().map(|(ix, t)| {
            let id = t.id();
            let (name, hint, dirty, icon, env) = match t {
                TabItem::Log(l) => {
                    let (name, folder) = labels[ix].clone();
                    (
                        name,
                        folder,
                        false,
                        IconName::FileText,
                        np_core::detect_environment(&l.path),
                    )
                }
                TabItem::Doc(d) => {
                    let (name, folder) = labels[ix].clone();
                    let name = if name.is_empty() { d.file_name() } else { name };
                    let env = d.path.as_deref().and_then(np_core::detect_environment);
                    (
                        name,
                        folder,
                        d.dirty || d.conflict_on_disk,
                        kind_icon(d.kind),
                        env,
                    )
                }
                TabItem::Compare(c) => (
                    format!("⇄ {}", c.file_name),
                    String::new(),
                    false,
                    IconName::PanelRight,
                    None,
                ),
                TabItem::Iis(_) => ("IIS".to_string(), String::new(), false, IconName::Network, None),
                TabItem::Search(_) => ("Find in Folder".to_string(), String::new(), false, IconName::Search, None),
            };
            let ws_entity = ws_entity.clone();
            Tab::new()
                .child(
                    h_flex()
                        .id(("tab-body", id as usize))
                        .gap_1p5()
                        .items_center()
                        .child(Icon::new(icon).xsmall().text_color(muted))
                        .child(name)
                        .when_some(env, |el, e| {
                            el.child(env_dot(("tab-env", id as usize), e, &theme))
                        })
                        .when(!hint.is_empty(), |el| {
                            el.child(div().text_xs().text_color(muted).child(hint))
                        })
                        .when(dirty, |el| {
                            el.child(div().text_xs().text_color(theme.warning).child("●"))
                        })
                        .context_menu(move |menu, _, cx| ws_entity.read(cx).tab_menu(id, menu, cx)),
                )
                .suffix(
                    Button::new(("close", id as usize))
                        .icon(IconName::Close)
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab_id(id, window, cx);
                        })),
                )
        });

        TabBar::new("tabs")
            .selected_index(self.active)
            .on_click(cx.listener(|this, ix: &usize, window, cx| this.activate(*ix, window, cx)))
            // With the sidebar open its header holds the toggle, in the
            // same top-left spot.
            .when_some(toggle, |bar, t| bar.prefix(t))
            .children(tabs)
            .suffix(
                h_flex()
                    .gap_1()
                    .px_1()
                    .child(
                        Button::new("new-tab")
                            .icon(IconName::Plus)
                            .ghost()
                            .small()
                            .tooltip("New file")
                            .on_click(cx.listener(|this, _, window, cx| this.new_file(window, cx))),
                    )
                    .child(
                        Button::new("open-file")
                            .icon(IconName::FolderOpen)
                            .ghost()
                            .small()
                            .tooltip("Open file or site folder…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.prompt_open(window, cx)),
                            ),
                    )
                    // Only where there is an IIS (or the demo).
                    .when(self.iis_available, |el| {
                        el.child(
                            Button::new("open-iis")
                                .icon(IconName::Network)
                                .ghost()
                                .small()
                                .selected(matches!(self.tabs.get(self.active), Some(TabItem::Iis(_))))
                                .tooltip("IIS pools and sites")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_iis_manager(window, cx)
                                })),
                        )
                    }),
            )
    }

    /// Open files grouped by their folder, so prod/Api and staging/Api sit
    /// side by side with their environment.
    pub(crate) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut groups: BTreeMap<String, (Option<PathBuf>, Vec<usize>)> = BTreeMap::new();
        let mut unsaved = Vec::new();
        let mut compares = Vec::new();
        let mut tools = Vec::new();
        for (ix, t) in self.tabs.iter().enumerate() {
            match t {
                TabItem::Log(l) => {
                    if let Some(dir) = l.path.parent() {
                        groups
                            .entry(dir.display().to_string())
                            .or_insert_with(|| (Some(dir.to_path_buf()), Vec::new()))
                            .1
                            .push(ix);
                    }
                }
                TabItem::Doc(d) => match d.path.as_deref().and_then(Path::parent) {
                    Some(dir) => {
                        let key = dir.display().to_string();
                        groups
                            .entry(key)
                            .or_insert_with(|| (Some(dir.to_path_buf()), Vec::new()))
                            .1
                            .push(ix);
                    }
                    None => unsaved.push(ix),
                },
                TabItem::Compare(_) => compares.push(ix),
                TabItem::Iis(_) | TabItem::Search(_) => tools.push(ix),
            }
        }
        let item = |ix: usize, cx: &mut Context<Self>| -> AnyElement {
            let t = &self.tabs[ix];
            let active = ix == self.active;
            let (name, dirty, icon) = match t {
                TabItem::Log(l) => (
                    l.path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    false,
                    IconName::FileText,
                ),
                TabItem::Doc(d) => (
                    d.file_name(),
                    d.dirty || d.conflict_on_disk,
                    kind_icon(d.kind),
                ),
                TabItem::Compare(c) => (format!("⇄ {}", c.file_name), false, IconName::PanelRight),
                TabItem::Iis(_) => ("IIS".to_string(), false, IconName::Network),
                TabItem::Search(_) => ("Find in Folder".to_string(), false, IconName::Search),
            };
            let id = t.id();
            h_flex()
                .id(("side-item", id as usize))
                .group("side-item")
                .h(px(26.))
                .pl_5()
                .pr_1()
                .gap_1p5()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .when(active, |el| {
                    el.bg(theme.sidebar_accent)
                        .text_color(theme.sidebar_accent_foreground)
                })
                .when(!active, |el| {
                    el.hover(|s| s.bg(theme.sidebar_accent.opacity(0.5)))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(ix) = this.index_of(id) {
                        this.activate(ix, window, cx);
                    }
                }))
                .child(Icon::new(icon).xsmall().text_color(theme.muted_foreground))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(name),
                )
                .when(dirty, |el| {
                    el.child(div().text_xs().text_color(theme.warning).child("●"))
                })
                .child(
                    div()
                        .invisible()
                        .group_hover("side-item", |s| s.visible())
                        .child(
                            Button::new(("side-close", id as usize))
                                .icon(IconName::Close)
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.close_tab_id(id, window, cx);
                                })),
                        ),
                )
                .into_any_element()
        };

        let header =
            |label: String, env: Option<Environment>, full: Option<PathBuf>, key: usize| {
                let tip = full.map(|p| np_core::display_path(&p)).unwrap_or_default();
                h_flex()
                    .id(("side-group", key))
                    .h(px(24.))
                    .px_1p5()
                    .mt_1()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .when(!tip.is_empty(), |el| {
                        el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    .child(Icon::new(IconName::Folder).xsmall())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(label),
                    )
                    .when_some(env, |el, e| el.child(env_badge(e, &theme)))
            };

        let mut list = v_flex().px_1().pb_2();
        for (gi, (dir, members)) in groups.values().enumerate() {
            // Last two folders, e.g. prod/Api; the tooltip has the full path.
            let label = dir
                .as_deref()
                .map(|d| {
                    let mut parts: Vec<String> = d
                        .components()
                        .rev()
                        .take(2)
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect();
                    parts.reverse();
                    parts.join(std::path::MAIN_SEPARATOR_STR)
                })
                .unwrap_or_default();
            let env = dir
                .as_deref()
                .and_then(|d| np_core::detect_environment(&d.join("x")));
            list = list.child(header(label, env, dir.clone(), gi));
            for &ix in members {
                list = list.child(item(ix, cx));
            }
        }
        if !unsaved.is_empty() {
            list = list.child(header("Unsaved".into(), None, None, 10_000));
            for ix in unsaved {
                list = list.child(item(ix, cx));
            }
        }
        if !compares.is_empty() {
            list = list.child(header("Comparisons".into(), None, None, 10_001));
            for ix in compares {
                list = list.child(item(ix, cx));
            }
        }
        if !tools.is_empty() {
            list = list.child(header("Tools".into(), None, None, 10_002));
            for ix in tools {
                list = list.child(item(ix, cx));
            }
        }

        let folders = crate::extras::render_folders(self, cx);
        let scroll = v_flex()
            .id("sidebar")
            .size_full()
            .overflow_y_scroll()
            .text_sm()
            .text_color(theme.sidebar_foreground)
            .child(
                h_flex()
                    .h(px(STRIP_HEIGHT))
                    .flex_shrink_0()
                    .px_1()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.tab_bar)
                    .child(sidebar_toggle(true, cx))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(format!("Open files · {}", self.tabs.len())),
                    ),
            )
            .child(list)
            .children(folders);
        div()
            .relative()
            .w(px(self.settings.sidebar_width))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(scroll)
            .child(
                gpui_kit::component::resizable::resize_handle::<_, crate::extras::ResizeSidebar>(
                    "sidebar-edge",
                    Axis::Horizontal,
                )
                .inside(gpui_kit::component::resizable::HandleEdge::Trailing)
                .on_drag(crate::extras::ResizeSidebar, |drag, _, _, cx| {
                    cx.new(|_| drag.clone())
                }),
            )
    }

    /// Breadcrumb for the active file. The folder that tells it apart from
    /// same-named open files is highlighted; production gets a red edge.
    /// Our own title bar (Windows; `crate::custom_titlebar`): the menus, the
    /// window title and the caption buttons, in the theme's colours. Windows
    /// still snaps, maximizes on double click and shows Snap Layouts, since
    /// the bar and buttons answer its hit tests (gpui_kit's TitleBar).
    pub(crate) fn render_title_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu_bar = self.menu_bar.clone()?;
        // The menus take clicks; the rest of the bar drags the window. On
        // Windows a press inside the drag area becomes a window move unless
        // something in front blocks it, so the menus sit in a blocking box
        // that is only as wide as they are (estimated from the labels).
        let names: Vec<String> = crate::actions::menus(true).iter().map(|m| m.name.to_string()).collect();
        let menus_width: f32 = names.iter().map(|n| n.chars().count() as f32 * 7.2 + 18.).sum::<f32>()
            + 4. * names.len().saturating_sub(1) as f32;
        let theme = cx.theme();
        Some(
            TitleBar::new()
                .child(
                    h_flex()
                        .h_full()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .id("title-bar-menus")
                                .h_full()
                                .flex_shrink_0()
                                .w(px(menus_width))
                                .occlude()
                                .child(menu_bar),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_center()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(self.window_title.clone()),
                        )
                        // Balances the menus against the three caption buttons
                        // (34 px each) so the title sits in the middle.
                        .child(div().flex_shrink(1.).w(px((menus_width - 102.).max(0.)))),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn render_path_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme().clone();
        let bar = || {
            h_flex()
                .h(px(30.))
                .px_3()
                .gap_1()
                .items_center()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.tab_bar)
                .text_xs()
                .text_color(theme.muted_foreground)
        };
        let (path, name) = match self.tabs.get(self.active)? {
            TabItem::Doc(d) => (d.path.clone(), d.file_name()),
            TabItem::Log(l) => (
                Some(l.path.clone()),
                l.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            TabItem::Compare(_) | TabItem::Iis(_) | TabItem::Search(_) => return None,
        };
        let Some(path) = path else {
            return Some(bar().child("Untitled — not saved yet").into_any_element());
        };

        let paths = self.doc_paths();
        let labels = np_core::tab_labels(&paths);
        let hint_len = labels[self.active]
            .1
            .split(std::path::MAIN_SEPARATOR)
            .filter(|s| !s.is_empty())
            .count();
        let segs = np_core::breadcrumb(&path);
        let decider = (hint_len > 0).then(|| segs.len().saturating_sub(1 + hint_len));
        let siblings: Vec<(usize, String)> = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(ix, t)| match t {
                TabItem::Doc(d)
                    if ix != self.active
                        && d.path.is_some()
                        && d.file_name().eq_ignore_ascii_case(&name) =>
                {
                    Some((ix, labels[ix].1.clone()))
                }
                _ => None,
            })
            .collect();
        let env = np_core::detect_environment(&path);

        // Long paths: the root, then the last four folders and the file.
        let keep: Vec<usize> = if segs.len() > 6 {
            std::iter::once(0)
                .chain(segs.len() - 5..segs.len())
                .collect()
        } else {
            (0..segs.len()).collect()
        };
        let mut crumbs = h_flex()
            .gap_0p5()
            .items_center()
            .flex_1()
            .min_w_0()
            .overflow_hidden();
        let mut prev: Option<usize> = None;
        for &i in &keep {
            if let Some(p) = prev {
                crumbs = crumbs.child(
                    div()
                        .px_0p5()
                        .text_color(theme.muted_foreground.opacity(0.6))
                        .child(if i > p + 1 { "/ … /" } else { "/" }),
                );
            }
            prev = Some(i);
            let seg = &segs[i];
            let is_file = i + 1 == segs.len();
            let seg_path = seg.path.clone();
            let mut el = div()
                .id(("crumb", i))
                .px_1()
                .py_0p5()
                .rounded(px(4.))
                .whitespace_nowrap()
                .child(seg.name.clone());
            if is_file {
                el = el
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground);
            } else {
                el = el
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary_hover).text_color(theme.foreground))
                    .on_click(move |_, _, cx| cx.reveal_path(&seg_path));
                if Some(i) == decider {
                    // The folder that tells same-named files apart: quietly
                    // emphasised, not boxed.
                    el = el
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .bg(theme.secondary);
                }
            }
            crumbs = crumbs.child(el);
        }

        let mut row = bar()
            .when_some(env, |el, e| {
                el.child(div().pr_1().child(env_badge(e, &theme)))
            })
            .child(crumbs);
        for (ix, hint) in siblings {
            let other_env = match &self.tabs[ix] {
                TabItem::Doc(d) => d.path.as_deref().and_then(np_core::detect_environment),
                _ => None,
            };
            row = row.child(
                Button::new(("sibling", ix))
                    .ghost()
                    .xsmall()
                    .tooltip("Switch to the other file with this name")
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child("⇄")
                            .when_some(other_env, |el, e| el.child(env_badge(e, &theme)))
                            .child(hint),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)),
                    ),
            );
        }
        Some(
            row.child(
                Button::new("copy-path")
                    .icon(IconName::Copy)
                    .ghost()
                    .xsmall()
                    .tooltip("Copy full path")
                    .on_click(cx.listener(|this, _, window, cx| this.copy_path(window, cx))),
            )
            .child(
                Button::new("reveal")
                    .label("Reveal")
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(|this, _, _, cx| this.reveal(cx))),
            )
            .into_any_element(),
        )
    }

    pub(crate) fn render_conflict_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let doc = self.active_doc()?;
        if !doc.conflict_on_disk {
            return None;
        }
        let theme = cx.theme();
        Some(
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .bg(theme.warning.opacity(0.15))
                .border_b_1()
                .border_color(theme.warning)
                .text_sm()
                .child(Icon::new(IconName::TriangleAlert).small().text_color(theme.warning))
                .child(div().flex_1().child(
                    "Changed on disk by another program while you have unsaved edits. The disk version is saved in History.",
                ))
                .child(
                    Button::new("conf-compare")
                        .label("Compare")
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.compare_with_saved(window, cx))),
                )
                .child(
                    Button::new("conf-reload")
                        .label("Use disk version")
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.reload_active_from_disk(window, cx))),
                )
                .child(
                    Button::new("conf-keep")
                        .label("Keep mine")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(d) = this.active_doc_mut() {
                                d.conflict_on_disk = false;
                            }
                            cx.notify();
                        })),
                ),
        )
    }

    /// Find / replace as a floating widget in the editor's top-right corner
    /// (like VS Code), so it never pushes the text down.
    pub(crate) fn render_find_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.find.visible || self.active_doc().is_none() {
            return None;
        }
        let theme = cx.theme().clone();
        let f = &self.find;
        let toggle = |id: &'static str, label: &'static str, tip: &'static str, on: bool| {
            Button::new(id)
                .label(label)
                .xsmall()
                .ghost()
                .selected(on)
                .tooltip(tip)
        };
        let status_color = if f.error.is_some() {
            theme.danger
        } else if f.matches.is_empty() && !f.find_input.read(cx).value().is_empty() {
            theme.warning
        } else {
            theme.muted_foreground
        };

        let find_row = h_flex()
            .gap_0p5()
            .items_center()
            .child(div().w(px(250.)).child(Input::new(&f.find_input).small()))
            .child(
                toggle("find-case", "Aa", "Match case", f.case_sensitive).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.find.case_sensitive = !this.find.case_sensitive;
                        this.refresh_find(cx);
                    },
                )),
            )
            .child(
                toggle("find-word", "ab|", "Whole word", f.whole_word).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.find.whole_word = !this.find.whole_word;
                        this.refresh_find(cx);
                    },
                )),
            )
            .child(
                toggle("find-regex", ".*", "Regular expression", f.regex).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.find.regex = !this.find.regex;
                        this.refresh_find(cx);
                    },
                )),
            )
            .child(
                div()
                    .w(px(78.))
                    .px_1()
                    .text_xs()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(status_color)
                    .child(f.status()),
            )
            .child(
                Button::new("find-prev")
                    .icon(IconName::ChevronUp)
                    .ghost()
                    .xsmall()
                    .tooltip("Previous (⇧Enter)")
                    .on_click(cx.listener(|this, _, window, cx| this.find_step(false, window, cx))),
            )
            .child(
                Button::new("find-next")
                    .icon(IconName::ChevronDown)
                    .ghost()
                    .xsmall()
                    .tooltip("Next (Enter)")
                    .on_click(cx.listener(|this, _, window, cx| this.find_step(true, window, cx))),
            )
            .child(
                Button::new("find-close")
                    .icon(IconName::Close)
                    .ghost()
                    .xsmall()
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            );

        let replace_row = f.replace_visible.then(|| {
            h_flex()
                .gap_0p5()
                .items_center()
                .child(
                    div()
                        .w(px(250.))
                        .child(Input::new(&f.replace_input).small()),
                )
                .child(
                    Button::new("replace-one")
                        .label("Replace")
                        .xsmall()
                        .ghost()
                        .tooltip("Replace this match (Enter in the field)")
                        .on_click(cx.listener(|this, _, window, cx| this.replace_one(window, cx))),
                )
                .child(
                    Button::new("replace-all")
                        .label("All")
                        .xsmall()
                        .ghost()
                        .tooltip("Replace all matches (one undo step)")
                        .on_click(cx.listener(|this, _, window, cx| this.replace_all(window, cx))),
                )
        });

        Some(
            div().absolute().top_1().right_5().child(
                h_flex()
                    .key_context("FindBar")
                    .on_action(
                        cx.listener(|this, _: &CloseFind, window, cx| this.close_find(window, cx)),
                    )
                    .items_start()
                    .gap_0p5()
                    .p_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .shadow_md()
                    .child(
                        Button::new("find-toggle-replace")
                            .icon(if f.replace_visible {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .ghost()
                            .xsmall()
                            .tooltip(crate::actions::keys("Toggle replace (⌘⌥F)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.find.replace_visible = !this.find.replace_visible;
                                cx.notify();
                            })),
                    )
                    .child(v_flex().gap_1().child(find_row).children(replace_row)),
            ),
        )
    }

    /// A small floating bar at the top of the editor, jumping as you type.
    pub(crate) fn render_goto_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.goto.visible {
            return None;
        }
        let doc = self.active_doc()?;
        let theme = cx.theme();
        let state = doc.editor.read(cx);
        let total = state.text().lines_len();
        let current = state.cursor_position().line as usize + 1;
        let hint = match self.parse_goto(cx) {
            Some((l, _)) if l >= total => format!("Last line is {total}"),
            Some((l, c)) if c > 0 => format!("Line {}, column {}", l + 1, c + 1),
            Some((l, _)) => format!("Line {} of {total}", l + 1),
            None => format!("Current line {current} of {total} · Enter to jump, Esc to cancel"),
        };
        Some(
            div()
                .absolute()
                .top_2()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .key_context("GoToBar")
                        .on_action(cx.listener(|this, _: &CloseGoTo, window, cx| {
                            this.close_goto(false, window, cx)
                        }))
                        .w(px(360.))
                        .p_1p5()
                        .gap_1()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .shadow_lg()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .pl_1()
                                        .text_sm()
                                        .text_color(theme.muted_foreground)
                                        .child("Go to"),
                                )
                                .child(
                                    div().flex_1().child(
                                        Input::new(&self.goto.input).small().appearance(false),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .px_1()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(hint),
                        ),
                ),
        )
    }

    pub(crate) fn render_main(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let main = self.render_main_inner(window, cx);
        let Some(TabItem::Doc(d)) = self.tabs.get(self.active) else {
            return main;
        };
        // The editor knows which squiggle the mouse is on (it updates that
        // before this outer handler runs); show its message next to the
        // pointer, like a tooltip, so the Health panel isn't needed for it.
        let editor = d.editor.clone();
        let fixes: Vec<(String, String)> = d
            .report
            .as_ref()
            .map(|r| r.issues.iter().filter_map(|i| Some((i.message.clone(), i.fix.as_ref()?.label.clone()))).collect())
            .unwrap_or_default();
        let card = self.hover_issue.clone().map(|(message, severity, at)| {
            let fix = fixes.iter().find(|(m, _)| m.as_str() == message.as_ref()).map(|(_, l)| l.clone());
            use gpui_kit::component::highlighter::DiagnosticSeverity as S;
            let theme = cx.theme();
            let (icon, color, label) = match severity {
                S::Error => (IconName::CircleX, theme.danger, "Error"),
                S::Warning => (IconName::TriangleAlert, theme.warning, "Warning"),
                S::Info => (IconName::Info, theme.info, "Info"),
                _ => (IconName::Info, theme.muted_foreground, "Note"),
            };
            deferred(
                anchored()
                    .position(point(at.x + px(12.), at.y + px(18.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        v_flex()
                            .max_w(px(460.))
                            .p_2()
                            .gap_1()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.popover)
                            .text_color(theme.popover_foreground)
                            .shadow_md()
                            .font_family(theme.font_family.clone())
                            .text_sm()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(Icon::new(icon).xsmall().text_color(color))
                                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(color).child(label)),
                            )
                            .child(message)
                            .when_some(fix, |el, label| {
                                el.child(
                                    div()
                                        .pt_1()
                                        .text_xs()
                                        .text_color(theme.primary)
                                        .child(format!("Fix: {label} ({})", crate::actions::keys("⌘."))),
                                )
                            }),
                    ),
            )
            .with_priority(2)
        });
        div()
            .size_full()
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let now = editor.read(cx).hovered_diagnostic().map(|d| (d.diagnostic.message.clone(), d.diagnostic.severity));
                let before = this.hover_issue.as_ref().map(|(m, s, _)| (m.clone(), *s));
                match now {
                    Some((message, severity)) => {
                        // Follow the pointer only for a new problem, so the
                        // card stays put while reading it.
                        if before.as_ref() != Some(&(message.clone(), severity)) {
                            this.hover_issue = Some((message, severity, e.position));
                            cx.notify();
                        }
                    }
                    None if before.is_some() => {
                        this.hover_issue = None;
                        cx.notify();
                    }
                    None => {}
                }
            }))
            .child(main)
            .children(card)
            .into_any_element()
    }

    fn render_main_inner(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.tabs.get(self.active) {
            Some(TabItem::Log(l)) => crate::logview::render_log(self, l, window, cx),
            Some(TabItem::Doc(d)) => Editor::new(&d.editor)
                .context_menu(|menu, _, _| {
                    use gpui_kit::component::input::{Copy, Cut, Paste, SelectAll};
                    menu.menu("Cut", Box::new(Cut))
                        .menu("Copy", Box::new(Copy))
                        .menu("Paste", Box::new(Paste))
                        .menu("Select All", Box::new(SelectAll))
                        .separator()
                        .menu("Format Document", Box::new(FormatDocument))
                        .menu("Expand Object to Lines", Box::new(ExpandNode))
                        .menu("Collapse Object to One Line", Box::new(CollapseNode))
                        .separator()
                        .menu("Fold All", Box::new(FoldAll))
                        .menu("Unfold All", Box::new(UnfoldAll))
                        .separator()
                        .menu("Find and Replace", Box::new(FindReplace))
                        .menu("Compare with Saved Version", Box::new(CompareWithSaved))
                })
                .bordered(false)
                .p_0()
                .h(relative(1.))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(self.editor_font_size(cx))
                .into_any_element(),
            Some(TabItem::Compare(c)) => {
                crate::panels::render_compare(self, c, cx).into_any_element()
            }
            Some(TabItem::Iis(v)) => crate::iis_ui::render_iis(self, v, cx),
            Some(TabItem::Search(v)) => crate::folder_search::render_folder_search(v, cx),
            None => div().into_any_element(),
        }
    }

    /// Status bar: health and panel switches on the left, cursor and file
    /// format menus (opening upward) on the right.
    pub(crate) fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut bar = StatusBar::new();
        let Some(doc) = self.active_doc() else {
            if let Some(l) = self.active_log() {
                bar = bar.left(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "Large-file viewer · read-only · {}",
                            l.file.encoding().label()
                        )),
                );
            }
            return bar;
        };
        let open = self.settings.panel;
        let panel_button =
            |id: &'static str, panel: Panel, content: AnyElement, tip: &'static str| {
                Button::new(id)
                    .ghost()
                    .xsmall()
                    .selected(open == Some(panel))
                    .tooltip(tip)
                    .child(content)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_panel(panel, cx)))
            };

        let (health_label, health_color) = match &doc.report {
            None => ("Plain text".to_string(), theme.muted_foreground),
            Some(r) if r.errors() > 0 => (format!("✕ {} error(s)", r.errors()), theme.danger),
            Some(r) if r.warnings() > 0 => {
                (format!("⚠ {} warning(s)", r.warnings()), theme.warning)
            }
            Some(_) => (format!("✓ Valid {}", doc.kind.label()), theme.success),
        };
        let has_issues = doc.report.as_ref().is_some_and(|r| !r.issues.is_empty());
        bar = bar.left(
            Button::new("sb-health")
                .ghost()
                .xsmall()
                .selected(open == Some(Panel::Health))
                .tooltip(if has_issues {
                    crate::actions::keys("Jump to the next problem (the Health panel lists them all: ⌘⇧M)")
                } else {
                    crate::actions::keys("Health (⌘⇧M)")
                })
                .child(div().text_color(health_color).child(health_label))
                .on_click(cx.listener(|this, _, window, cx| this.next_issue(window, cx))),
        );
        if matches!(doc.kind, FileKind::Json | FileKind::Xml) {
            bar = bar.left(
                Button::new("sb-format")
                    .ghost()
                    .xsmall()
                    .label("Format")
                    .tooltip("Format document (⌥⇧F)")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(FormatDocument), cx)),
            );
        }
        if doc.kind != FileKind::Other {
            let keys = if doc.keys != crate::document::Keys::Built {
                "Keys".to_string()
            } else if self.layers.is_some() {
                format!("Keys {} · layered", doc.entries.len())
            } else {
                format!("Keys {}", doc.entries.len())
            };
            bar = bar.left(panel_button(
                "sb-keys",
                Panel::Keys,
                div().child(keys).into_any_element(),
                crate::actions::keys("Keys and effective settings (⌘⇧O)"),
            ));
        }
        if doc.path.is_some() {
            bar = bar.left(panel_button(
                "sb-history",
                Panel::History,
                div()
                    .child(format!("History {}", self.history_list.len()))
                    .into_any_element(),
                crate::actions::keys("Versions of this file (⌘⇧Y)"),
            ));
            let changes = match &self.track {
                Some(t) if t.changes.is_empty() => "Changes".to_string(),
                Some(t) => format!("Changes {}", t.changes.len()),
                None => "Track folder".to_string(),
            };
            bar = bar.left(panel_button(
                "sb-changes",
                Panel::Changes,
                div().child(changes).into_any_element(),
                crate::actions::keys("Tracked folder: changes, checkpoints, restore, blame (⌘⇧K)"),
            ));
            bar = bar.left(panel_button(
                "sb-iis",
                Panel::Iis,
                div().child("IIS").into_any_element(),
                crate::actions::keys("Log folders and permissions (⌘⇧I)"),
            ));
        }
        if doc.lossy {
            bar = bar.left(
                div()
                    .id("sb-lossy")
                    .text_xs()
                    .text_color(theme.warning)
                    .child("Invalid bytes")
                    .tooltip(|window, cx| {
                        Tooltip::new(
                            "Some bytes are not valid in this encoding and show as \u{FFFD}. Reopen with another encoding to keep them.",
                        )
                        .build(window, cx)
                    }),
            );
        }
        if doc.mixed_line_endings {
            bar = bar.left(
                div()
                    .text_xs()
                    .text_color(theme.warning)
                    .child("Mixed line endings"),
            );
        }

        let state = doc.editor.read(cx);
        let pos = state.cursor_position();
        let sel = state.selected_range();
        let sel_label = if sel.is_empty() {
            String::new()
        } else {
            if sel.len() > 256 * 1024 {
                format!(" ({} KB selected)", sel.len() / 1024)
            } else {
                let chars = state.text().slice(sel).to_string().chars().count();
                format!(" ({chars} selected)")
            }
        };
        let lang = state.language_name().to_string();
        let encoding = doc.encoding;
        let eol = doc.line_ending;
        let has_path = doc.path.is_some();
        let wrap = self.settings.wrap;
        let ws = cx.entity().downgrade();
        let font_menu = {
            let ws = ws.clone();
            let size = self.editor_font_size(cx).as_f32().round() as i32;
            Button::new("font-size")
                .ghost()
                .xsmall()
                .label(format!("{size}px"))
                .tooltip(crate::actions::keys("Text size (⌘+ / ⌘− / ⌘0)"))
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    menu = menu.label("Text size");
                    for s in [10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24] {
                        let ws = ws.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{s}px"))
                                .checked(s == size)
                                .on_click(move |_, _, cx| {
                                    let _ = ws.update(cx, |this, cx| {
                                        this.settings.font_size = Some(s as f32);
                                        this.settings.save();
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    let ws = ws.clone();
                    menu.separator()
                        .item(PopupMenuItem::new("Reset to theme default").on_click(
                            move |_, _, cx| {
                                let _ = ws.update(cx, |this, cx| this.zoom(0., cx));
                            },
                        ))
                })
        };
        let highlight_off = doc.highlight_off;
        let language_menu = {
            let ws = ws.clone();
            // A large file's language is still known (checks run); only the
            // colouring is off.
            let shown = if highlight_off {
                np_core::highlight_language(doc.path.as_deref(), doc.kind).to_string()
            } else {
                lang.clone()
            };
            let current = shown.clone();
            Button::new("language")
                .ghost()
                .xsmall()
                .label(if highlight_off {
                    format!("{} · no colours", language_label(&shown))
                } else {
                    language_label(&shown)
                })
                .tooltip(if highlight_off {
                    "Large file: syntax colouring is off to save memory"
                } else {
                    "Language: highlighting and checks"
                })
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    if highlight_off {
                        let ws = ws.clone();
                        menu = menu
                            .item(
                                PopupMenuItem::new(
                                    "Turn on colouring (uses ~20× the file size in memory)",
                                )
                                .on_click(move |_, _, cx| {
                                    let _ = ws.update(cx, |this, cx| this.enable_highlighting(cx));
                                }),
                            )
                            .separator();
                    }
                    menu = menu.label("Language");
                    for (label, syntax, kind) in LANGUAGES {
                        let ws = ws.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(current.eq_ignore_ascii_case(syntax))
                                .on_click(move |_, _, cx| {
                                    let _ = ws
                                        .update(cx, |this, cx| this.set_language(syntax, kind, cx));
                                }),
                        );
                    }
                    menu
                })
        };

        let encoding_menu = {
            let ws = ws.clone();
            Button::new("encoding")
                .ghost()
                .xsmall()
                .label(encoding.label())
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    menu = menu.label("Save with encoding");
                    for e in TextEncoding::ALL {
                        let ws = ws.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{}  —  {}", e.label(), e.hint()))
                                .checked(e == encoding)
                                .on_click(move |_, _, cx| {
                                    let _ = ws.update(cx, |this, cx| this.set_encoding(e, cx));
                                }),
                        );
                    }
                    if has_path {
                        menu = menu.separator().label("Reopen with encoding");
                        for e in TextEncoding::ALL {
                            let ws = ws.clone();
                            menu = menu.item(PopupMenuItem::new(e.label()).on_click(
                                move |_, window, cx| {
                                    let _ = ws.update(cx, |this, cx| {
                                        this.reopen_with_encoding(e, window, cx)
                                    });
                                },
                            ));
                        }
                    }
                    menu
                })
        };
        let eol_menu = {
            let ws = ws.clone();
            Button::new("eol")
                .ghost()
                .xsmall()
                .label(eol.label())
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    menu = menu.label("Line endings");
                    for e in LineEnding::ALL {
                        let ws = ws.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{}  —  {}", e.label(), e.hint()))
                                .checked(e == eol)
                                .on_click(move |_, _, cx| {
                                    let _ = ws.update(cx, |this, cx| this.set_line_ending(e, cx));
                                }),
                        );
                    }
                    menu
                })
        };
        let wrap_menu = {
            let ws = ws.clone();
            let label = match wrap {
                None => "Wrap: auto",
                Some(true) => "Wrap: on",
                Some(false) => "Wrap: off",
            };
            Button::new("wrap")
                .ghost()
                .xsmall()
                .label(label)
                .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                    menu = menu.label("Word wrap (⌥Z)");
                    for (choice, text) in [
                        (None, "Auto — wrap when the editor is narrow"),
                        (Some(true), "Always wrap"),
                        (Some(false), "Never wrap"),
                    ] {
                        let ws = ws.clone();
                        menu =
                            menu.item(PopupMenuItem::new(text).checked(choice == wrap).on_click(
                                move |_, _, cx| {
                                    let _ = ws.update(cx, |this, cx| this.set_wrap(choice, cx));
                                },
                            ));
                    }
                    menu
                })
        };

        bar.right(
            Button::new("goto")
                .ghost()
                .xsmall()
                .label(format!(
                    "Ln {}, Col {}{sel_label}",
                    pos.line + 1,
                    pos.character + 1
                ))
                .tooltip("Go to line (Ctrl+G)")
                .on_click(
                    cx.listener(|_, _, window, cx| window.dispatch_action(Box::new(GoToLine), cx)),
                ),
        )
        .right(language_menu)
        .right(font_menu)
        .right(encoding_menu)
        .right(eol_menu)
        .right(wrap_menu)
    }
}
