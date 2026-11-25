//! The IIS tab by site: each site with its addresses, its applications as
//! one row each (address, folder, the pool it runs in with that pool's
//! controls), and optionally the plain folders below them, any of which can
//! be made an application. Sites can be given a friendlier name and tags
//! (kept in this app's settings only).

use std::path::PathBuf;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_iis_manager::{Action, App as IisApp, Change, PoolSettings, Server, Site, State};

use crate::iis_edit::Form;
use crate::iis_ui::{AppFiles, IisView, dot, state_color};
use crate::settings::SiteNote;
use crate::workspace::Workspace;

/// `api.contoso.com/v1`: where an application answers (first web binding),
/// without the scheme; `localhost:8080/v1` for a binding without a host.
pub(crate) fn address(site: Option<&Site>, app_path: &str) -> Option<String> {
    let url = site?.url(app_path)?;
    Some(url.split_once("://").map_or(url.clone(), |(_, rest)| rest.to_string()))
}

/// Does `site` match the filter (name, label, tags, host names, paths)?
fn site_matches(server: &Server, site: &Site, note: Option<&SiteNote>, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let has = |s: &str| s.to_lowercase().contains(filter);
    has(&site.name)
        || note.is_some_and(|n| has(&n.label) || n.tags.iter().any(|t| has(t)))
        || site.hosts().iter().any(|h| has(h))
        || site.bindings.iter().any(|b| has(&b.port))
        || server
            .apps_in_site(&site.name)
            .any(|a| has(&a.path) || has(&a.physical_path) || has(&a.pool))
}

fn tag_chip(text: String, cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .px_1p5()
        .rounded(px(4.))
        .text_size(px(11.))
        .bg(theme.primary.opacity(0.12))
        .text_color(theme.primary)
        .child(text)
}

/// Left column: the sites.
pub(crate) fn site_list(ws: &Workspace, v: &IisView, server: &Server, filter: &str, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let mut list = v_flex().gap_px().p_2();
    let mut shown = 0;
    for (i, site) in server.sites.iter().enumerate() {
        let note = ws.settings.iis_sites.get(&site.name);
        if !site_matches(server, site, note, filter) {
            continue;
        }
        shown += 1;
        let selected = v.selected_site.as_deref() == Some(site.name.as_str());
        let title = note.map(|n| n.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| site.name.clone());
        let hosts = site.hosts().join(" · ").replace('*', "any host");
        let ports: Vec<String> = site.bindings.iter().filter(|b| b.is_web()).map(|b| format!(":{}", b.port)).collect();
        let n = server.apps_in_site(&site.name).count();
        let name = site.name.clone();
        list = list.child(
            v_flex()
                .id(("iis-site-row", i))
                .px_2()
                .py_1p5()
                .gap_0p5()
                .rounded(px(5.))
                .cursor_pointer()
                .when(selected, |el| el.bg(theme.sidebar_accent))
                .when(!selected, |el| el.hover(|s| s.bg(theme.sidebar_accent.opacity(0.5))))
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(dot(state_color(site.state, cx), 8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .when(site.state == State::Stopped, |el| el.text_color(theme.muted_foreground))
                                .child(title),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(if n == 1 {
                            "1 app".to_string()
                        } else {
                            format!("{n} apps")
                        })),
                )
                .child(
                    div()
                        .pl(px(16.))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(format!("{hosts} {}", ports.join(" "))),
                )
                .when_some(note.filter(|n| !n.tags.is_empty()), |el, n| {
                    el.child(
                        h_flex()
                            .pl(px(16.))
                            .gap_1()
                            .flex_wrap()
                            .children(n.tags.iter().map(|t| tag_chip(t.clone(), cx))),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(v) = this.iis_view_mut() {
                        v.selected_site = Some(name.clone());
                    }
                    cx.notify();
                })),
        );
    }
    if shown == 0 {
        list = list.child(div().px_2().py_1().text_sm().text_color(theme.muted_foreground).child("No match"));
    }
    list.into_any_element()
}

/// Right side: one site.
pub(crate) fn site_detail(ws: &Workspace, v: &IisView, server: &Server, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(site) = v.selected_site.as_deref().and_then(|s| server.site(s)) else {
        return div().p_6().text_sm().text_color(theme.muted_foreground).child("Select a site.").into_any_element();
    };
    let note = ws.settings.iis_sites.get(&site.name).cloned().unwrap_or_default();
    let any_busy = v.busy.is_some() || v.applying;
    let site_busy = v.busy.as_ref().is_some_and(|(a, n)| !a.is_pool() && *n == site.name);
    let running = matches!(site.state, State::Started | State::Starting);
    let action = if running { Action::StopSite } else { Action::StartSite };
    let name = site.name.clone();

    let title = if note.label.is_empty() { site.name.clone() } else { note.label.clone() };
    let header = h_flex()
        .gap_2p5()
        .items_center()
        .child(dot(state_color(site.state, cx), 10.))
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
        .when(!note.label.is_empty(), |el| {
            el.child(div().text_sm().text_color(theme.muted_foreground).child(site.name.clone()))
        })
        .child(div().text_sm().text_color(theme.muted_foreground).child(site.state.label()))
        .child(div().flex_1())
        .child({
            let name = name.clone();
            Button::new("iis-site-tag")
                .label(if note.label.is_empty() && note.tags.is_empty() { "Name & tags" } else { "Edit tags" })
                .small()
                .ghost()
                .tooltip("Give this site a clearer name and tags (kept in NotePad Pro, IIS is not changed)")
                .on_click(cx.listener(move |this, _, window, cx| this.iis_tag_site(name.clone(), window, cx)))
        })
        .when_some(site.url("/"), |el, url| {
            el.child(
                Button::new("iis-site-browse")
                    .icon(IconName::ExternalLink)
                    .label("Browse")
                    .small()
                    .ghost()
                    .tooltip(url.clone())
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
        })
        .child(
            Button::new("iis-site-startstop")
                .icon(if site_busy {
                    IconName::LoaderCircle
                } else if running {
                    IconName::Square
                } else {
                    IconName::Play
                })
                .label(if running { "Stop site" } else { "Start site" })
                .small()
                .disabled(any_busy)
                .on_click(cx.listener(move |this, _, window, cx| this.iis_action(action, name.clone(), window, cx))),
        );

    // Where it answers.
    let mut addresses = h_flex().gap_1p5().flex_wrap();
    for (i, b) in site.bindings.iter().enumerate() {
        let label = match b.url("/") {
            Some(u) => u,
            None => b.label(),
        };
        let url = b.url("/");
        addresses = addresses.child(
            div()
                .id(("iis-binding", i))
                .px_2()
                .py_0p5()
                .rounded(px(4.))
                .bg(theme.muted)
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.muted_foreground)
                .when(b.host.is_empty() && b.is_web(), |el| el.child(format!("{label}  (any host name)")))
                .when(!(b.host.is_empty() && b.is_web()), |el| el.child(label))
                .when_some(url, |el, url| {
                    el.cursor_pointer()
                        .hover(|s| s.text_color(theme.primary))
                        .on_click(move |_, _, cx| cx.open_url(&url))
                }),
        );
    }

    // Applications, in URL order, each followed by its folders.
    let show_folders = ws.settings.iis_show_folders;
    let mut rows = v_flex().gap_px();
    let apps: Vec<(usize, &IisApp)> = server.apps.iter().enumerate().filter(|(_, a)| a.site == site.name).collect();
    for (ai, app) in &apps {
        let depth = app.path.trim_matches('/').split('/').filter(|s| !s.is_empty()).count();
        rows = rows.child(app_row(v, server, *ai, app, true, depth, cx));
        if show_folders {
            let files = v.files.get(*ai).cloned().unwrap_or_default();
            for (vi, vd) in server.vdirs.iter().enumerate().filter(|(_, d)| d.app == app.appcmd_id()) {
                rows = rows.child(
                    h_flex()
                        .id(("iis-vdir", vi))
                        .h(px(30.))
                        .pl(px(12. + 18. * (depth + 1) as f32))
                        .pr_2()
                        .gap_2()
                        .items_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::FolderOpen).xsmall())
                        .child(vd.path.trim_start_matches('/').to_string())
                        .child(div().text_xs().child(format!("virtual directory → {}", vd.physical_path))),
                );
            }
            rows = rows.children(folder_rows(v, server, site, app, &files, depth + 1, *ai, cx));
        }
    }

    let folders_switch = gpui_kit::component::switch::Switch::new("iis-show-folders")
        .checked(show_folders)
        .label("Show folders")
        .small()
        .on_click(cx.listener(|this, on: &bool, _, cx| {
            this.settings.iis_show_folders = *on;
            this.settings_dirty = true;
            cx.notify();
        }));

    v_flex()
        .gap_4()
        .p_5()
        .child(header)
        .when(!note.tags.is_empty(), |el| {
            el.child(h_flex().gap_1().flex_wrap().children(note.tags.iter().map(|t| tag_chip(t.clone(), cx))))
        })
        .child(addresses)
        .child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(format!("APPLICATIONS · {}", apps.len())),
                        )
                        .child(div().flex_1())
                        .child(folders_switch),
                )
                .child(
                    v_flex()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .overflow_hidden()
                        .child(rows),
                ),
        )
        .into_any_element()
}

/// The plain folders of an application's folder: any can be made an
/// application (unless that URL path is already an application or virtual
/// directory).
#[allow(clippy::too_many_arguments)]
fn folder_rows(
    v: &IisView,
    server: &Server,
    site: &Site,
    app: &IisApp,
    files: &AppFiles,
    depth: usize,
    ai: usize,
    cx: &mut Context<Workspace>,
) -> Vec<AnyElement> {
    let theme = cx.theme().clone();
    let mut out = Vec::new();
    let base = app.path.trim_end_matches('/');
    // Under the site's root it becomes an application; under another
    // application, a sub-application of that one.
    let make_label = if app.path == "/" {
        "Make application".to_string()
    } else {
        format!("Make sub-application of {}", app.path)
    };
    for (fi, sub) in files.subfolders.iter().enumerate() {
        let name = &sub.name;
        let path = format!("{base}/{name}");
        if server.path_taken(&site.name, &path).is_some() {
            continue;
        }
        let physical = format!("{}\\{name}", app.physical_path.trim_end_matches(['\\', '/']));
        let open = {
            let (site_name, parent) = (site.name.clone(), app.appcmd_id());
            let webconfig = files.web_config.clone();
            let (path, physical) = (path.clone(), physical.clone());
            move |this: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
                this.iis_edit(
                    Form::Promote {
                        site: site_name.clone(),
                        path: path.clone(),
                        physical_path: physical.clone(),
                        parent: parent.clone(),
                        parent_web_config: webconfig.clone(),
                    },
                    None,
                    window,
                    cx,
                )
            }
        };
        let id = ai * 10_000 + fi;
        let busy = v.busy.is_some() || v.applying;
        let action: AnyElement = match sub.app_hint {
            // Looks like an application: offer it, saying why.
            Some(hint) => h_flex()
                .gap_2()
                .items_center()
                .child(tag_chip(hint.to_string(), cx))
                .child(
                    Button::new(("iis-promote", id))
                        .icon(IconName::Plus)
                        .label(make_label.clone())
                        .xsmall()
                        .ghost()
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx))),
                )
                .into_any_element(),
            // Logs, static files…: only on request.
            None => {
                let ws = cx.entity().downgrade();
                let label = format!("{make_label} anyway…");
                let open = std::rc::Rc::new(open);
                Button::new(("iis-folder-more", id))
                    .icon(Lucide::Ellipsis)
                    .xsmall()
                    .ghost()
                    .disabled(busy)
                    .dropdown_menu(move |menu, _, _| {
                        let (ws, open) = (ws.clone(), open.clone());
                        menu.label("No web.config or app files here")
                            .item(PopupMenuItem::new(label.clone()).on_click(move |_, window, cx| {
                                let open = open.clone();
                                let _ = ws.update(cx, |this, cx| open(this, window, cx));
                            }))
                    })
                    .into_any_element()
            }
        };
        out.push(
            h_flex()
                .id(("iis-folder", id))
                .h(px(30.))
                .pl(px(12. + 18. * depth as f32))
                .pr_2()
                .gap_2()
                .items_center()
                .hover(|s| s.bg(theme.muted.opacity(0.4)))
                .child(Icon::new(IconName::Folder).xsmall().text_color(theme.muted_foreground))
                .child(div().text_sm().text_color(theme.muted_foreground).child(name.clone()))
                .child(div().flex_1())
                .child(action)
                .into_any_element(),
        );
    }
    if files.subfolders_capped {
        out.push(
            div()
                .pl(px(12. + 18. * depth as f32))
                .py_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("More folders not shown (first 200).")
                .into_any_element(),
        );
    }
    out
}

/// One application: where it answers, its folder, its pool (with that
/// pool's controls when `in_site`) or its site (in the Pools view), and a
/// menu for its files.
pub(crate) fn app_row(
    v: &IisView,
    server: &Server,
    ai: usize,
    app: &IisApp,
    in_site: bool,
    depth: usize,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let files = v.files.get(ai).cloned().unwrap_or_default();
    let site = server.site(&app.site);
    let any_busy = v.busy.is_some() || v.applying;
    let ws = cx.entity().downgrade();
    let addr = address(site, &app.path).unwrap_or_else(|| app.display_name());
    let env = np_core::detect_environment(std::path::Path::new(&app.physical_path.replace('\\', "/")))
        .or_else(|| np_core::detect_environment(std::path::Path::new(&app.site)));

    // The pool it runs in: state, controls, moving.
    let pool = server.pool(&app.pool);
    let pool_state = pool.map_or(State::Unknown, |p| p.state);
    let pool_pill = {
        let (ws, pool_name, app_id, current) = (ws.clone(), app.pool.clone(), app.appcmd_id(), app.pool.clone());
        let pools: Vec<String> = server.pools.iter().map(|p| p.name.clone()).collect();
        let running = matches!(pool_state, State::Started | State::Starting);
        let pids = pool.map(|p| p.pids.clone()).unwrap_or_default();
        let never = pool.is_some_and(|p| p.never_sleeps());
        Button::new(("iis-pool-pill", ai))
            .xsmall()
            .ghost()
            .disabled(any_busy)
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(dot(state_color(pool_state, cx), 7.))
                    .child(app.pool.clone())
                    .child(Icon::new(IconName::ChevronDown).xsmall().text_color(theme.muted_foreground)),
            )
            .dropdown_menu(move |mut menu, window, cx| {
                let info = if pids.is_empty() {
                    format!("Pool {pool_name} · {}", pool_state.label())
                } else {
                    format!("Pool {pool_name} · {} · PID {}", pool_state.label(), pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", "))
                };
                menu = menu.label(info);
                let act = |label: &'static str, action: Action, ws: WeakEntity<Workspace>, pool: String| {
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.iis_action(action, pool.clone(), window, cx));
                    })
                };
                if running {
                    menu = menu
                        .item(act("Recycle pool", Action::RecyclePool, ws.clone(), pool_name.clone()))
                        .item(act("Stop pool", Action::StopPool, ws.clone(), pool_name.clone()));
                } else {
                    menu = menu.item(act("Start pool", Action::StartPool, ws.clone(), pool_name.clone()));
                }
                {
                    let (ws, pool) = (ws.clone(), pool_name.clone());
                    menu = menu.item(PopupMenuItem::new("Pool settings…").on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.iis_edit(Form::Pool(pool.clone()), None, window, cx));
                    }));
                }
                if !never {
                    let (ws, pool) = (ws.clone(), pool_name.clone());
                    menu = menu.item(PopupMenuItem::new("Never sleep…").on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.iis_never_sleep(pool.clone(), window, cx));
                    }));
                }
                let (ws2, app_id2, pools2, current2) = (ws.clone(), app_id.clone(), pools.clone(), current.clone());
                menu.separator().submenu("Run in another pool", window, cx, move |mut sub, _, _| {
                    for p in &pools2 {
                        let (ws, app_id, to_pool) = (ws2.clone(), app_id2.clone(), p.clone());
                        let here = *p == current2;
                        sub = sub.item(PopupMenuItem::new(p.clone()).checked(here).on_click(move |_, window, cx| {
                            if here {
                                return;
                            }
                            let change = Change::MoveApp { app: app_id.clone(), to_pool: to_pool.clone() };
                            let _ = ws.update(cx, |this, cx| this.iis_review(vec![change], window, cx));
                        }));
                    }
                    let ws = ws2.clone();
                    sub.separator().item(PopupMenuItem::new("New pool…").on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.iis_edit(Form::NewPool, None, window, cx));
                    }))
                })
            })
    };

    // Files and the rest.
    let more = {
        let ws = ws.clone();
        let files = files.clone();
        let app_id = app.appcmd_id();
        let preload = app.preload == Some(true);
        let url = site.and_then(|s| s.url(&app.path));
        let site_ctl = (!in_site && app.path == "/").then(|| {
            let running = site.is_some_and(|s| matches!(s.state, State::Started | State::Starting));
            (if running { Action::StopSite } else { Action::StartSite }, app.site.clone())
        });
        Button::new(("iis-app-more", ai))
            .icon(Lucide::Ellipsis)
            .xsmall()
            .ghost()
            .disabled(any_busy)
            .dropdown_menu(move |mut menu, _, _| {
                let open = |label: String, paths: Vec<PathBuf>, ws: WeakEntity<Workspace>| {
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let paths = paths.clone();
                        let _ = ws.update(cx, |this, cx| this.iis_open_files(paths, window, cx));
                    })
                };
                if files.exists {
                    let (ws, folder) = (ws.clone(), files.folder.clone());
                    menu = menu.item(PopupMenuItem::new("Open folder in sidebar").on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.iis_open_folder(folder.clone(), window, cx));
                    }));
                }
                if let Some(wc) = files.web_config.clone() {
                    menu = menu.item(open("Open web.config".into(), vec![wc], ws.clone()));
                }
                for p in &files.appsettings {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    menu = menu.item(open(format!("Open {name}"), vec![p.clone()], ws.clone()));
                }
                if files.exists {
                    let (ws1, folder1) = (ws.clone(), files.folder.clone());
                    let (ws2, folder2) = (ws.clone(), files.folder.clone());
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("Find in this folder…").on_click(move |_, window, cx| {
                            let _ = ws1.update(cx, |this, cx| this.open_folder_search(Some(folder1.clone()), window, cx));
                        }))
                        .item(PopupMenuItem::new("Check log folders").on_click(move |_, _, cx| {
                            let _ = ws2.update(cx, |this, cx| this.iis_check_logs(folder2.clone(), cx));
                        }));
                }
                {
                    let (ws, id) = (ws.clone(), app_id.clone());
                    menu = menu.separator().item(PopupMenuItem::new("Change folder…").on_click(move |_, window, cx| {
                        let _ = ws.update(cx, |this, cx| this.iis_edit(Form::Folder(id.clone()), None, window, cx));
                    }));
                }
                {
                    let (ws, id) = (ws.clone(), app_id.clone());
                    menu = menu.item(PopupMenuItem::new(if preload { "Stop preloading" } else { "Preload (fast first request)…" }).on_click(
                        move |_, window, cx| {
                            let change = Change::Preload { app: id.clone(), on: !preload };
                            let _ = ws.update(cx, |this, cx| this.iis_review(vec![change], window, cx));
                        },
                    ));
                }
                if let Some((action, site)) = site_ctl.clone() {
                    let ws = ws.clone();
                    menu = menu.item(PopupMenuItem::new(if action == Action::StopSite { "Stop site" } else { "Start site" }).on_click(
                        move |_, window, cx| {
                            let _ = ws.update(cx, |this, cx| this.iis_action(action, site.clone(), window, cx));
                        },
                    ));
                }
                if let Some(url) = url.clone() {
                    menu = menu.separator().item(PopupMenuItem::new(format!("Browse {url}")).on_click(move |_, _, cx| cx.open_url(&url)));
                }
                menu
            })
    };

    h_flex()
        .id(("iis-app-row", ai))
        .min_h(px(44.))
        .pl(px(12. + 18. * depth as f32))
        .pr_2()
        .py_1()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(theme.border.opacity(0.6))
        .hover(|s| s.bg(theme.muted.opacity(0.4)))
        .child(
            Icon::new(IconName::Globe)
                .small()
                .text_color(theme.muted_foreground),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(addr))
                        .when(!in_site, |el| {
                            el.child(div().text_xs().text_color(theme.muted_foreground).child(format!("site {}", app.site)))
                        })
                        .when_some(env, |el, e| el.child(crate::chrome::env_badge(e, &theme)))
                        .when(app.preload == Some(true), |el| el.child(tag_chip("preloaded".into(), cx))),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(if files.exists { theme.muted_foreground } else { theme.danger })
                        .truncate()
                        .child(if files.exists {
                            app.physical_path.clone()
                        } else {
                            format!("{} (folder not found)", app.physical_path)
                        }),
                ),
        )
        .when(in_site, |el| el.child(pool_pill))
        .child(more)
        .into_any_element()
}

/// The tag dialog's content.
pub struct TagEditor {
    ws: WeakEntity<Workspace>,
    site: String,
    label: Entity<InputState>,
    tags: Entity<InputState>,
}

impl Render for TagEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let row = |l: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_3()
                .items_center()
                .child(div().w(px(90.)).text_xs().text_color(theme.muted_foreground).child(l))
                .child(div().flex_1().child(Input::new(input).small()))
        };
        v_flex()
            .gap_3()
            .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                "IIS calls it {}. The name and tags are only in NotePad Pro (searchable in the filter); IIS is not changed.",
                self.site
            )))
            .child(row("Name", &self.label))
            .child(row("Tags", &self.tags))
            .child(div().text_xs().text_color(theme.muted_foreground).child("Tags: separated by commas, e.g. payments, prod, team-a"))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("tag-cancel").label("Cancel").small().on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("tag-save").label("Save").small().primary().on_click(cx.listener(|this, _, window, cx| {
                        let label = this.label.read(cx).value().trim().to_string();
                        let mut tags: Vec<String> = this
                            .tags
                            .read(cx)
                            .value()
                            .split(',')
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty())
                            .collect();
                        tags.dedup();
                        let site = this.site.clone();
                        let _ = this.ws.update(cx, |ws, cx| {
                            if label.is_empty() && tags.is_empty() {
                                ws.settings.iis_sites.remove(&site);
                            } else {
                                ws.settings.iis_sites.insert(site, SiteNote { label, tags });
                            }
                            ws.settings_dirty = true;
                            cx.notify();
                        });
                        window.close_dialog(cx);
                    }))),
            )
    }
}

impl Workspace {
    pub(crate) fn iis_tag_site(&mut self, site: String, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.settings.iis_sites.get(&site).cloned().unwrap_or_default();
        let ws = cx.entity().downgrade();
        let editor = cx.new(|cx| TagEditor {
            ws,
            label: cx.new(|cx| InputState::new(window, cx).placeholder("A clearer name, e.g. Payments API").default_value(note.label.clone())),
            tags: cx.new(|cx| InputState::new(window, cx).placeholder("prod, payments").default_value(note.tags.join(", "))),
            site: site.clone(),
        });
        window.open_dialog(cx, move |dialog, _, _| dialog.title(format!("Name & tags: {site}")).w(px(520.)).child(editor.clone()));
    }

    /// Never sleep for `pool`: the review of its changes.
    pub(crate) fn iis_never_sleep(&mut self, pool: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.iis_view_mut().and_then(|v| v.server.clone()) else { return };
        let Some(p) = server.pool(&pool) else { return };
        let mut changes = Vec::new();
        let settings = PoolSettings::never_sleep().changed_from(p);
        if !settings.is_empty() {
            changes.push(Change::PoolSettings { pool: pool.clone(), settings });
        }
        changes.extend(
            server
                .apps_in_pool(&pool)
                .filter(|a| a.preload != Some(true))
                .map(|a| Change::Preload { app: a.appcmd_id(), on: true }),
        );
        self.iis_review(changes, window, cx);
    }
}
