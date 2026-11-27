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

impl Workspace {
    pub(crate) fn doc_paths(&self) -> Vec<Option<&Path>> {
        self.tabs
            .iter()
            .map(|t| match t {
                TabItem::Doc(d) => d.path.as_deref(),
                TabItem::Log(l) => Some(l.path.as_path()),
                TabItem::Compare(_) | TabItem::Iis(_) | TabItem::IisSite { .. } | TabItem::Services(_) | TabItem::Search(_) => None,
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
                        crate::file_icons::file_icon(Some(&l.path), FileKind::Other, cx),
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
                        crate::file_icons::file_icon(d.path.as_deref(), d.kind, cx),
                        env,
                    )
                }
                TabItem::Compare(c) => (
                    format!("⇄ {}", c.file_name),
                    String::new(),
                    false,
                    Icon::new(IconName::PanelRight).text_color(muted),
                    None,
                ),
                TabItem::Iis(_) => ("IIS".to_string(), String::new(), false, Icon::new(IconName::Network).text_color(muted), None),
                TabItem::IisSite { site, .. } => (self.site_title(site), "IIS site".to_string(), false, Icon::new(IconName::Globe).text_color(muted), None),
                TabItem::Services(_) => ("Services".to_string(), String::new(), false, Icon::new(IconName::Settings).text_color(muted), None),
                TabItem::Search(_) => ("Find in Folder".to_string(), String::new(), false, Icon::new(IconName::Search).text_color(muted), None),
            };
            let ws_entity = ws_entity.clone();
            Tab::new()
                .child(
                    h_flex()
                        .id(("tab-body", id as usize))
                        .gap_1p5()
                        .items_center()
                        .child(icon.xsmall())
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
        let mut iis = Vec::new();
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
                TabItem::Iis(_) | TabItem::IisSite { .. } | TabItem::Services(_) => iis.push(ix),
                TabItem::Search(_) => tools.push(ix),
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
                    crate::file_icons::file_icon(Some(&l.path), FileKind::Other, cx),
                ),
                TabItem::Doc(d) => (
                    d.file_name(),
                    d.dirty || d.conflict_on_disk,
                    crate::file_icons::file_icon(d.path.as_deref(), d.kind, cx),
                ),
                TabItem::Compare(c) => (format!("⇄ {}", c.file_name), false, Icon::new(IconName::PanelRight).text_color(theme.muted_foreground)),
                TabItem::Iis(_) => ("IIS".to_string(), false, Icon::new(IconName::Network).text_color(theme.muted_foreground)),
                TabItem::IisSite { site, .. } => (self.site_title(site), false, Icon::new(IconName::Globe).text_color(theme.muted_foreground)),
                TabItem::Services(_) => ("Services".to_string(), false, Icon::new(IconName::Settings).text_color(theme.muted_foreground)),
                TabItem::Search(_) => ("Find in Folder".to_string(), false, Icon::new(IconName::Search).text_color(theme.muted_foreground)),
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
                .child(icon.xsmall())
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
        // The server: IIS and Windows services, always one click away on a
        // machine that has them (never opened by themselves), with the tabs
        // open from them.
        let has_iis_tab = iis.iter().any(|ix| matches!(self.tabs[*ix], TabItem::Iis(_)));
        let has_services_tab = iis.iter().any(|ix| matches!(self.tabs[*ix], TabItem::Services(_)));
        let offer_iis = self.iis_available && !has_iis_tab;
        let offer_services = self.services_available && !has_services_tab;
        if offer_iis || offer_services || !iis.is_empty() {
            list = list.child(header("Server".into(), None, None, 10_003));
            let entry = |id: &'static str, icon: IconName, label: &'static str, keys: &'static str, cx: &mut Context<Self>, open: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                h_flex()
                    .id(id)
                    .h(px(26.))
                    .pl_5()
                    .pr_1()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(theme.muted_foreground)
                    .hover(|s| s.bg(theme.sidebar_accent.opacity(0.5)))
                    .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx)))
                    .child(Icon::new(icon).xsmall())
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(div().text_xs().child(keys))
            };
            if offer_iis {
                list = list.child(entry("side-iis-open", IconName::Network, "Pools and sites", crate::actions::keys("⌘⇧I"), cx, Self::open_iis_manager));
            }
            for ix in iis.iter().copied().filter(|ix| !matches!(self.tabs[*ix], TabItem::Services(_))) {
                list = list.child(item(ix, cx));
            }
            if offer_services {
                list = list.child(entry("side-services-open", IconName::Settings, "Windows services", "", cx, Self::open_services));
            }
            for ix in iis.iter().copied().filter(|ix| matches!(self.tabs[*ix], TabItem::Services(_))) {
                list = list.child(item(ix, cx));
            }
            list = list.child(entry("side-server-info", IconName::Info, "This server", "", cx, Self::open_server_info));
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
    /// Our own title bar (`crate::own_titlebar`). Windows: the menus, the
    /// command launcher showing the window title, and the caption buttons,
    /// in the theme's colours; Windows still snaps, maximizes on double
    /// click and shows Snap Layouts, since the bar and buttons answer its hit
    /// tests (gpui_kit's TitleBar). macOS, as Xcode: the traffic lights, the
    /// file's name over its folder, and the launcher in the middle.
    pub(crate) fn render_title_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !crate::own_titlebar() {
            return None;
        }
        let Some(menu_bar) = self.menu_bar.clone() else {
            return Some(self.render_unified_title_bar(cx));
        };
        // The menus take clicks; the rest of the bar drags the window. On
        // Windows a press inside the drag area becomes a window move unless
        // something in front blocks it, so the menus sit in a blocking box
        // that is only as wide as they are (estimated from the labels).
        let names: Vec<String> = crate::actions::menus(true).iter().map(|m| m.name.to_string()).collect();
        let menus_width: f32 = names.iter().map(|n| n.chars().count() as f32 * 7.2 + 18.).sum::<f32>()
            + 4. * names.len().saturating_sub(1) as f32;
        let pill = self.launcher_pill(self.window_title.clone().into(), cx);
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
                        .child(h_flex().flex_1().min_w_0().justify_center().child(pill))
                        // Balances the menus against the three caption buttons
                        // (34 px each) so the launcher sits in the middle.
                        .child(div().flex_shrink(1.).w(px((menus_width - 102.).max(0.)))),
                )
                .into_any_element(),
        )
    }

    /// macOS: one bar for the window, as Xcode has (no separate title row).
    fn render_unified_title_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        // "● web.config — Reports — Sightframe": the name, then where.
        let t = self.window_title.as_str();
        let (dirty, t) = match t.strip_prefix("\u{25cf} ") {
            Some(rest) => (true, rest),
            None => (false, t),
        };
        let mut parts: Vec<&str> = t.split(" \u{2014} ").collect();
        if parts.last() == Some(&"Sightframe") && parts.len() > 1 {
            parts.pop();
        }
        let name = parts.first().copied().unwrap_or("Sightframe").to_string();
        let mut sub: Vec<String> = parts.iter().skip(1).map(|s| s.to_string()).collect();
        let env = match self.tabs.get(self.active) {
            Some(TabItem::Doc(d)) => d.path.as_deref().and_then(np_core::detect_environment),
            Some(TabItem::Log(l)) => np_core::detect_environment(&l.path),
            _ => None,
        };
        let icon = match self.tabs.get(self.active) {
            Some(TabItem::Doc(d)) => {
                if d.path.is_none() {
                    sub.push("Not saved yet".into());
                }
                crate::file_icons::file_icon(d.path.as_deref(), d.kind, cx)
            }
            Some(TabItem::Log(l)) => crate::file_icons::file_icon(Some(&l.path), FileKind::Other, cx),
            Some(TabItem::Iis(_) | TabItem::IisSite { .. }) => Icon::new(IconName::Network).text_color(theme.primary),
            Some(TabItem::Services(_)) => Icon::new(IconName::Settings2).text_color(theme.primary),
            Some(TabItem::Search(_)) => Icon::new(IconName::Search).text_color(theme.primary),
            Some(TabItem::Compare(_)) => Icon::new(IconName::PanelRight).text_color(theme.primary),
            None => Icon::new(IconName::File).text_color(theme.primary),
        };
        if dirty {
            sub.push("Edited".into());
        }
        let subtitle = sub.join(" \u{b7} ");
        TitleBar::new()
            .h(px(38.))
            .child(
                h_flex()
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .pr_3()
                    .gap_3()
                    .items_center()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(icon.small())
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .line_height(px(16.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .truncate()
                                                    .child(name),
                                            )
                                            .when_some(env, |el, e| el.child(env_dot("title-env", e, &theme))),
                                    )
                                    .when(!subtitle.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .line_height(px(14.))
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(subtitle),
                                        )
                                    }),
                            ),
                    )
                    .child(self.launcher_pill("Search commands".into(), cx))
                    .child(div().flex_1().min_w_0()),
            )
            .into_any_element()
    }

    /// The command launcher's button: a search field look, with its
    /// shortcut, so it is found without knowing the shortcut.
    fn launcher_pill(&self, label: SharedString, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (fg, border, bg, hover) = (theme.muted_foreground, theme.border, theme.background, theme.secondary);
        h_flex()
            .id("launcher-pill")
            // Windows: in front of the drag area, so a press is a click.
            .occlude()
            .flex_shrink_0()
            .w(px(320.))
            .h(px(24.))
            .px_2()
            .gap_2()
            .items_center()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg.opacity(0.7))
            .hover(move |s| s.bg(hover))
            .cursor_pointer()
            .text_xs()
            .text_color(fg)
            .child(Icon::new(IconName::Search).xsmall())
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(div().flex_shrink_0().opacity(0.8).child(keys("\u{2318}\u{21e7}P")))
            // The bar moves the window on a press nobody took.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, window, cx| this.open_launcher(window, cx)))
            .tooltip(|window, cx| Tooltip::new("Command Launcher: every command, and generators").build(window, cx))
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
            TabItem::Compare(_) | TabItem::Iis(_) | TabItem::IisSite { .. } | TabItem::Services(_) | TabItem::Search(_) => return None,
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

        // The key or element at the caret, after the file name.
        if let Some(TabItem::Doc(d)) = self.tabs.get(self.active)
            && self.settings.path_bar_keys
            && let Some(outline) = d.outline.clone()
        {
            crumbs = self.key_crumbs(crumbs, d.id, outline, d.editor.read(cx).cursor(), cx);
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

    /// `› Logging › LogLevel › Default` for the caret's place in the file. Each
    /// part opens a menu of its neighbours; a last `›` lists what is inside.
    fn key_crumbs(
        &self,
        mut crumbs: Div,
        doc: u64,
        outline: std::sync::Arc<np_formats::outline::Outline>,
        caret: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        /// Longer menus end with a count, not a thousand rows.
        const MENU_MAX: usize = 300;
        let theme = cx.theme().clone();
        let short = |s: String| -> String {
            if s.chars().count() > 40 {
                format!("{}\u{2026}", s.chars().take(39).collect::<String>())
            } else {
                s
            }
        };
        let sep = || {
            div()
                .px_0p5()
                .text_color(theme.muted_foreground.opacity(0.6))
                .child("\u{203a}")
        };
        let ws = cx.entity().downgrade();
        let shared = outline.clone();
        let menu_of = move |list: Vec<usize>, current: Option<usize>| {
            let (o, ws) = (shared.clone(), ws.clone());
            move |mut menu: gpui_kit::component::menu::PopupMenu, _: &mut Window, _: &mut Context<gpui_kit::component::menu::PopupMenu>| {
                for &i in list.iter().take(MENU_MAX) {
                    let (path, ws) = (o.path(i), ws.clone());
                    let label = if o.items[i].has_children { format!("{} \u{203a}", short(o.label(i))) } else { short(o.label(i)) };
                    menu = menu.item(PopupMenuItem::new(label).checked(current == Some(i)).on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.jump_to_path(doc, &path, window, cx));
                    }));
                }
                if list.len() > MENU_MAX {
                    menu = menu.label(format!("and {} more", list.len() - MENU_MAX));
                }
                menu
            }
        };
        let chain = outline.chain_at(caret);
        // Long chains: the last four parts.
        let skip = chain.len().saturating_sub(4);
        if skip > 0 {
            crumbs = crumbs.child(sep()).child(div().px_0p5().child("\u{2026}"));
        }
        for (n, &ix) in chain.iter().enumerate().skip(skip) {
            crumbs = crumbs.child(sep()).child(
                Button::new(("key-crumb", n))
                    .label(short(outline.label(ix)))
                    .xsmall()
                    .ghost()
                    .dropdown_menu(menu_of(outline.siblings(ix), Some(ix))),
            );
        }
        let inner = outline.children(chain.last().copied());
        if !inner.is_empty() {
            crumbs = crumbs.child(
                Button::new("key-crumb-inside")
                    .label("\u{203a}")
                    .xsmall()
                    .ghost()
                    .tooltip(if chain.is_empty() { "Go to a top-level key" } else { "Go to a key inside" })
                    .dropdown_menu(menu_of(inner, None)),
            );
        }
        crumbs
    }

    /// Put the caret on the key or element at `path` (as the outline writes
    /// it), found again in the current text.
    pub(crate) fn jump_to_path(&mut self, doc: u64, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.doc(doc) else { return };
        let text = d.text(cx);
        let start = match d.kind {
            FileKind::Json => np_formats::json::block_span(&text, path).map(|r| r.start),
            FileKind::Xml => np_formats::xml::element_span(&text, path).map(|r| r.start),
            FileKind::Yaml | FileKind::Other => None,
        };
        let Some(start) = start else {
            self.notify_info(format!("{path} is no longer in the file."), window, cx);
            return;
        };
        d.editor.clone().update(cx, |state, cx| {
            let pos = state.text().offset_to_position(start);
            // Open any fold hiding the target, or the caret stops at its edge.
            state.unfold_at(pos, cx);
            state.set_cursor_position(pos, window, cx);
            state.focus(window, cx);
        });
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
                    .position(at)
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
        // A gear just after the connection string the caret is on (any kind:
        // SQL Server, MySQL, PostgreSQL, Oracle, Azure, Redis, …), like a
        // lightbulb: opens the editor, with Test connection. Found in the
        // analysis' key list, so it costs one look-up per frame.
        // The line under the pointer first, else the caret's.
        let gear = {
            let row = d.editor.read(cx).text().offset_to_point(d.editor.read(cx).cursor()).row;
            d.conn_strings
                .iter()
                .find(|(p, _, _)| self.hover_conn.as_deref() == Some(p.as_str()))
                .or_else(|| d.conn_strings.iter().find(|(_, _, line)| *line == row))
                .map(|(p, span, _)| (p.clone(), span.clone()))
        }
        .and_then(|(path, span)| {
            let b = d.editor.clone().update(cx, |s, cx| {
                // After a comma that follows the value, not on top of it.
                let comma = s.text().slice(span.end..(span.end + 1).min(s.text().len())) == ",";
                let end = span.end + usize::from(comma);
                s.range_bounds(end.saturating_sub(1)..end, window, cx)
            })?;
            Some((path, b))
        })
        .map(|(path, b)| {
            let ws = cx.entity().downgrade();
            let top = b.top() + (b.size.height - px(20.)).max(px(0.)) / 2.;
            deferred(
                anchored().position(point(b.right() + px(8.), top)).child(
                    Button::new("cs-gear")
                        .icon(IconName::Settings)
                        .xsmall()
                        .ghost()
                        .tooltip("Edit this connection string, or test it (name, port, certificate)")
                        .on_click(move |_, window, cx| {
                            let _ = ws.update(cx, |this, cx| this.edit_connection_string(Some(path.clone()), window, cx));
                        }),
                ),
            )
            .with_priority(1)
        });
        div()
            .size_full()
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, window, cx| {
                // Which connection string's line the pointer is on (anywhere
                // along it): its gear shows. Redrawn only when that changes.
                let hovered = this.active_doc().filter(|d| !d.conn_strings.is_empty()).and_then(|d| {
                    let (editor, list) = (d.editor.clone(), d.conn_strings.clone());
                    list.iter().find_map(|(path, span, _)| {
                        let b = editor.update(cx, |s, cx| s.range_bounds(span.end.saturating_sub(1)..span.end, window, cx))?;
                        (e.position.y >= b.top() && e.position.y < b.bottom()).then(|| path.clone())
                    })
                });
                if hovered != this.hover_conn {
                    this.hover_conn = hovered;
                    cx.notify();
                }
                let state = editor.read(cx);
                let now = state.hovered_diagnostic().map(|d| (d.diagnostic.message.clone(), d.diagnostic.severity));
                // Just under the squiggle, starting where it starts (the
                // pointer's place only when the editor has no layout for it).
                let anchor = state
                    .hovered_diagnostic_bounds()
                    .map(|b| point(b.left(), b.bottom() + px(2.)))
                    .unwrap_or(e.position + point(px(12.), px(18.)));
                let before = this.hover_issue.as_ref().map(|(m, s, _)| (m.clone(), *s));
                match now {
                    Some((message, severity)) => {
                        // Placed once per problem, so the card stays put while
                        // reading it.
                        if before.as_ref() != Some(&(message.clone(), severity)) {
                            this.hover_issue = Some((message, severity, anchor));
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
            .children(gear)
            .children(card)
            .into_any_element()
    }

    fn render_main_inner(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.tabs.get(self.active) {
            Some(TabItem::Log(l)) => crate::logview::render_log(self, l, window, cx),
            Some(TabItem::Doc(d)) => {
                let ws = cx.entity();
                Editor::new(&d.editor)
                .context_menu(move |menu, _, cx| {
                    use gpui_kit::component::input::{Copy, Cut, Paste, SelectAll};
                    let picked = ws.read(cx).compare_block.is_some();
                    let web = ws.read(cx).active_doc().is_some_and(|d| d.snippets == crate::json_snippets::Mode::WebConfig);
                    let menu = menu.menu("Cut", Box::new(Cut))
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
                        .separator()
                        .menu("Compare Section With\u{2026}", Box::new(CompareSectionWith))
                        .menu("Select Block for Compare", Box::new(SelectBlockForCompare));
                    let menu = if web {
                        menu.separator().menu("web.config Commands\u{2026}", Box::new(ShowWebConfigCommands))
                    } else {
                        menu
                    };
                    if picked {
                        menu.menu("Compare with Selected Block", Box::new(CompareWithSelectedBlock))
                    } else {
                        menu
                    }
                })
                .bordered(false)
                .p_0()
                .h(relative(1.))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(self.editor_font_size(cx))
                .into_any_element()
            }
            Some(TabItem::Compare(c)) => {
                crate::panels::render_compare(self, c, cx).into_any_element()
            }
            Some(TabItem::Iis(v)) => crate::iis_ui::render_iis(self, v, cx),
            Some(TabItem::IisSite { site, .. }) => crate::iis_ui::render_site_tab(self, site, cx),
            Some(TabItem::Services(v)) => crate::services_ui::render_services(self, v, cx),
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
            // No checks for this kind (the language is on the right).
            None => ("Not checked".to_string(), theme.muted_foreground),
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
        if crate::md_preview::is_markdown(doc.path.as_deref()) {
            bar = bar.left(panel_button(
                "sb-preview",
                Panel::Preview,
                div().child("Preview").into_any_element(),
                crate::actions::keys("The file rendered, with its diagrams (⌘⇧V)"),
            ));
        }
        if matches!(doc.kind, FileKind::Json | FileKind::Xml) {
            bar = bar.left(panel_button(
                "sb-tree",
                Panel::Tree,
                div().child("Tree").into_any_element(),
                crate::actions::keys("The file as a tree (⌘⇧J)"),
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
