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
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_iis_manager::run::{self, Source};
use np_iis_manager::{Action, App as IisApp, Change, PoolSettings, Server, State};

use crate::iis_edit::Form;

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
    /// Folders directly inside (not hidden ones), sorted; at most 200.
    pub subfolders: Vec<SubFolder>,
    pub subfolders_capped: bool,
    /// Deployed by release folders: the folder is `Site\current`.
    pub releases: Option<ReleaseInfo>,
    /// What it runs on, and how to install it when the server lacks it.
    pub runtime: Option<(String, Option<np_formats::runtime::InstallHelp>)>,
}

/// A site deployed by release folders, as read from its folder.
#[derive(Clone, Debug, Default)]
pub struct ReleaseInfo {
    /// The site's own folder (`Site\`).
    pub site: PathBuf,
    /// The release `current` points to.
    pub current: String,
    /// How many releases are kept.
    pub count: usize,
    /// A switch whose recycle was not confirmed (the app closed between).
    pub switching: bool,
}

/// A folder inside an application's folder.
#[derive(Clone, Debug, Default)]
pub struct SubFolder {
    pub name: String,
    /// Why it looks like an application of its own ("has web.config",
    /// ".NET app", "ASP.NET bin"), or `None` (logs, static files, …).
    pub app_hint: Option<&'static str>,
}

/// Does `dir` hold an application: a web.config, a .NET app
/// (`*.runtimeconfig.json`), an ASP.NET `bin` folder with DLLs, or
/// `default.aspx`? Looks at no more than 200 entries.
fn app_hint(dir: &Path) -> Option<&'static str> {
    let names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .take(200)
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    if names.iter().any(|n| n == "web.config") {
        return Some("has web.config");
    }
    if names.iter().any(|n| n.ends_with(".runtimeconfig.json")) {
        return Some(".NET app");
    }
    if names.iter().any(|n| n == "default.aspx") {
        return Some("ASP.NET page");
    }
    let bin_dlls = names.iter().any(|n| n == "bin")
        && std::fs::read_dir(dir.join("bin")).is_ok_and(|rd| {
            rd.filter_map(|e| e.ok()).take(200).any(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".dll"))
        });
    bin_dlls.then_some("ASP.NET bin")
}

/// Most folders listed per application folder (upload folders can hold
/// thousands).
const MAX_SUBFOLDERS: usize = 200;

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
    /// The site shown in the Sites view.
    pub selected_site: Option<String>,
    pub filter: Entity<InputState>,
    /// An action running now: (action, pool or site name).
    pub busy: Option<(Action, String)>,
    /// Configuration changes being applied now.
    pub applying: bool,
    /// Bumped by every reload and change: a state poll that started before
    /// one must not write its older copy of the server back.
    pub generation: u64,
    /// Deploys that did not finish (the app closed mid-way): their folder
    /// and what was deployed.
    pub unfinished: Vec<(PathBuf, String)>,
    /// Log-folder checks shown under an application's row, by its appcmd
    /// id: `None` while running.
    pub checks: std::collections::HashMap<String, Option<std::rc::Rc<crate::panels::IisState>>>,
    /// The application shown in the inspector (appcmd id).
    pub selected_app: Option<String>,
    /// HTTP checks by appcmd id: `None` while running.
    pub health: std::collections::HashMap<String, Option<np_iis_manager::probe::Health>>,
    /// Certificates bound to HTTPS ports (read after each load; Windows).
    pub certs: std::collections::HashMap<String, np_iis_manager::probe::CertInfo>,
    /// CPU and memory of the open panel's worker processes, and the
    /// sample they were worked out from (for the next CPU figure).
    pub usage: Vec<np_iis_manager::workers::Usage>,
    pub usage_prev: Option<(std::time::Instant, Vec<np_iis_manager::workers::Sample>)>,
    /// Recent events and security software, by pool: `None` while reading.
    pub history: std::collections::HashMap<String, Option<std::rc::Rc<crate::iis_history::PoolHistory>>>,
    _poll: Task<()>,
    _filter_sub: Subscription,
}

fn files_for(source: &Source, server: &Server) -> Vec<AppFiles> {
    // What this server has (the demo: a server with only .NET 6).
    let installed = if source.is_demo() {
        np_services::diagnose::installed_for(&np_services::Source::Demo(PathBuf::new()))
    } else {
        np_services::diagnose::installed()
    };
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
            let mut names: Vec<String> = std::fs::read_dir(&folder)
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|n| !n.starts_with('.'))
                        .take(MAX_SUBFOLDERS + 1)
                        .collect()
                })
                .unwrap_or_default();
            let subfolders_capped = names.len() > MAX_SUBFOLDERS;
            names.truncate(MAX_SUBFOLDERS);
            names.sort_by_key(|n| n.to_lowercase());
            let subfolders = names
                .into_iter()
                .map(|name| SubFolder { app_hint: app_hint(&folder.join(&name)), name })
                .collect();
            let releases = np_deploy::release::Releases::of(&folder).map(|r| ReleaseInfo {
                current: r.current().unwrap_or_default(),
                count: r.manifest.releases.len(),
                switching: r.manifest.switching.is_some(),
                site: r.site,
            });
            let runtime = installed.as_ref().and_then(|inst| app_runtime(&folder, web_config.as_deref(), inst));
            AppFiles {
                exists: folder.is_dir(),
                releases,
                runtime,
                folder,
                web_config,
                appsettings,
                subfolders,
                subfolders_capped,
            }
        })
        .collect()
}

/// What an IIS application runs on: its `*.runtimeconfig.json` (.NET), or
/// web.config's `targetFramework` (.NET Framework), against what the server
/// has; with install help when it lacks it.
fn app_runtime(folder: &std::path::Path, web_config: Option<&std::path::Path>, inst: &np_services::diagnose::Installed) -> Option<(String, Option<np_formats::runtime::InstallHelp>)> {
    use np_formats::runtime::{Host, Need, friendly, install_help, missing, netfx_help, netfx_wanted, parse_runtimeconfig};
    let mut configs: Vec<PathBuf> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".runtimeconfig.json"))
        .collect();
    configs.sort();
    if let Some(cfg) = configs.first()
        && let Some(need) = std::fs::read_to_string(cfg).ok().as_deref().and_then(parse_runtimeconfig)
    {
        return Some(match &need {
            Need::SelfContained => ("Self-contained: it brings its own .NET".into(), None),
            Need::Frameworks { frameworks, .. } => (
                frameworks.iter().map(friendly).collect::<Vec<_>>().join(" + "),
                install_help(&missing(&need, &inst.runtimes), Host::Iis),
            ),
        });
    }
    let wanted = netfx_wanted(&std::fs::read_to_string(web_config?).ok()?)?;
    Some((format!(".NET Framework {wanted}"), netfx_help(&wanted, inst.netfx_release)))
}

/// Deploys left unfinished, from every application's deploy folder.
fn unfinished_deploys() -> Vec<(PathBuf, String)> {
    let Some(root) = crate::deploy_ui::deploys_root() else { return Vec::new() };
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|app| {
            let mut out: Vec<(PathBuf, String)> = np_deploy::run::unfinished(&app.path())
                .into_iter()
                .map(|d| (d.dir.clone(), d.journal.label.clone()))
                .collect();
            // Unreadable records: no label (shown with their path).
            out.extend(np_deploy::run::unreadable(&app.path()).into_iter().map(|p| (p, String::new())));
            out
        })
        .collect()
}

/// Whether this machine (or the demo) has an IIS to show: one file check.
pub(crate) fn iis_available() -> bool {
    Source::detect().is_some()
}

pub(crate) fn state_color(state: State, cx: &App) -> Hsla {
    let theme = cx.theme();
    match state {
        State::Started => theme.success,
        State::Stopped => theme.muted_foreground.opacity(0.6),
        State::Starting | State::Stopping => theme.warning,
        State::Unknown => theme.danger,
    }
}

pub(crate) fn dot(color: Hsla, size: f32) -> Div {
    div().size(px(size)).flex_shrink_0().rounded_full().bg(color)
}

impl Workspace {
    pub(crate) fn iis_ix(&self) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t, TabItem::Iis(_)))
    }

    pub(crate) fn iis_view(&self) -> Option<&IisView> {
        self.tabs.iter().find_map(|t| match t {
            TabItem::Iis(v) => Some(v),
            _ => None,
        })
    }

    /// A site's name as shown: the friendly name given to it, else IIS's.
    pub(crate) fn site_title(&self, site: &str) -> String {
        match self.settings.iis_sites.get(site) {
            Some(n) if !n.label.is_empty() => n.label.clone(),
            _ => site.to_string(),
        }
    }

    /// Open `site` in a tab of its own (or bring it to the front).
    pub(crate) fn iis_open_site_tab(&mut self, site: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| matches!(t, TabItem::IisSite { site: s, .. } if *s == site)) {
            self.activate(ix, window, cx);
            return;
        }
        let id = self.alloc_id();
        // Next to the IIS tab and the other site tabs.
        let at = self
            .tabs
            .iter()
            .rposition(|t| matches!(t, TabItem::Iis(_) | TabItem::IisSite { .. }))
            .map_or(self.tabs.len(), |i| i + 1);
        self.tabs.insert(at, TabItem::IisSite { id, site });
        self.activate(at, window, cx);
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
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter: name, tag, host, folder"));
        let filter_sub = cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify());
        // States every 5 s, only while the tab is in front and the window
        // active (on the server, each poll runs appcmd three times); ends
        // with the tab.
        // Every 5 s while states change; when nothing changed, 10 then 15 s
        // (each poll is three appcmd runs, ~90 ms of CPU on a server).
        let poll = cx.spawn_in(window, async move |this, cx| {
            let mut wait = 5u64;
            let mut seen_generation = 0u64;
            loop {
                cx.background_executor().timer(Duration::from_secs(wait)).await;
                let Ok(job) = this.update_in(cx, |this, window, _| {
                    let front = crate::workspace::in_front(window)
                        && matches!(this.tabs.get(this.active), Some(TabItem::Iis(v)) if v.id == id)
                            | matches!(this.tabs.get(this.active), Some(TabItem::IisSite { .. }));
                    let v = this.iis_view_mut()?;
                    // The worker processes of the pool whose panel is open.
                    let pids: Vec<u32> = v
                        .selected_app
                        .as_ref()
                        .and_then(|id| {
                            let server = v.server.as_ref()?;
                            let app = server.apps.iter().find(|a| &a.appcmd_id() == id)?;
                            Some(server.pool(&app.pool)?.pids.clone())
                        })
                        .unwrap_or_default();
                    (front && v.busy.is_none() && !v.applying && !v.loading)
                        .then(|| Some((v.source.clone(), v.server.clone()?, v.generation, pids)))
                        .flatten()
                }) else {
                    break; // workspace gone
                };
                let Some((source, mut server, generation, pids)) = job else {
                    wait = 5;
                    continue;
                };
                let demo = matches!(source, Source::Fixtures(_));
                let (result, samples) = cx
                    .background_spawn(async move {
                        let samples = if demo {
                            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                            np_iis_manager::workers::demo_sample(&pids, secs)
                        } else {
                            np_iis_manager::workers::sample(&pids)
                        };
                        (run::refresh(&source, &mut server).map(|_| server), samples)
                    })
                    .await;
                let now = std::time::Instant::now();
                let alive = this.update(cx, |this, cx| {
                    let v = this.iis_view_mut()?;
                    if v.id != id {
                        return None;
                    }
                    // CPU from the change since the last sample.
                    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
                    let shown = match &v.usage_prev {
                        Some((at, before)) => np_iis_manager::workers::usage(before, &samples, now - *at, cpus),
                        None => np_iis_manager::workers::usage(&[], &samples, Duration::ZERO, cpus),
                    };
                    let usage_changed = shown != v.usage;
                    v.usage = shown;
                    v.usage_prev = (!samples.is_empty()).then_some((now, samples));
                    if usage_changed {
                        cx.notify();
                    }
                    // Not if IIS was read again or changed meanwhile; and a
                    // redraw only when a state did change.
                    if let (Ok(server), true) = (result, v.generation == generation)
                        && v.server.as_ref() != Some(&server)
                    {
                        v.server = Some(server);
                        cx.notify();
                        return Some(true);
                    }
                    Some(false)
                });
                let Ok(Some(changed)) = alive else { break };
                // Something happened (a state, or IIS read again after a
                // change): back to the quick pace.
                wait = if changed || generation != seen_generation { 5 } else { (wait + 5).min(15) };
                seen_generation = generation;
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
            selected_site: None,
            filter,
            busy: None,
            applying: false,
            generation: 0,
            unfinished: Vec::new(),
            checks: Default::default(),
            selected_app: None,
            health: Default::default(),
            certs: Default::default(),
            history: Default::default(),
            usage: Vec::new(),
            usage_prev: None,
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
        v.generation += 1;
        let source = v.source.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    run::load(&source).map(|server| {
                        let files = files_for(&source, &server);
                        (server, files, unfinished_deploys())
                    })
                })
                .await;
            let mut gone: Vec<String> = Vec::new();
            let _ = this.update(cx, |this, cx| {
                let mut wanted = this.session.iis_wanted.take();
                let Some(v) = this.iis_view_mut() else { return };
                v.loading = false;
                match result {
                    Ok((server, files, unfinished)) => {
                        v.unfinished = unfinished;
                        // Reopened from the session: what was selected then.
                        if let Some((pool, site)) = wanted.take() {
                            for (what, name, found) in [
                                ("Pool", &pool, pool.as_ref().is_some_and(|p| server.pool(p).is_some())),
                                ("Site", &site, site.as_ref().is_some_and(|s| server.site(s).is_some())),
                            ] {
                                if let (Some(n), false) = (name, found) {
                                    gone.push(format!("{what} {n} is no longer in IIS."));
                                }
                            }
                            v.selected = pool.or(v.selected.take());
                            v.selected_site = site.or(v.selected_site.take());
                        }
                        // Keep the selection; else the first pool.
                        if v.selected.as_ref().is_none_or(|s| server.pool(s).is_none()) {
                            v.selected = server.pools.first().map(|p| p.name.clone());
                        }
                        if v.selected_site.as_ref().is_none_or(|s| server.site(s).is_none()) {
                            v.selected_site = server.sites.first().map(|s| s.name.clone());
                        }
                        v.server = Some(server);
                        v.files = files;
                        v.error = None;
                        // Certificates of HTTPS bindings, quietly after.
                        if matches!(v.source, Source::Appcmd) {
                            cx.spawn(async move |this, cx| {
                                let certs = cx.background_spawn(async { np_iis_manager::probe::ssl_certs() }).await;
                                let _ = this.update(cx, |this, cx| {
                                    if let Some(v) = this.iis_view_mut() {
                                        v.certs = certs;
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    Err(e) => v.error = Some(e),
                }
                cx.notify();
            });
            // A pool or site that was open before is gone: say so (no crash,
            // the first one is shown instead).
            if !gone.is_empty()
                && let Some(handle) = cx.update(|cx| cx.try_global::<crate::MainWindow>().map(|m| m.handle))
            {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.notify_info(gone.join(" "), window, cx));
                });
            }
        })
        .detach();
    }

    /// Show `app_id` in the inspector (again: hide it).
    pub(crate) fn iis_select_app(&mut self, app_id: String, cx: &mut Context<Self>) {
        if let Some(v) = self.iis_view_mut() {
            v.selected_app = if v.selected_app.as_deref() == Some(app_id.as_str()) { None } else { Some(app_id) };
            // Another pool's figures are not this one's.
            v.usage.clear();
            v.usage_prev = None;
        }
        self.iis_sample_now(cx);
        cx.notify();
    }

    /// Sample the open panel's worker processes now (memory at once; CPU
    /// from the next sample, on the tab's refresh).
    pub(crate) fn iis_sample_now(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view() else { return };
        let Some(pids) = v.selected_app.as_ref().and_then(|id| {
            let server = v.server.as_ref()?;
            let app = server.apps.iter().find(|a| &a.appcmd_id() == id)?;
            Some(server.pool(&app.pool)?.pids.clone())
        }) else {
            return;
        };
        if pids.is_empty() {
            return;
        }
        let demo = matches!(v.source, Source::Fixtures(_));
        cx.spawn(async move |this, cx| {
            let samples = cx
                .background_spawn(async move {
                    if demo {
                        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                        np_iis_manager::workers::demo_sample(&pids, secs)
                    } else {
                        np_iis_manager::workers::sample(&pids)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.iis_view_mut() {
                    v.usage = np_iis_manager::workers::usage(&[], &samples, Duration::ZERO, 1);
                    v.usage_prev = (!samples.is_empty()).then_some((std::time::Instant::now(), samples));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// GET the application's address on this server (on demand only).
    pub(crate) fn iis_health_check(&mut self, app_id: String, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view_mut() else { return };
        let Some(server) = &v.server else { return };
        let Some(app) = server.apps.iter().find(|a| a.appcmd_id() == app_id) else { return };
        let Some(site) = server.site(&app.site) else { return };
        // The first web binding (https first: that is what people use).
        let mut web: Vec<&np_iis_manager::Binding> = site.bindings.iter().filter(|b| b.is_web()).collect();
        web.sort_by_key(|b| b.protocol != "https");
        let Some((binding, url)) = web.first().and_then(|b| Some(((*b).clone(), b.url(&app.path)?))) else { return };
        if v.source.is_demo() {
            v.health.insert(app_id, Some(np_iis_manager::probe::Health::NoAnswer("demo data: not checked".into())));
            cx.notify();
            return;
        }
        v.health.insert(app_id.clone(), None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let h = cx.background_spawn(async move { np_iis_manager::probe::http_check(&url, &binding) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.iis_view_mut() {
                    v.health.insert(app_id, Some(h));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn iis_select(&mut self, pool: String, cx: &mut Context<Self>) {
        if let Some(v) = self.iis_view_mut() {
            v.selected = Some(pool);
        }
        cx.notify();
    }

    /// Start / stop / recycle. Stopping or recycling asks first, naming every
    /// application it interrupts.
    pub(crate) fn iis_action(&mut self, action: Action, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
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
                // Cancel first: the default, so Enter or Space changes nothing.
                &["Cancel", action.verb()],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| {
                if answer.await == Ok(1) {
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

    /// Apply configuration changes (reviewed in `iis_edit`): a backup of the
    /// IIS configuration first, then each change; then read IIS again.
    pub(crate) fn iis_apply(
        &mut self,
        changes: Vec<Change>,
        webconfig: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.iis_view_mut() else { return };
        if v.applying || v.busy.is_some() {
            return;
        }
        let demo = v.source.is_demo();
        // A new application's parent web.config first, so the child never
        // runs with the parent's handlers. Never written for the demo (its
        // folders are the test fixtures).
        let mut file_note = String::new();
        if let Some(path) = webconfig {
            if demo {
                file_note = format!(" (Demo: {} was not changed.)", path.display());
            } else {
                match self.iis_exclude_children(&path) {
                    Ok(Some(true)) => {
                        file_note = format!(" {} updated; History has the version before.", path.display());
                    }
                    Ok(Some(false)) => {
                        file_note = format!(" {} updated (History is off in this run: no copy of the version before).", path.display());
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.notify_error(format!("Nothing was changed: {e}"), window, cx);
                        return;
                    }
                }
            }
        }
        let Some(v) = self.iis_view_mut() else { return };
        let Some(mut server) = v.server.clone() else { return };
        v.applying = true;
        v.generation += 1;
        let source = v.source.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let total = changes.len();
            let (server, result) = cx
                .background_spawn(async move {
                    let r = run::apply(&source, &mut server, &changes);
                    (server, r)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(v) = this.iis_view_mut() else { return };
                v.applying = false;
                v.generation += 1;
                let demo = v.source.is_demo();
                if demo {
                    // The demo's state lives in memory: show the changed copy.
                    v.files = files_for(&v.source, &server);
                    v.server = Some(server);
                }
                let undo = |backup: &Option<String>| {
                    backup
                        .as_ref()
                        .map(|b| format!(" IIS configuration backup: {b} (appcmd restore backup {b} undoes it)."))
                        .unwrap_or_default()
                };
                match result {
                    Ok(applied) => {
                        let msg = format!(
                            "Done: {} change{}.{}{}",
                            applied.done,
                            if applied.done == 1 { "" } else { "s" },
                            undo(&applied.backup),
                            file_note
                        );
                        this.notify_info(msg, window, cx);
                    }
                    Err((applied, e)) => {
                        let msg = format!("{} of {total} changes done, then: {e}{}", applied.done, undo(&applied.backup));
                        this.notify_error(msg, window, cx);
                    }
                }
                // What IIS really holds now (a command may have done more or less).
                if !demo {
                    this.iis_reload(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Wrap the sections of `path` (a web.config) that child applications
    /// would inherit, saved like an edit: refused when the file is open with
    /// unsaved changes; History keeps the versions before and after.
    /// `Ok(None)`: nothing needed it; `Ok(Some(kept))`: done, and whether
    /// History has the version before.
    fn iis_exclude_children(&mut self, path: &Path) -> Result<Option<bool>, String> {
        let dirty = self.tabs.iter().any(|t| matches!(t, TabItem::Doc(d) if d.dirty && d.path.as_deref() == Some(path)));
        if dirty {
            return Err(format!("{} has unsaved changes in a tab: save or close it first", path.display()));
        }
        let loaded = np_core::load(path).map_err(|e| e.to_string())?;
        if loaded.lossy {
            return Err(format!("{} has bytes that are not valid text in its encoding", path.display()));
        }
        let Some(text) = np_formats::webconfig::exclude_from_children(&loaded.text)? else {
            return Ok(None);
        };
        let kept = self.snapshot(path, &loaded.bytes, np_history::Reason::Manual, Some("Before adding a child application".into()));
        let (bytes, _) =
            np_core::save_atomic(path, &text, loaded.encoding, loaded.line_ending).map_err(|e| e.to_string())?;
        self.snapshot(path, &bytes, np_history::Reason::Saved, None);
        Ok(Some(kept))
    }

    /// Finish (copy the rest, bring it back) or roll back a deploy that was
    /// cut short.
    fn iis_resume_deploy(&mut self, dir: PathBuf, finish: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut d = np_deploy::run::Deploy::open(&dir)?;
                    if finish {
                        let never = std::sync::atomic::AtomicBool::new(false);
                        d.copy(&never, |_, _| {})?;
                        d.bring_online()?;
                        Ok(format!("Finished the deploy of {}: it is online.", d.journal.label))
                    } else {
                        d.rollback()?;
                        Ok(format!("Rolled back the deploy of {}: the previous version is online.", d.journal.label))
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(m) => this.notify_info(m, window, cx),
                    Err::<String, String>(e) => this.notify_error(e, window, cx),
                }
                this.iis_reload(cx);
            });
        })
        .detach();
    }

    fn iis_offer_elevation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Info,
            "Starting, stopping and recycling need administrator rights.",
            Some("Restart Sightframe as administrator? Your open files are reopened; save your changes first."),
            &["Cancel", "Restart as Administrator"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(1) {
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

    pub(crate) fn iis_open_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        for p in paths {
            self.open_path(p, window, cx);
        }
    }

    pub(crate) fn iis_open_folder(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !folder.is_dir() {
            self.notify_error(format!("Folder not found: {}", folder.display()), window, cx);
            return;
        }
        self.settings.sidebar = true;
        self.add_folder(folder, cx);
        cx.notify();
    }

    /// Check an application's log folders, shown under its row (as its
    /// pool's identity; ACLs are read off the UI thread).
    pub(crate) fn iis_check_logs(&mut self, app_id: String, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view_mut() else { return };
        let Some(server) = &v.server else { return };
        let Some((ai, app)) = server.apps.iter().enumerate().find(|(_, a)| a.appcmd_id() == app_id) else { return };
        let Some(folder) = v.files.get(ai).map(|f| f.folder.clone()) else { return };
        let account = server.pool(&app.pool).map(|p| p.account());
        v.checks.insert(app_id.clone(), None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let state = cx.background_spawn(async move { crate::panels::IisState::check(folder, account) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.iis_view_mut()
                    && let Some(slot) = v.checks.get_mut(&app_id)
                {
                    *slot = Some(std::rc::Rc::new(state));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Settle an unconfirmed release switch: recycle (keep the new release)
    /// or point back and recycle (the previous one).
    pub(crate) fn iis_settle_switch(&mut self, app_id: String, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.iis_view_mut() else { return };
        if !v.elevated {
            self.iis_offer_elevation(window, cx);
            return;
        }
        let Some(server) = &v.server else { return };
        let Some((ai, app)) = server.apps.iter().enumerate().find(|(_, a)| a.appcmd_id() == app_id) else { return };
        let (Some(folder), pool, source) = (v.files.get(ai).map(|f| f.folder.clone()), app.pool.clone(), v.source.clone()) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut r = np_deploy::release::Releases::of(&folder).ok_or("The release folders cannot be read")?;
                    if !keep {
                        r.switch_back()?;
                    }
                    np_iis_manager::run::run_action(&source, Action::RecyclePool, &pool)?;
                    r.confirm()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(e) = result {
                    this.notify_error(e, window, cx);
                }
                this.iis_reload(cx);
            });
        })
        .detach();
    }

    pub(crate) fn iis_close_check(&mut self, app_id: &str, cx: &mut Context<Self>) {
        if let Some(v) = self.iis_view_mut() {
            v.checks.remove(app_id);
        }
        cx.notify();
    }
}

/// A site's own tab: that site's page, from the IIS tab's data.
pub fn render_site_tab(ws: &Workspace, site: &str, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(v) = ws.iis_view() else {
        return div().p_6().text_sm().text_color(theme.muted_foreground).child("The IIS tab is closed.").into_any_element();
    };
    let body = match &v.server {
        Some(server) if server.site(site).is_some() => crate::iis_sites::site_detail(ws, v, server, Some(site), true, cx),
        Some(_) => div()
            .p_6()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(format!("IIS has no site named {site} any more."))
            .into_any_element(),
        None if v.loading => div().p_6().text_sm().text_color(theme.muted_foreground).child("Reading IIS…").into_any_element(),
        None => div().p_6().text_sm().text_color(theme.danger).child(v.error.clone().unwrap_or_default()).into_any_element(),
    };
    v_flex()
        .size_full()
        .child(div().id("iis-site-tab").flex_1().min_h_0().overflow_y_scroll().child(body))
        .into_any_element()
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
        .when(ws.settings.read_only, |el| el.child(chip("Read-only mode", theme.warning)))
        .when(!v.elevated && !ws.settings.read_only, |el| {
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
        .when(v.server.is_some(), |el| {
            let by_pool = ws.settings.iis_by_pool;
            let mode = |id: &'static str, label: &'static str, pools: bool, cx: &mut Context<Workspace>| {
                Button::new(id).label(label).xsmall().ghost().selected(by_pool == pools).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.settings.iis_by_pool = pools;
                        this.settings_dirty = true;
                        cx.notify();
                    },
                ))
            };
            el.child(
                h_flex()
                    .gap_0p5()
                    .p_0p5()
                    .rounded(px(6.))
                    .bg(theme.muted)
                    .child(mode("iis-mode-sites", "Sites", false, cx))
                    .child(mode("iis-mode-pools", "Pools", true, cx)),
            )
        })
        .child(div().w(px(220.)).flex_shrink(1.).child(Input::new(&v.filter).small().cleanable(true)))
        .when(v.server.is_some(), |el| {
            let ws_new = cx.entity().downgrade();
            // "Application in a site": the selected site, else one to choose
            // (never a guess: the first is usually Default Web Site).
            let pre = Some(v.selected_site.clone().unwrap_or_default());
            el.child(
                Button::new("iis-new")
                    .icon(IconName::Plus)
                    .label("New")
                    .xsmall()
                    .ghost()
                    .disabled(v.applying)
                    .dropdown_menu(move |menu, _, _| {
                        let (a, b, c, pre) = (ws_new.clone(), ws_new.clone(), ws_new.clone(), pre.clone());
                        menu.item(PopupMenuItem::new("New site…").on_click(move |_, window, cx| {
                            let _ = a.update(cx, |this, cx| this.iis_edit(Form::NewSite, None, window, cx));
                        }))
                        .item(PopupMenuItem::new("Application in a site…").on_click(move |_, window, cx| {
                            let _ = c.update(cx, |this, cx| this.iis_edit_into(Form::NewSite, None, pre.clone(), window, cx));
                        }))
                        .item(PopupMenuItem::new("New application pool…").on_click(move |_, window, cx| {
                            let _ = b.update(cx, |this, cx| this.iis_edit(Form::NewPool, None, window, cx));
                        }))
                    }),
            )
        })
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
            let never_sleep: Vec<Change> = {
                let settings = PoolSettings::never_sleep().changed_from(pool);
                let mut c = Vec::new();
                if !settings.is_empty() {
                    c.push(Change::PoolSettings { pool: pool.name.clone(), settings });
                }
                c.extend(
                    server
                        .apps_in_pool(&pool.name)
                        .filter(|a| a.preload != Some(true))
                        .map(|a| Change::Preload { app: a.appcmd_id(), on: true }),
                );
                c
            };
            let pool_name = pool.name.clone();
            let actions = h_flex()
                .gap_1p5()
                .when(!never_sleep.is_empty(), |el| {
                    el.child(
                        Button::new("iis-never-sleep")
                            .icon(IconName::Sun)
                            .label("Never sleep")
                            .small()
                            .ghost()
                            .disabled(any_busy || v.applying)
                            .tooltip("Always running, no idle timeout, applications preloaded: no slow first request")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.iis_review(never_sleep.clone(), window, cx)
                            })),
                    )
                })
                .child(
                    Button::new("iis-pool-settings")
                        .icon(IconName::Settings)
                        .label("Settings")
                        .small()
                        .ghost()
                        .disabled(any_busy || v.applying)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.iis_edit(Form::Pool(pool_name.clone()), None, window, cx)
                        })),
                )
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
                .child(fact("When idle", capitalize(&np_iis_manager::idle_label(pool.idle_minutes())), false))
                .child(fact("Recycling", capitalize(&np_iis_manager::recycle_label(pool.recycle_minutes())), false))
                .child(fact("Worker process", pids, false));

            let apps: Vec<(usize, &IisApp)> =
                server.apps.iter().enumerate().filter(|(_, a)| a.pool == pool.name).collect();
            let mut cards = v_flex().rounded(theme.radius).border_1().border_color(theme.border).overflow_hidden();
            if apps.is_empty() {
                cards = cards.child(
                    div().p_3().text_sm().text_color(theme.muted_foreground).child("No site or application uses this pool."),
                );
            }
            for (ai, app) in apps {
                cards = cards.child(crate::iis_sites::app_row(v, server, ai, app, false, 0, cx));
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

    // The Sites view instead (the default).
    let (left, detail) = if ws.settings.iis_by_pool {
        (left, detail)
    } else {
        let sites = div()
            .id("iis-sites")
            .w(px(270.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(
                v_flex()
                    .child(
                        h_flex()
                            .pl_4()
                            .pr_2()
                            .pt_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child("SITES"),
                            )
                            .child(crate::iis_sites::group_menu(&ws.settings.iis_group, cx)),
                    )
                    .child(crate::iis_sites::site_list(ws, v, server, &filter, cx)),
            );
        // The site shown is one the filter lets through: the selected one,
        // else the first match.
        let shown = v
            .selected_site
            .as_deref()
            .filter(|s| crate::iis_sites::site_visible(ws, server, s, &filter))
            .map(str::to_string)
            .or_else(|| server.sites.iter().find(|s| crate::iis_sites::site_visible(ws, server, &s.name, &filter)).map(|s| s.name.clone()));
        (sites, crate::iis_sites::site_detail(ws, v, server, shown.as_deref(), false, cx))
    };

    // Deploys cut short: the site may still show "Updating".
    let mut banners = v_flex();
    for (i, (dir, label)) in v.unfinished.iter().enumerate() {
        if label.is_empty() {
            let path = dir.clone();
            banners = banners.child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .bg(theme.warning.opacity(0.12))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Icon::new(IconName::TriangleAlert).small().text_color(theme.warning))
                    .child(div().flex_1().min_w_0().text_sm().child(format!(
                        "A deploy record cannot be read ({}). It may be a deploy that did not finish: deploys of that application wait until it is fixed or removed.",
                        dir.display()
                    )))
                    .child(
                        Button::new(("dep-bad", i))
                            .label("Open it")
                            .xsmall()
                            .on_click(cx.listener(move |this, _, window, cx| this.iis_open_files(vec![path.clone()], window, cx))),
                    ),
            );
            continue;
        }
        let (d1, d2) = (dir.clone(), dir.clone());
        banners = banners.child(
            h_flex()
                .px_4()
                .py_2()
                .gap_3()
                .items_center()
                .bg(theme.warning.opacity(0.12))
                .border_b_1()
                .border_color(theme.border)
                .child(Icon::new(IconName::TriangleAlert).small().text_color(theme.warning))
                .child(div().flex_1().text_sm().child(format!(
                    "The deploy of {label} did not finish: the site may still show its \"Updating\" page."
                )))
                .child(
                    Button::new(("dep-finish", i))
                        .label("Finish it")
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| this.iis_resume_deploy(d1.clone(), true, window, cx))),
                )
                .child(
                    Button::new(("dep-undo", i))
                        .label("Roll back")
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| this.iis_resume_deploy(d2.clone(), false, window, cx))),
                ),
        );
    }

    // A release switch whose recycle was never confirmed (the app closed in
    // between): IIS serves either release until the pool recycles.
    if let Some(server) = &v.server {
        for (ai, app) in server.apps.iter().enumerate() {
            let Some(r) = v.files.get(ai).and_then(|f| f.releases.as_ref()).filter(|r| r.switching) else { continue };
            let label = crate::iis_sites::address(server.site(&app.site), &app.path).unwrap_or_else(|| app.display_name());
            let (id1, id2) = (app.appcmd_id(), app.appcmd_id());
            banners = banners.child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .bg(theme.warning.opacity(0.12))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(Icon::new(IconName::TriangleAlert).small().text_color(theme.warning))
                    .child(div().flex_1().text_sm().child(format!(
                        "{label} was switched to release {} but {} was not recycled: IIS may serve either release until it is.",
                        r.current, app.pool
                    )))
                    .child(
                        Button::new(("rel-recycle", ai))
                            .label("Recycle now")
                            .xsmall()
                            .on_click(cx.listener(move |this, _, window, cx| this.iis_settle_switch(id1.clone(), true, window, cx))),
                    )
                    .child(
                        Button::new(("rel-back", ai))
                            .label("Switch back")
                            .xsmall()
                            .on_click(cx.listener(move |this, _, window, cx| this.iis_settle_switch(id2.clone(), false, window, cx))),
                    ),
            );
        }
    }

    v_flex()
        .size_full()
        .child(header)
        .child(banners)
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

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
