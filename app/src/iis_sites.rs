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
/// Does the site list show `site` under `filter`?
pub(crate) fn site_visible(ws: &Workspace, server: &Server, site: &str, filter: &str) -> bool {
    server.site(site).is_some_and(|s| site_matches(server, s, ws.settings.iis_sites.get(site), filter))
}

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
    // Grouped (a menu above the list): each group folds; a site with
    // several tags is under each of them.
    let mode = ws.settings.iis_group.clone();
    let visible: Vec<(usize, &Site)> = server
        .sites
        .iter()
        .enumerate()
        .filter(|(_, s)| site_matches(server, s, ws.settings.iis_sites.get(&s.name), filter))
        .collect();
    let mut groups: Vec<(String, Vec<(usize, &Site)>)> = Vec::new();
    for &(i, site) in &visible {
        for key in group_keys(&mode, server, site, ws.settings.iis_sites.get(&site.name)) {
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push((i, site)),
                None => groups.push((key, vec![(i, site)])),
            }
        }
    }
    groups.sort_by_key(|(k, _)| group_order(&mode, k));
    for (gi, (key, sites)) in groups.into_iter().enumerate() {
        let fold_key = format!("{mode}:{key}");
        let folded = !key.is_empty() && ws.settings.iis_folded.contains(&fold_key);
        if !key.is_empty() {
            let fk = fold_key.clone();
            list = list.child(
                h_flex()
                    .id(("iis-group", gi))
                    .mt_1()
                    .px_1()
                    .h(px(24.))
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .rounded(px(4.))
                    .hover(|s| s.bg(theme.sidebar_accent.opacity(0.4)))
                    .child(
                        Icon::new(if folded { IconName::ChevronRight } else { IconName::ChevronDown })
                            .xsmall()
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child(key.clone()))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(sites.len().to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.settings.iis_folded.remove(&fk) {
                            this.settings.iis_folded.insert(fk.clone());
                        }
                        this.settings_dirty = true;
                        cx.notify();
                    })),
            );
        }
        if folded {
            continue;
        }
    for (i, site) in sites {
        let note = ws.settings.iis_sites.get(&site.name);
        let selected = v.selected_site.as_deref() == Some(site.name.as_str());
        let title = note.map(|n| n.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| site.name.clone());
        let hosts = site.hosts().join(" · ").replace('*', "any host");
        let mut ports: Vec<String> = site.bindings.iter().filter(|b| b.is_web()).map(|b| format!(":{}", b.port)).collect();
        ports.sort();
        ports.dedup();
        let n = server.apps_in_site(&site.name).count();
        let name = site.name.clone();
        let name2 = site.name.clone();
        list = list.child(
            v_flex()
                .id(SharedString::from(format!("iis-site-row-{gi}-{i}")))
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
                .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                    // ⌘/Ctrl-click: in a tab of its own, as a browser link.
                    if e.modifiers().secondary(cx) {
                        this.iis_open_site_tab(name.clone(), window, cx);
                        return;
                    }
                    if let Some(v) = this.iis_view_mut() {
                        v.selected_site = Some(name.clone());
                    }
                    cx.notify();
                }))
                // Middle-click: a tab of its own too.
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| this.iis_open_site_tab(name2.clone(), window, cx)),
                ),
        );
    }
    }
    // Only when the filter matched nothing: folded groups are not a miss.
    if visible.is_empty() {
        list = list.child(div().px_2().py_1().text_sm().text_color(theme.muted_foreground).child("No match"));
    }
    list.into_any_element()
}

/// Which groups `site` is in, under grouping `mode` ("" = no group).
fn group_keys(mode: &str, server: &Server, site: &Site, note: Option<&SiteNote>) -> Vec<String> {
    let root = server.apps_in_site(&site.name).find(|a| a.path == "/");
    match mode {
        "env" => {
            // A tag says it best ("prod", "staging"), then the folder, then the name.
            let env = note
                .and_then(|n| n.tags.iter().find_map(|t| np_core::detect_environment(std::path::Path::new(t))))
                .or_else(|| root.and_then(|a| np_core::detect_environment(std::path::Path::new(&a.physical_path.replace('\\', "/")))))
                .or_else(|| np_core::detect_environment(std::path::Path::new(&site.name)));
            vec![env.map_or("No environment".to_string(), |e| e.name().to_string())]
        }
        "tag" => match note.filter(|n| !n.tags.is_empty()) {
            Some(n) => n.tags.clone(),
            None => vec!["Untagged".into()],
        },
        "pool" => vec![root.map_or("No root application".to_string(), |a| a.pool.clone())],
        "domain" => {
            let host = site.hosts().into_iter().find(|h| h != "*");
            vec![host.map_or("Any host".to_string(), |h| {
                // api.contoso.com → contoso.com
                let parts: Vec<&str> = h.split('.').collect();
                if parts.len() > 2 { parts[parts.len() - 2..].join(".") } else { h }
            })]
        }
        _ => vec![String::new()],
    }
}

/// Group order: environments from production down, the catch-all last.
fn group_order(mode: &str, key: &str) -> (u8, String) {
    const ENVS: [&str; 7] = ["Production", "Staging", "UAT", "QA", "Test", "Development", "Local"];
    let last = matches!(key, "No environment" | "Untagged" | "No root application" | "Any host");
    let rank = match mode {
        "env" => ENVS.iter().position(|e| *e == key).map_or(if last { 99 } else { 50 }, |p| p as u8),
        _ if last => 99,
        _ => 50,
    };
    (rank, key.to_lowercase())
}

/// "Group by …" menu above the site list.
pub(crate) fn group_menu(mode: &str, cx: &mut Context<Workspace>) -> AnyElement {
    const MODES: [(&str, &str); 5] = [("none", "None"), ("env", "Environment"), ("tag", "Tag"), ("pool", "Pool"), ("domain", "Domain")];
    let label = MODES.iter().find(|(k, _)| *k == mode).map_or("None", |(_, l)| *l);
    let ws = cx.entity().downgrade();
    let current = mode.to_string();
    Button::new("iis-group-by")
                .label(format!("Group: {label}"))
                .xsmall()
                .ghost()
                .dropdown_menu(move |mut menu, _, _| {
                    for (k, l) in MODES {
                        let ws = ws.clone();
                        menu = menu.item(PopupMenuItem::new(l).checked(current == k).on_click(move |_, _, cx| {
                            let _ = ws.update(cx, |this, cx| {
                                this.settings.iis_group = k.to_string();
                                this.settings_dirty = true;
                                cx.notify();
                            });
                        }));
                    }
                    menu
                })
        .into_any_element()
}

/// One site's page: in the IIS tab (`in_tab` false) or a tab of its own.
pub(crate) fn site_detail(
    ws: &Workspace,
    v: &IisView,
    server: &Server,
    site: Option<&str>,
    in_tab: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(site) = site.and_then(|s| server.site(s)) else {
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
        .flex_wrap()
        .gap_y_1()
        .gap_2p5()
        .items_center()
        .child(dot(state_color(site.state, cx), 10.))
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
        .when(!note.label.is_empty(), |el| {
            el.child(div().text_sm().text_color(theme.muted_foreground).child(site.name.clone()))
        })
        .child(div().text_sm().text_color(theme.muted_foreground).child(site.state.label()))
        .child(div().flex_1())
        .when(!in_tab, |el| {
            let name = name.clone();
            el.child(
                Button::new("iis-site-open-tab")
                    .label("Open in tab")
                    .icon(IconName::ExternalLink)
                    .small()
                    .ghost()
                    .tooltip(if cfg!(target_os = "macos") {
                        "This site in a tab of its own (also: middle-click or ⌘-click a site in the list)"
                    } else {
                        "This site in a tab of its own (also: middle-click or Ctrl-click a site in the list)"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.iis_open_site_tab(name.clone(), window, cx))),
            )
        })
        .child({
            let name = name.clone();
            Button::new("iis-site-tag")
                .label(if note.label.is_empty() && note.tags.is_empty() { "Name & tags" } else { "Edit tags" })
                .small()
                .ghost()
                .tooltip("Give this site a clearer name and tags (kept in Sightframe, IIS is not changed)")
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

    // Where it answers: a click opens it; the chevron shows the binding and,
    // for HTTPS, its certificate.
    let mut addresses = h_flex().gap_1p5().flex_wrap();
    for (i, b) in site.bindings.iter().enumerate() {
        let label = match b.url("/") {
            Some(u) => u,
            None => b.label(),
        };
        let url = b.url("/");
        let cert = (b.protocol == "https").then(|| np_iis_manager::probe::cert_for(&v.certs, b).cloned()).flatten();
        let cert_color = cert.as_ref().map(|c| match c.days_left {
            d if d < 0 => theme.danger,
            d if d < 30 => theme.warning,
            _ => theme.success,
        });
        let mut details = vec![
            format!("{} · port {}", b.protocol.to_uppercase(), b.port),
            format!("Address: {}", if b.ip.is_empty() || b.ip == "*" { "all".to_string() } else { b.ip.clone() }),
            format!("Host name: {}", if b.host.is_empty() { "any".to_string() } else { b.host.clone() }),
        ];
        match &cert {
            Some(c) => {
                // SNI: the certificate is chosen by the host name the browser sends.
                let by_host = v.certs.contains_key(&format!("{}:{}", b.host.to_lowercase(), b.port));
                details.push(if by_host {
                    "Certificate chosen by host name (SNI)".to_string()
                } else {
                    "Certificate bound to the address and port".to_string()
                });
                details.push(format!("Certificate: {}", c.subject));
                details.push(match c.days_left {
                    d if d < 0 => format!("Expired {} days ago ({})", -d, c.not_after),
                    d => format!("Valid, expires in {d} days ({})", c.not_after),
                });
                details.push(format!("Thumbprint: {}", c.thumbprint));
            }
            None if b.protocol == "https" => details.push(if v.source.is_demo() {
                "Certificate: read on the server only".into()
            } else {
                "Certificate: none found bound to this port".into()
            }),
            None => {}
        }
        let copy = url.clone();
        addresses = addresses.child(
            h_flex()
                .rounded(px(4.))
                .bg(theme.muted)
                .items_center()
                .child(
                    h_flex()
                        .id(("iis-binding", i))
                        .pl_2()
                        .pr_1()
                        .py_0p5()
                        .gap_1()
                        .items_center()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .when_some(cert.as_ref().zip(cert_color), |el, (c, color)| {
                            el.child(Icon::new(if c.days_left < 30 { Lucide::TriangleAlert } else { Lucide::CircleCheck }).xsmall().text_color(color))
                        })
                        .when(b.host.is_empty() && b.is_web(), |el| el.child(format!("{label}  (any host name)")))
                        .when(!(b.host.is_empty() && b.is_web()), |el| el.child(label))
                        .when_some(url, |el, url| {
                            el.cursor_pointer()
                                .hover(|s| s.text_color(theme.primary))
                                .on_click(move |_, _, cx| cx.open_url(&url))
                        }),
                )
                .when_some(cert.as_ref().filter(|c| c.days_left < 30), |el, c| {
                    el.child(div().text_size(px(11.)).text_color(cert_color.unwrap_or(theme.warning)).child(if c.days_left < 0 {
                        "expired".to_string()
                    } else {
                        format!("{} days left", c.days_left)
                    }))
                })
                .child(
                    Button::new(("iis-binding-more", i))
                        .icon(IconName::ChevronDown)
                        .xsmall()
                        .ghost()
                        .dropdown_menu(move |mut menu, _, _| {
                            for d in &details {
                                menu = menu.label(d.clone());
                            }
                            if let Some(u) = copy.clone() {
                                let u2 = u.clone();
                                menu = menu
                                    .separator()
                                    .item(PopupMenuItem::new("Open").on_click(move |_, _, cx| cx.open_url(&u)))
                                    .item(PopupMenuItem::new("Copy address").on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(u2.clone()))
                                    }));
                            }
                            menu
                        }),
                ),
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

    let main = v_flex()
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
        );
    // The application selected in the list, inspected on the right.
    let selected = v
        .selected_app
        .as_deref()
        .and_then(|id| apps.iter().find(|(_, a)| a.appcmd_id() == id))
        .map(|(ai, a)| (*ai, *a));
    match selected {
        Some((ai, app)) => h_flex()
            .items_start()
            .child(main.flex_1().min_w_0())
            .child(inspector(v, server, ai, app, cx))
            .into_any_element(),
        None => main.into_any_element(),
    }
}

/// One application at a glance: does it answer, its pool (and who shares
/// it), its folder, settings and logs, and deploying.
fn inspector(v: &IisView, server: &Server, ai: usize, app: &IisApp, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let files = v.files.get(ai).cloned().unwrap_or_default();
    let site = server.site(&app.site);
    let addr = address(site, &app.path).unwrap_or_else(|| app.display_name());
    let app_id = app.appcmd_id();
    let pool = server.pool(&app.pool);
    let pool_state = pool.map_or(State::Unknown, |p| p.state);
    let any_busy = v.busy.is_some() || v.applying;
    let section = |title: &'static str| {
        div().pt_2().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(title)
    };
    let line = |label: &'static str, value: String| {
        h_flex()
            .gap_2()
            .items_start()
            .text_xs()
            .child(div().w(px(70.)).flex_shrink_0().text_color(theme.muted_foreground).child(label))
            .child(div().flex_1().min_w_0().child(value))
    };
    let sharing: Vec<String> = server
        .apps_in_pool(&app.pool)
        .filter(|a| a.appcmd_id() != app_id)
        .map(|a| address(server.site(&a.site), &a.path).unwrap_or_else(|| a.display_name()))
        .collect();
    let ws = cx.entity().downgrade();
    let (w_close, w_check, w_recycle, w_folder, w_logs, w_deploy) = (ws.clone(), ws.clone(), ws.clone(), ws.clone(), ws.clone(), ws.clone());
    let (id_close, id_check, id_logs, id_deploy) = (app_id.clone(), app_id.clone(), app_id.clone(), app_id.clone());
    let pool_name = app.pool.clone();
    let folder = files.folder.clone();
    let health = v.health.get(&app_id);

    let mut config = v_flex().gap_0p5();
    for (i, p) in files.web_config.iter().chain(files.appsettings.iter()).enumerate() {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (w, path) = (ws.clone(), p.clone());
        // The same file in the other applications, to compare with.
        let others: Vec<(String, PathBuf)> = server
            .apps
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != ai)
            .filter_map(|(j, a)| {
                let f = v.files.get(j)?;
                let same = f.web_config.iter().chain(f.appsettings.iter()).find(|q| {
                    q.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&name))
                })?;
                Some((address(server.site(&a.site), &a.path).unwrap_or_else(|| a.display_name()), same.clone()))
            })
            .collect();
        let compare = (!others.is_empty()).then(|| {
            let (w, mine) = (ws.clone(), p.clone());
            // A label: the bundled icon set has no compare icon.
            Button::new(("insp-config-cmp", i))
                .label("Compare\u{2026}")
                .xsmall()
                .ghost()
                .tooltip(format!("Compare {name} with another application"))
                .dropdown_menu(move |mut menu, _, _| {
                    menu = menu.label("Compare with the same file in");
                    for (label, other) in &others {
                        let (w, mine, other) = (w.clone(), mine.clone(), other.clone());
                        menu = menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, window, cx| {
                            let _ = w.update(cx, |this, cx| this.compare_paths(other.clone(), mine.clone(), window, cx));
                        }));
                    }
                    menu
                })
        });
        config = config.child(
            h_flex()
                .child(
                    Button::new(("insp-config", i))
                        .icon(Lucide::FileText)
                        .label(name.clone())
                        .xsmall()
                        .ghost()
                        .on_click(move |_, window, cx| {
                            let paths = vec![path.clone()];
                            let _ = w.update(cx, |this, cx| this.iis_open_files(paths, window, cx));
                        }),
                )
                .children(compare),
        );
    }

    v_flex()
        .id("iis-inspector")
        .w(px(300.))
        .flex_shrink_0()
        .mt_5()
        .mr_5()
        .p_3()
        .gap_1p5()
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::Globe).small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).child(addr))
                .child(
                    Button::new("insp-close").icon(IconName::Close).xsmall().ghost().tooltip("Close").on_click(move |_, _, cx| {
                        let _ = w_close.update(cx, |this, cx| this.iis_select_app(id_close.clone(), cx));
                    }),
                ),
        )
        // Running is not the same as working.
        .child(section("STATUS"))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .text_xs()
                .child(dot(state_color(pool_state, cx), 7.))
                .child(format!("Pool {}", pool_state.label().to_lowercase()))
                .when_some(pool.filter(|p| !p.pids.is_empty()), |el, p| {
                    el.child(div().text_color(theme.muted_foreground).child(format!(
                        "PID {}",
                        p.pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
                    )))
                }),
        )
        // CPU and memory of its worker processes (all of them together).
        .when_some(pool.filter(|p| !p.pids.is_empty()).map(|p| {
            v.usage.iter().filter(|u| p.pids.contains(&u.pid)).copied().collect::<Vec<_>>()
        }).filter(|u| !u.is_empty()), |el, usage| {
            use np_iis_manager::workers::bytes;
            let pws: u64 = usage.iter().map(|u| u.private_working_set).sum();
            let ws: u64 = usage.iter().map(|u| u.working_set).sum();
            let private: u64 = usage.iter().map(|u| u.private_bytes).sum();
            let cpu: Option<f32> = usage.iter().map(|u| u.cpu_percent).sum();
            el.child(
                h_flex()
                    .flex_wrap()
                    .gap_x_3()
                    .text_xs()
                    .child(div().child(match cpu {
                        Some(c) if c < 10.0 => format!("CPU {c:.1}%"),
                        Some(c) => format!("CPU {c:.0}%"),
                        None => "CPU \u{2026}".into(),
                    }))
                    // Task Manager's Memory column; then what it maps and commits.
                    .child(div().child(format!("Memory {}", bytes(pws))))
                    .child(div().text_color(theme.muted_foreground).child(format!(
                        "working set {} \u{b7} committed {}",
                        bytes(ws),
                        bytes(private)
                    ))),
            )
        })
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .text_xs()
                .child(match health {
                    Some(h) => health_chip(h.as_ref(), cx),
                    None => div().text_color(theme.muted_foreground).child("Not checked").into_any_element(),
                })
                .child(div().flex_1())
                .child(Button::new("insp-check").icon(Lucide::CircleCheck).label("Check").xsmall().on_click(move |_, _, cx| {
                    let _ = w_check.update(cx, |this, cx| this.iis_health_check(id_check.clone(), cx));
                })),
        )
        .child(section("POOL"))
        .child(line("Name", app.pool.clone()))
        .when_some(pool, |el, p| {
            el.child(line("Runs as", p.account()))
                .child(div().text_xs().text_color(theme.muted_foreground).child("Settings as of the last read (Reload reads them again)."))
                .child(line("Runtime", p.runtime_label()))
                .child(line("Sleeps", if p.never_sleeps() { "never".into() } else { idle_text(p.idle_minutes()) }))
        })
        .child(line(
            "Shared",
            if sharing.is_empty() {
                "only this application".into()
            } else {
                format!("with {}: a recycle restarts them too", sharing.join(", "))
            },
        ))
        .child(
            h_flex().gap_1().child(
                Button::new("insp-recycle")
                    .icon(IconName::RotateCw)
                    .label("Recycle pool")
                    .xsmall()
                    .disabled(any_busy || !matches!(pool_state, State::Started))
                    .on_click(move |_, window, cx| {
                        let _ = w_recycle.update(cx, |this, cx| this.iis_action(Action::RecyclePool, pool_name.clone(), window, cx));
                    }),
            ),
        )
        .child(section("HISTORY"))
        .child(crate::iis_history::section(v, &app.pool, &app_id, cx))
        .when_some(files.runtime.clone(), |el, (on, help)| {
            el.child(section("RUNTIME")).child(match help {
                None => h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .child(Icon::new(IconName::CircleCheck).xsmall().text_color(theme.success))
                    .child(if on.starts_with("Self-contained") { on.clone() } else { format!("{on}: installed") })
                    .into_any_element(),
                Some(h) => v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(theme.danger).child(format!("Needs {on}, which this server lacks: the site fails until it's installed.")))
                    .child(crate::runtime_ui::install_card(&h, &format!("insp-rt-{ai}"), cx))
                    .into_any_element(),
            })
        })
        .child(section("FOLDER"))
        .child(div().text_xs().font_family(theme.mono_font_family.clone()).child(app.physical_path.clone()))
        .when_some(files.releases.as_ref(), |el, r| el.child(line("Releases", format!("live {} · {} kept", r.current, r.count))))
        .when(files.exists, |el| {
            el.child(h_flex().gap_1().child(Button::new("insp-folder").icon(IconName::FolderOpen).label("Open folder").xsmall().on_click(
                move |_, window, cx| {
                    let _ = w_folder.update(cx, |this, cx| this.iis_open_folder(folder.clone(), window, cx));
                },
            )))
        })
        .child(section("SETTINGS"))
        .child(if files.web_config.is_none() && files.appsettings.is_empty() {
            div().text_xs().text_color(theme.muted_foreground).child("No web.config or appsettings in its folder.").into_any_element()
        } else {
            config.into_any_element()
        })
        .child(section("LOGS"))
        .child(h_flex().child(Button::new("insp-logs").icon(Lucide::BookOpen).label("Check log folders").xsmall().on_click(move |_, _, cx| {
            let _ = w_logs.update(cx, |this, cx| this.iis_check_logs(id_logs.clone(), cx));
        })))
        .child(div().pt_2().child(
            Button::new("insp-deploy").label("Deploy a new version…").small().primary().w_full().on_click(move |_, window, cx| {
                let _ = w_deploy.update(cx, |this, cx| this.iis_deploy(id_deploy.clone(), window, cx));
            }),
        ))
        .into_any_element()
}

fn idle_text(minutes: Option<u64>) -> String {
    match minutes {
        Some(0) => "never".into(),
        Some(m) => format!("after {m} min idle"),
        None => "after 20 min idle (IIS default)".into(),
    }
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
    let releases_chip = files.releases.as_ref().map(|r| format!("releases · {}", r.current));
    let env = np_core::detect_environment(std::path::Path::new(&app.physical_path.replace('\\', "/")))
        .or_else(|| np_core::detect_environment(std::path::Path::new(&app.site)));

    // The pool it runs in: state, controls, moving.
    let pool = server.pool(&app.pool);
    let pool_state = pool.map_or(State::Unknown, |p| p.state);
    // Who else runs in this pool (a recycle restarts them all).
    let sharing: Vec<String> = server
        .apps_in_pool(&app.pool)
        .map(|a| {
            let addr = address(server.site(&a.site), &a.path).unwrap_or_else(|| a.display_name());
            if a.site == app.site { addr } else { format!("{addr} (site {})", a.site) }
        })
        .collect();
    let pool_pill = {
        let sharing = sharing.clone();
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
                    // (The inspector says this when it is open.)
                    .when(sharing.len() > 1 && v.selected_app.is_none(), |el| {
                        el.child(div().text_xs().text_color(theme.muted_foreground).child(format!("· {} apps", sharing.len())))
                    })
                    .child(Icon::new(IconName::ChevronDown).xsmall().text_color(theme.muted_foreground)),
            )
            .dropdown_menu(move |mut menu, window, cx| {
                let info = if pids.is_empty() {
                    format!("Pool {pool_name} · {}", pool_state.label())
                } else {
                    format!("Pool {pool_name} · {} · PID {}", pool_state.label(), pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", "))
                };
                menu = menu.label(info);
                if sharing.len() > 1 {
                    menu = menu.label(format!("Runs {} applications (a recycle restarts all):", sharing.len()));
                    for a in &sharing {
                        menu = menu.label(format!("   {a}"));
                    }
                    menu = menu.separator();
                }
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
                {
                    let (ws0, id) = (ws.clone(), app_id.clone());
                    menu = menu
                        .item(PopupMenuItem::new("Deploy a new version…").on_click(move |_, window, cx| {
                            let _ = ws0.update(cx, |this, cx| this.iis_deploy(id.clone(), window, cx));
                        }));
                    match &files.releases {
                        Some(r) => {
                            let (ws, id) = (ws.clone(), app_id.clone());
                            menu = menu
                                .label(format!("Release folders · live: {} · {} kept", r.current, r.count))
                                .item(PopupMenuItem::new("Stop using release folders…").on_click(move |_, window, cx| {
                                    let _ = ws.update(cx, |this, cx| this.iis_stop_releases(id.clone(), window, cx));
                                }));
                        }
                        None if files.exists => {
                            let (ws, id) = (ws.clone(), app_id.clone());
                            menu = menu.item(PopupMenuItem::new("Deploy by release folders…").on_click(move |_, window, cx| {
                                let _ = ws.update(cx, |this, cx| this.iis_use_releases(id.clone(), window, cx));
                            }));
                        }
                        None => {}
                    }
                    menu = menu.separator();
                }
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
                    let (ws2, app2) = (ws.clone(), app_id.clone());
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("Find in this folder…").on_click(move |_, window, cx| {
                            let _ = ws1.update(cx, |this, cx| this.open_folder_search(Some(folder1.clone()), window, cx));
                        }))
                        .item(PopupMenuItem::new("Check log folders").on_click(move |_, _, cx| {
                            let _ = ws2.update(cx, |this, cx| this.iis_check_logs(app2.clone(), cx));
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

    // One click away, shown on hover: settings, folder, logs, health, browse.
    let app_id = app.appcmd_id();
    let quick = {
        let url = site.and_then(|s| s.url(&app.path));
        let config: Vec<PathBuf> = files.web_config.iter().chain(files.appsettings.iter()).cloned().collect();
        let act = |id: &'static str, icon: Lucide, tip: &'static str| {
            Button::new(SharedString::from(format!("{id}-{ai}"))).icon(icon).xsmall().ghost().tooltip(tip)
        };
        let (w1, w2, w3, w4) = (ws.clone(), ws.clone(), ws.clone(), ws.clone());
        let (folder, id1, id2) = (files.folder.clone(), app_id.clone(), app_id.clone());
        h_flex()
            .absolute()
            .right_0()
            .top_0()
            .h_full()
            .items_center()
            .pl_2()
            .gap_0p5()
            .bg(theme.muted)
            .rounded(px(4.))
            .invisible()
            .group_hover("iis-app-row", |s| s.visible())
            .when(!config.is_empty(), |el| {
                el.child(act("iis-q-config", Lucide::FileText, "Open web.config and appsettings").on_click(move |_, window, cx| {
                    let paths = config.clone();
                    let _ = w1.update(cx, |this, cx| this.iis_open_files(paths, window, cx));
                }))
            })
            .when(files.exists, |el| {
                el.child(act("iis-q-folder", Lucide::FolderOpen, "Open the folder in the sidebar").on_click(move |_, window, cx| {
                    let _ = w2.update(cx, |this, cx| this.iis_open_folder(folder.clone(), window, cx));
                }))
                .child(act("iis-q-logs", Lucide::BookOpen, "Check its log folders").on_click(move |_, _, cx| {
                    let _ = w3.update(cx, |this, cx| this.iis_check_logs(id1.clone(), cx));
                }))
            })
            .when(url.is_some(), |el| {
                el.child(act("iis-q-health", Lucide::CircleCheck, "Check that it answers (HTTP, from this server)").on_click(move |_, _, cx| {
                    let _ = w4.update(cx, |this, cx| this.iis_health_check(id2.clone(), cx));
                }))
            })
            .when_some(url, |el, url| {
                el.child(act("iis-q-browse", Lucide::ExternalLink, "Browse").on_click(move |_, _, cx| cx.open_url(&url)))
            })
    };
    // The inspector shows the selected one's.
    let health_chip = v
        .health
        .get(&app_id)
        .filter(|_| v.selected_app.as_deref() != Some(app_id.as_str()))
        .map(|h| health_chip(h.as_ref(), cx));
    let selected = v.selected_app.as_deref() == Some(app_id.as_str());

    let row = h_flex()
        .id(("iis-app-row", ai))
        .group("iis-app-row")
        .when(selected, |el| el.bg(theme.muted.opacity(0.6)))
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
                .id(("iis-app-name", ai))
                .relative()
                .flex_1()
                .min_w_0()
                .cursor_pointer()
                .on_click({
                    let id = app_id.clone();
                    cx.listener(move |this, _, _, cx| this.iis_select_app(id.clone(), cx))
                })
                // Over the end of the name, only while hovered.
                .child(quick)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(addr))
                        .when(!in_site, |el| {
                            el.child(div().text_xs().text_color(theme.muted_foreground).child(format!("site {}", app.site)))
                        })
                        .when_some(env, |el, e| el.child(crate::chrome::env_badge(e, &theme)))
                        .when(app.preload == Some(true), |el| el.child(tag_chip("preloaded".into(), cx)))
                        .when_some(releases_chip, |el, t| el.child(tag_chip(t, cx))),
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
        .when_some(health_chip, |el, c| el.child(c))
        .when(in_site, |el| el.child(pool_pill))
        .child(more);
    match v.checks.get(&app.appcmd_id()) {
        Some(check) => v_flex()
            .child(row)
            .child(log_check(app.appcmd_id(), check.as_deref(), 12. + 18. * depth as f32 + 26., cx))
            .into_any_element(),
        None => row.into_any_element(),
    }
}

/// "200 · 24 ms" (green), "503 · 12 ms" / "no answer" (red), "checking…".
pub(crate) fn health_chip(h: Option<&np_iis_manager::probe::Health>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (text, color, tip) = match h {
        None => ("checking…".to_string(), theme.muted_foreground, String::new()),
        Some(h @ np_iis_manager::probe::Health::Answered { status, .. }) => (
            h.label(),
            if h.is_up() { theme.success } else { theme.danger },
            match status {
                401 | 403 => "It runs and asks for a login (that counts as up).".to_string(),
                s if *s >= 500 => "It answers with a server error: check its logs and the Health of its web.config.".to_string(),
                _ => "It answers.".to_string(),
            },
        ),
        Some(h @ np_iis_manager::probe::Health::NoAnswer(why)) => (h.label(), theme.danger, why.clone()),
    };
    div()
        .id(SharedString::from(format!("health-{text}")))
        .px_1p5()
        .rounded(px(4.))
        .text_size(px(11.))
        .bg(color.opacity(0.12))
        .text_color(color)
        .child(text)
        .when(!tip.is_empty(), |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)))
        .into_any_element()
}

/// An application's log folders, checked, under its row: whether its
/// pool's identity can write to each, and the fix when it cannot.
fn log_check(app_id: String, check: Option<&crate::panels::IisState>, indent: f32, cx: &mut Context<Workspace>) -> Div {
    use np_iis::Verdict;
    let theme = cx.theme().clone();
    let ws = cx.entity().downgrade();
    let (again_ws, again_id, close_ws, close_id) = (ws.clone(), app_id.clone(), ws, app_id.clone());
    let header = h_flex()
        .gap_2()
        .items_center()
        .child(Icon::new(IconName::FolderOpen).xsmall().text_color(theme.muted_foreground))
        .child(div().text_xs().font_weight(FontWeight::MEDIUM).child("Log folders"))
        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(theme.muted_foreground).child(match check {
            Some(c) => format!("checked as {}", c.account),
            None => "Checking…".into(),
        }))
        .when(check.is_some(), |el| {
            el.child(
                Button::new(SharedString::from(format!("logs-again-{app_id}")))
                    .label("Check again")
                    .xsmall()
                    .ghost()
                    .on_click(move |_, _, cx| {
                        let _ = again_ws.update(cx, |this, cx| this.iis_check_logs(again_id.clone(), cx));
                    }),
            )
        })
        .child(
            Button::new(SharedString::from(format!("logs-close-{app_id}")))
                .icon(IconName::Close)
                .xsmall()
                .ghost()
                .tooltip("Hide")
                .on_click(move |_, _, cx| {
                    let _ = close_ws.update(cx, |this, cx| this.iis_close_check(&close_id, cx));
                }),
        );
    let mut block = v_flex()
        .ml(px(indent))
        .mr_2()
        .mb_2()
        .px_3()
        .py_2()
        .gap_1p5()
        .rounded(px(6.))
        .bg(theme.muted.opacity(0.35))
        .child(header);
    let Some(c) = check else { return block };
    if c.targets.is_empty() {
        return block.child(div().text_xs().text_color(theme.muted_foreground).child(
            "No log folders found: none in web.config (stdoutLogFile), appsettings (Serilog file sinks) or NLog.config. An app logging to the Event Log or a database has none to check.",
        ));
    }
    for (i, t) in c.targets.iter().enumerate() {
        let (label, color) = match (&t.verdict, t.exists) {
            (_, false) => ("Missing", theme.danger),
            (Some(Verdict::Writable { .. }), _) => ("Writable", theme.success),
            (Some(Verdict::Denied { .. }), _) => ("Write denied", theme.danger),
            (Some(Verdict::NotWritable), _) => ("Not writable", theme.danger),
            (None, true) => ("Not checked", theme.warning),
        };
        let detail = match &t.verdict {
            Some(Verdict::Writable { via }) => format!("via {via}"),
            Some(Verdict::Denied { via }) => format!("an explicit DENY for {via} blocks writing"),
            Some(Verdict::NotWritable) => "no permission lets it write".into(),
            None if !t.exists => "the folder does not exist: the app cannot create its logs".into(),
            None => t.note.clone().unwrap_or_default(),
        };
        let needs_fix = !matches!(t.verdict, Some(Verdict::Writable { .. }));
        let fix = np_iis::fix_commands(&t.target.folder, &c.account);
        block = block.child(
            h_flex()
                .gap_2()
                .items_start()
                .child(dot(color, 7.).mt(px(5.)))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(color).child(label))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        // Inside the app's folder: relative, as people say it.
                                        .child(match t.target.folder.strip_prefix(&c.site_root) {
                                            Ok(rel) if !rel.as_os_str().is_empty() => format!(
                                                "{}{}",
                                                rel.display(),
                                                std::path::MAIN_SEPARATOR
                                            ),
                                            _ => t.target.folder.display().to_string(),
                                        }),
                                )
                                .when(!t.target.enabled, |el| {
                                    el.child(div().text_xs().text_color(theme.muted_foreground).child("(logging off)"))
                                }),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                            "From {}{}",
                            t.target.source,
                            if detail.is_empty() { String::new() } else { format!(" · {detail}") }
                        ))),
                )
                .when(needs_fix, |el| {
                    el.child(
                        Button::new(SharedString::from(format!("logs-fix-{app_id}-{i}")))
                            .label("Copy fix")
                            .xsmall()
                            .outline()
                            .tooltip(format!("Run as administrator on the server:\n{}", fix.replace("\r\n", "\n")))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(fix.clone()))),
                    )
                }),
        );
    }
    block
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
                "IIS calls it {}. The name and tags are only in Sightframe (searchable in the filter); IIS is not changed.",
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
