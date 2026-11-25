//! The IIS tab: application pools, the sites and applications each one runs,
//! start / stop / recycle, and one-click access to a site's folder and files.
//!
//! Costs nothing until opened: the data is read when the tab opens (a few KB
//! even for a big server), states are refreshed every 5 s only while the tab is
//! the one in front, and closing the tab drops everything. On a machine
//! without IIS the tab is not offered, except in the demo
//! (`NOTEPADPRO_IIS_DEMO=<folder of appcmd output>`, see
//! crates/np-iis-manager/tests/fixtures/demo).

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_iis_manager::run::{self, Source};
use np_iis_manager::{Action, App as IisApp, Server, State};

use crate::workspace::{TabItem, Workspace};

/// What a site folder holds, looked up once per load (not on every frame).
#[derive(Clone, Debug, Default)]
pub struct AppFiles {
    /// The folder on this machine.
    pub folder: PathBuf,
    pub exists: bool,
    pub web_config: Option<PathBuf>,
    /// `appsettings.json` and `appsettings.*.json`.
    pub appsettings: Vec<PathBuf>,
}

pub struct IisView {
    pub id: u64,
    pub source: Source,
    pub server: Option<Server>,
    /// Per application (same order as `server.apps`).
    pub files: Vec<AppFiles>,
    pub error: Option<String>,
    pub loading: bool,
    pub elevated: bool,
    pub selected: Option<String>,
    pub filter: Entity<InputState>,
    /// An action running now: (action, pool or site name).
    pub busy: Option<(Action, String)>,
    _poll: Task<()>,
    _filter_sub: Subscription,
}

fn files_for(source: &Source, server: &Server) -> Vec<AppFiles> {
    server
        .apps
        .iter()
        .map(|a| {
            let folder = np_iis_manager::local_path(source, &a.physical_path);
            let web_config = Some(folder.join("web.config")).filter(|p| p.is_file());
            let mut appsettings: Vec<PathBuf> = std::fs::read_dir(&folder)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .map(|e| e.path())
                        .filter(|p| {
                            let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                            n.starts_with("appsettings") && n.ends_with(".json")
                        })
                        .collect()
                })
                .unwrap_or_default();
            appsettings.sort();
            AppFiles {
                exists: folder.is_dir(),
                folder,
                web_config,
                appsettings,
            }
        })
        .collect()
}

/// Whether this machine (or the demo) has an IIS to show: one file check.
pub(crate) fn iis_available() -> bool {
    Source::detect().is_some()
}

fn state_color(state: State, cx: &App) -> Hsla {
    let theme = cx.theme();
    match state {
        State::Started => theme.success,
        State::Stopped => theme.muted_foreground.opacity(0.6),
        State::Starting | State::Stopping => theme.warning,
        State::Unknown => theme.danger,
    }
}

fn dot(color: Hsla, size: f32) -> Div {
    div().size(px(size)).flex_shrink_0().rounded_full().bg(color)
}

impl Workspace {
    fn iis_ix(&self) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t, TabItem::Iis(_)))
    }

    pub(crate) fn iis_view_mut(&mut self) -> Option<&mut IisView> {
        self.tabs.iter_mut().find_map(|t| match t {
            TabItem::Iis(v) => Some(v),
            _ => None,
        })
    }

    /// Open the IIS tab (or bring it to the front).
    pub(crate) fn open_iis_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.iis_ix() {
            self.activate(ix, window, cx);
            return;
        }
        let Some(source) = Source::detect() else {
            self.notify_info("IIS is not installed on this machine.", window, cx);
            return;
        };
        let id = self.alloc_id();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter pools, sites, folders"));
        let filter_sub = cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify());
        // States every 5 s, only while the tab is in front; ends with the tab.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let Ok(job) = this.update(cx, |this, _| {
                    let front = matches!(this.tabs.get(this.active), Some(TabItem::Iis(v)) if v.id == id);
                    let v = this.iis_view_mut()?;
                    (front && v.busy.is_none() && !v.loading)
                        .then(|| Some((v.source.clone(), v.server.clone()?)))
                        .flatten()
                }) else {
                    break; // workspace gone
                };
                let Some((source, mut server)) = job else {
                    continue;
                };
                let result = cx
                    .background_spawn(async move { run::refresh(&source, &mut server).map(|_| server) })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    let Some(v) = this.iis_view_mut() else { return false };
                    if v.id != id {
                        return false;
                    }
                    if let Ok(server) = result {
                        v.server = Some(server);
                    }
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        });
        let view = IisView {
            id,
            elevated: matches!(source, Source::Fixtures(_)) || run::is_elevated(),
            source,
            server: None,
            files: Vec::new(),
            error: None,
            loading: true,
            selected: None,
            filter,
            busy: None,
            _poll: poll,
            _filter_sub: filter_sub,
        };
        self.tabs.push(TabItem::Iis(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
        self.iis_reload(cx);
    }

    /// Read every pool, site and application again.
    pub(crate) fn iis_reload(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view_mut() else { return };
        v.loading = true;
        let source = v.source.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    run::load(&source).map(|server| {
                        let files = files_for(&source, &server);
                        (server, files)
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(v) = this.iis_view_mut() else { return };
                v.loading = false;
                match result {
                    Ok((server, files)) => {
                        // Keep the selection; else the first pool.
                        if v.selected.as_ref().is_none_or(|s| server.pool(s).is_none()) {
                            v.selected = server.pools.first().map(|p| p.name.clone());
                        }
                        v.server = Some(server);
                        v.files = files;
                        v.error = None;
                    }
                    Err(e) => v.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn iis_select(&mut self, pool: String, cx: &mut Context<Self>) {
        if let Some(v) = self.iis_view_mut() {
            v.selected = Some(pool);
        }
        cx.notify();
    }

    /// Start / stop / recycle. Stopping or recycling asks first, naming every
    /// application it interrupts.
    fn iis_action(&mut self, action: Action, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view_mut() else { return };
        if !v.elevated {
            self.iis_offer_elevation(window, cx);
            return;
        }
        let Some(server) = &v.server else { return };
        let affected: Vec<String> = if action.is_pool() {
            server.apps_in_pool(&name).map(IisApp::display_name).collect()
        } else {
            server.apps_in_site(&name).map(IisApp::display_name).collect()
        };
        let what = if action.is_pool() { "pool" } else { "site" };
        let needs_confirm = matches!(action, Action::StopPool | Action::RecyclePool | Action::StopSite);
        if needs_confirm && !affected.is_empty() {
            let message = format!("{} {what} {name}?", action.verb());
            let effect = match action {
                Action::RecyclePool => "restarts",
                _ => "stops",
            };
            let detail = format!(
                "This {effect}: {}.{}",
                affected.join(", "),
                if action == Action::RecyclePool {
                    " Requests in flight finish first; new ones wait for the new worker process."
                } else {
                    ""
                }
            );
            let answer = window.prompt(
                PromptLevel::Warning,
                &message,
                Some(&detail),
                &[action.verb(), "Cancel"],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if answer.await == Ok(0) {
                    let _ = this.update_in(cx, |this, window, cx| this.iis_run(action, name, window, cx));
                }
            })
            .detach();
            return;
        }
        self.iis_run(action, name, window, cx);
    }

    pub(crate) fn iis_run(&mut self, action: Action, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view_mut() else { return };
        let Some(mut server) = v.server.clone() else { return };
        v.busy = Some((action, name.clone()));
        let source = v.source.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let n = name.clone();
            let result = cx
                .background_spawn(async move {
                    run::perform(&source, &mut server, action, &n)?;
                    // Read the real state back (a pool may fail to start).
                    run::refresh(&source, &mut server)?;
                    Ok::<_, String>(server)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(v) = this.iis_view_mut() else { return };
                v.busy = None;
                match result {
                    Ok(server) => {
                        v.server = Some(server);
                        cx.notify();
                    }
                    Err(e) => {
                        cx.notify();
                        this.notify_error(format!("{} {name}: {e}", action.verb()), window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn iis_offer_elevation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Info,
            "Starting, stopping and recycling need administrator rights.",
            Some("Restart NotePad Pro as administrator? Your open files are reopened; save your changes first."),
            &["Restart as Administrator", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                let files: Vec<PathBuf> = this
                    .tabs
                    .iter()
                    .filter_map(|t| match t {
                        TabItem::Doc(d) => d.path.clone(),
                        TabItem::Log(l) => Some(l.path.clone()),
                        _ => None,
                    })
                    .collect();
                match run::relaunch_elevated(&files) {
                    Ok(()) => cx.quit(),
                    Err(e) => this.notify_error(e, window, cx),
                }
            });
        })
        .detach();
    }

    fn iis_open_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        for p in paths {
            self.open_path(p, window, cx);
        }
    }

    fn iis_open_folder(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !folder.is_dir() {
            self.notify_error(format!("Folder not found: {}", folder.display()), window, cx);
            return;
        }
        self.settings.sidebar = true;
        self.add_folder(folder, cx);
        cx.notify();
    }

    fn iis_check_logs(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.run_iis_check(Some(folder), cx);
        self.set_panel(Some(crate::panels::Panel::Iis), cx);
    }
}

/// The tab's content.
pub fn render_iis(ws: &Workspace, v: &IisView, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let filter = v.filter.read(cx).value().trim().to_lowercase();

    let summary = match &v.server {
        Some(s) => format!("{} pools · {} sites · {} applications", s.pools.len(), s.sites.len(), s.apps.len()),
        None if v.loading => "Reading IIS…".into(),
        None => String::new(),
    };
    let chip = |text: &'static str, color: Hsla| {
        div()
            .px_1p5()
            .py_0p5()
            .rounded(px(4.))
            .text_xs()
            .text_color(color)
            .bg(color.opacity(0.12))
            .child(text)
    };
    let header = h_flex()
        .h(px(46.))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(Icon::new(IconName::Network).small().text_color(theme.muted_foreground))
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("IIS"))
        .child(div().text_xs().text_color(theme.muted_foreground).child(summary))
        .when(v.source.is_demo(), |el| el.child(chip("Demo data", theme.info)))
        .when(!v.elevated, |el| {
            el.child(
                Button::new("iis-elevate")
                    .label("Read-only · Restart as administrator")
                    .xsmall()
                    .ghost()
                    .text_color(theme.warning)
                    .on_click(cx.listener(|this, _, window, cx| this.iis_offer_elevation(window, cx))),
            )
        })
        .child(div().flex_1())
        .child(div().w(px(240.)).child(Input::new(&v.filter).small().cleanable(true)))
        .child(
            Button::new("iis-refresh")
                .icon(if v.loading { IconName::LoaderCircle } else { IconName::RefreshCw })
                .ghost()
                .small()
                .disabled(v.loading)
                .tooltip("Read pools and sites again (states also refresh every 5 s while this tab is open)")
                .on_click(cx.listener(|this, _, _, cx| this.iis_reload(cx))),
        );

    let Some(server) = &v.server else {
        let body = match (&v.error, v.loading) {
            (Some(e), _) => v_flex()
                .gap_3()
                .items_center()
                .child(div().text_sm().text_color(theme.danger).child(e.clone()))
                .child(
                    Button::new("iis-retry")
                        .label("Try again")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.iis_reload(cx))),
                ),
            (None, _) => v_flex().child(div().text_sm().text_color(theme.muted_foreground).child("Reading IIS…")),
        };
        return v_flex()
            .size_full()
            .child(header)
            .child(div().flex_1().flex().items_center().justify_center().child(body))
            .into_any_element();
    };

    // A pool matches the filter by its own name or any of its apps (site name,
    // app path, physical path).
    let matches = |pool: &str| {
        filter.is_empty()
            || pool.to_lowercase().contains(&filter)
            || server.apps_in_pool(pool).any(|a| {
                a.display_name().to_lowercase().contains(&filter) || a.physical_path.to_lowercase().contains(&filter)
            })
    };

    // Left: pools.
    let mut list = v_flex().gap_px().p_2().child(
        div()
            .px_2()
            .pt_1()
            .pb_1p5()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.muted_foreground)
            .child("APPLICATION POOLS"),
    );
    let mut shown = 0;
    for (i, pool) in server.pools.iter().enumerate() {
        if !matches(&pool.name) {
            continue;
        }
        shown += 1;
        let selected = v.selected.as_deref() == Some(pool.name.as_str());
        let n = server.apps_in_pool(&pool.name).count();
        let name = pool.name.clone();
        list = list.child(
            h_flex()
                .id(("iis-pool", i))
                .h(px(30.))
                .px_2()
                .gap_2()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .when(selected, |el| el.bg(theme.sidebar_accent))
                .when(!selected, |el| el.hover(|s| s.bg(theme.sidebar_accent.opacity(0.5))))
                .child(dot(state_color(pool.state, cx), 8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_sm()
                        .when(pool.state == State::Stopped, |el| el.text_color(theme.muted_foreground))
                        .child(pool.name.clone()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(if n == 1 { "1 app".to_string() } else { format!("{n} apps") }),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.iis_select(name.clone(), cx))),
        );
    }
    if shown == 0 {
        list = list.child(div().px_2().py_1().text_sm().text_color(theme.muted_foreground).child("No match"));
    }
    let left = div()
        .id("iis-pools")
        .w(px(270.))
        .flex_shrink_0()
        .h_full()
        .overflow_y_scroll()
        .border_r_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .child(list);

    // Right: the selected pool.
    let detail: AnyElement = match v.selected.as_deref().and_then(|s| server.pool(s)) {
        None => div()
            .p_6()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child("Select a pool.")
            .into_any_element(),
        Some(pool) => {
            let busy_here = |a: Action, n: &str| v.busy.as_ref().is_some_and(|(ba, bn)| *ba == a && bn == n);
            let any_busy = v.busy.is_some();
            let pool_button = |id: &'static str, action: Action, icon: IconName, cx: &mut Context<Workspace>| {
                let name = pool.name.clone();
                Button::new(id)
                    .icon(if busy_here(action, &pool.name) { IconName::LoaderCircle } else { icon })
                    .label(action.verb())
                    .small()
                    .disabled(any_busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.iis_action(action, name.clone(), window, cx)
                    }))
            };
            let running = matches!(pool.state, State::Started | State::Starting);
            let actions = h_flex()
                .gap_1p5()
                .when(running, |el| {
                    el.child(pool_button("iis-recycle", Action::RecyclePool, IconName::RotateCw, cx))
                        .child(pool_button("iis-stop", Action::StopPool, IconName::Square, cx))
                })
                .when(!running, |el| el.child(pool_button("iis-start", Action::StartPool, IconName::Play, cx)));

            let fact = |label: &'static str, value: String, mono: bool| {
                v_flex()
                    .gap_0p5()
                    .min_w(px(150.))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(label))
                    .child(
                        div()
                            .text_sm()
                            .when(mono, |el| el.font_family(theme.mono_font_family.clone()))
                            .child(value),
                    )
            };
            let pids = if pool.pids.is_empty() {
                "Not running".to_string()
            } else {
                pool.pids.iter().map(|p| format!("PID {p}")).collect::<Vec<_>>().join(", ")
            };
            let facts = h_flex()
                .flex_wrap()
                .gap_x_8()
                .gap_y_3()
                .child(fact("Runtime", pool.runtime_label(), false))
                .child(fact("Pipeline", pool.pipeline.clone(), false))
                .child(fact("Runs as", pool.account(), true))
                .child(fact("Start mode", pool.start_mode.clone(), false))
                .child(fact("Worker process", pids, false));

            let apps: Vec<(usize, &IisApp)> =
                server.apps.iter().enumerate().filter(|(_, a)| a.pool == pool.name).collect();
            let mut cards = v_flex().gap_2();
            if apps.is_empty() {
                cards = cards.child(
                    div().text_sm().text_color(theme.muted_foreground).child("No site or application uses this pool."),
                );
            }
            for (ai, app) in apps {
                cards = cards.child(app_card(ws, v, server, ai, app, cx));
            }

            v_flex()
                .gap_5()
                .p_5()
                .child(
                    h_flex()
                        .gap_2p5()
                        .items_center()
                        .child(dot(state_color(pool.state, cx), 10.))
                        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(pool.name.clone()))
                        .child(div().text_sm().text_color(theme.muted_foreground).child(pool.state.label()))
                        .child(div().flex_1())
                        .child(actions),
                )
                .child(facts)
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(format!(
                                    "SITES AND APPLICATIONS · {}",
                                    server.apps_in_pool(&pool.name).count()
                                )),
                        )
                        .child(cards),
                )
                .into_any_element()
        }
    };

    v_flex()
        .size_full()
        .child(header)
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .items_start()
                .child(left)
                .child(div().id("iis-detail").flex_1().min_w_0().h_full().overflow_y_scroll().child(detail)),
        )
        .into_any_element()
}

/// One application under the selected pool: where it lives, its addresses,
/// its site's state, and what can be opened.
fn app_card(
    _ws: &Workspace,
    v: &IisView,
    server: &Server,
    ai: usize,
    app: &IisApp,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let files = v.files.get(ai).cloned().unwrap_or_default();
    let site = server.site(&app.site);
    let site_state = site.map_or(State::Unknown, |s| s.state);
    let url = site.and_then(|s| s.url(&app.path));
    let env = np_core::detect_environment(Path::new(&app.physical_path.replace('\\', "/")))
        .or_else(|| np_core::detect_environment(Path::new(&app.site)));
    let any_busy = v.busy.is_some();
    let site_busy = v.busy.as_ref().is_some_and(|(a, n)| !a.is_pool() && *n == app.site);

    let site_running = matches!(site_state, State::Started | State::Starting);
    let site_action = if site_running { Action::StopSite } else { Action::StartSite };
    let site_name = app.site.clone();
    // Only the root application controls its site (sub-apps share it).
    let site_control = (app.path == "/").then(|| {
        Button::new(("iis-site", ai))
            .icon(if site_busy {
                IconName::LoaderCircle
            } else if site_running {
                IconName::Square
            } else {
                IconName::Play
            })
            .label(if site_running { "Stop site" } else { "Start site" })
            .xsmall()
            .ghost()
            .disabled(any_busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.iis_action(site_action, site_name.clone(), window, cx)
            }))
    });

    let link = |id: &'static str, icon: IconName, label: String| {
        Button::new((id, ai)).icon(icon).label(label).xsmall().ghost()
    };
    let mut buttons = h_flex().gap_0p5().flex_wrap();
    {
        let folder = files.folder.clone();
        buttons = buttons.child(
            link("iis-folder", IconName::FolderOpen, "Open folder".into())
                .disabled(!files.exists)
                .on_click(cx.listener(move |this, _, window, cx| this.iis_open_folder(folder.clone(), window, cx))),
        );
    }
    if let Some(wc) = files.web_config.clone() {
        buttons = buttons.child(
            link("iis-webconfig", IconName::FileText, "web.config".into())
                .on_click(cx.listener(move |this, _, window, cx| this.iis_open_files(vec![wc.clone()], window, cx))),
        );
    }
    if !files.appsettings.is_empty() {
        let list = files.appsettings.clone();
        let label = if list.len() == 1 { "appsettings".to_string() } else { format!("appsettings ({})", list.len()) };
        buttons = buttons.child(
            link("iis-appsettings", IconName::FileText, label)
                .on_click(cx.listener(move |this, _, window, cx| this.iis_open_files(list.clone(), window, cx))),
        );
    }
    if files.exists {
        let folder = files.folder.clone();
        buttons = buttons.child(
            link("iis-search", IconName::Search, "Search".into())
                .tooltip("Find in this site's folder")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_folder_search(Some(folder.clone()), window, cx)
                })),
        );
        let folder = files.folder.clone();
        buttons = buttons.child(
            link("iis-logs", IconName::TriangleAlert, "Check log folders".into())
                .tooltip("Log folders from web.config / appsettings / NLog, and whether the pool can write them")
                .on_click(cx.listener(move |this, _, _, cx| this.iis_check_logs(folder.clone(), cx))),
        );
    }
    if let Some(url) = url.clone() {
        buttons = buttons.child(
            link("iis-browse", IconName::ExternalLink, "Browse".into())
                .tooltip(url.clone())
                .on_click(move |_, _, cx| cx.open_url(&url)),
        );
    }

    let mut bindings = h_flex().gap_1().flex_wrap();
    if let Some(site) = site {
        for b in &site.bindings {
            bindings = bindings.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(4.))
                    .bg(theme.muted)
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(b.label()),
            );
        }
    }

    v_flex()
        .p_3()
        .gap_1p5()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::Globe).small().text_color(theme.muted_foreground))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(app.display_name()))
                .when_some(env, |el, e| el.child(crate::chrome::env_badge(e, &theme)))
                .child(div().flex_1())
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(dot(state_color(site_state, cx), 7.))
                        .child(format!("Site {}", site_state.label().to_lowercase())),
                )
                .children(site_control),
        )
        .child(
            div()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(if files.exists { theme.muted_foreground } else { theme.danger })
                .child(app.physical_path.clone()),
        )
        .child(bindings)
        .child(buttons)
}
