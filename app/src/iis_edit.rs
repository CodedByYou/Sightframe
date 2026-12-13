//! Changing IIS from the IIS tab: pool settings, "never sleep", the pool an
//! application runs in, an application's folder, new pools and sites.
//!
//! Every change goes through one review: what changes, which applications
//! restart, what to watch out for, and the exact appcmd commands (copyable,
//! to repeat on other servers). Applying takes an IIS configuration backup
//! first (`np_iis_manager::run::apply`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_iis_manager::{Change, Pool, PoolSettings, Server, script};

use crate::workspace::Workspace;

/// What the dialog edits before the review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// Settings of an existing pool.
    Pool(String),
    NewPool,
    NewSite,
    /// The folder of an application (its appcmd name, `Api/`).
    Folder(String),
    /// Make a folder below an application an application of its own.
    Promote {
        site: String,
        /// URL path: `/tools`, `/api/v2`.
        path: String,
        physical_path: String,
        /// The application it is below (appcmd name).
        parent: String,
        /// The parent's web.config on this machine, if it has one.
        parent_web_config: Option<PathBuf>,
    },
    /// Straight to the review (never sleep, move, preload).
    Review,
}

pub struct IisEdit {
    ws: WeakEntity<Workspace>,
    server: Server,
    elevated: bool,
    demo: bool,
    form: Form,
    /// Set: the review stage, with these changes.
    review: Option<Vec<Change>>,
    error: Option<String>,
    // Pool settings (existing or new pool, or the new site's new pool).
    runtime: String,
    pipeline: String,
    start_mode: String,
    enable_32bit: bool,
    auto_start: bool,
    idle: Entity<InputState>,
    recycle: Entity<InputState>,
    // New pool / new site / folder.
    name: Entity<InputState>,
    folder: Entity<InputState>,
    port: Entity<InputState>,
    host: Entity<InputState>,
    /// New site / new application: run it in this existing pool; `None`
    /// makes a pool named after it.
    site_pool: Option<String>,
    /// New application: the parent's web.config sections it would inherit
    /// (`None`: nothing, or no web.config), or why it could not be read.
    inherits: Result<Option<Vec<String>>, String>,
    /// New application: keep the parent's sections to the parent.
    exclude: bool,
    /// The name of a pool made for it (`site_pool` is `None`).
    pool_name: Entity<InputState>,
    /// Review: the appcmd commands shown (folded away by default).
    show_commands: bool,
    /// New site: what the folder looks like ("ASP.NET Core app"), shown
    /// next to the runtime chosen from it.
    detected: Option<&'static str>,
    /// New site: the name last filled in from the folder (replaced while the
    /// person has not typed their own).
    auto_name: Option<String>,
    /// New site from a folder: the existing sites it can go into instead.
    sites: Vec<SiteChoice>,
    /// Set: the folder becomes an application of this site, not a new site.
    into_site: Option<String>,
    /// Opened as "Application in a site" with no site chosen yet: no new
    /// site is offered until one is picked (or "A new site" is).
    pick_site: bool,
    /// That application's URL path (`/api`).
    app_path: Entity<InputState>,
    /// The path last filled in from the folder (replaced while the person
    /// has not typed their own).
    auto_path: Option<String>,
    /// The application it would be below: (appcmd name, pool, web.config).
    parent: Option<(String, String, Option<PathBuf>)>,
    _subs: Vec<Subscription>,
}

/// What runs in `dir`, for a new site's pool: (.NET runtime, why).
/// `""` is No managed code.
fn detect_runtime(dir: &Path) -> Option<(&'static str, &'static str)> {
    let names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .take(500)
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    if names.iter().any(|n| n.ends_with(".runtimeconfig.json")) {
        return Some(("", "ASP.NET Core app"));
    }
    let web_config = std::fs::read_to_string(dir.join("web.config")).unwrap_or_default();
    if web_config.contains("aspNetCore") || web_config.contains("AspNetCoreModule") {
        return Some(("", "ASP.NET Core app (web.config)"));
    }
    let classic = names.iter().any(|n| n.ends_with(".aspx") || n == "global.asax")
        || std::fs::read_dir(dir.join("bin")).is_ok_and(|rd| {
            rd.filter_map(|e| e.ok()).take(500).any(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".dll"))
        });
    if classic {
        return Some(("v4.0", "ASP.NET (.NET Framework) app"));
    }
    if names.iter().any(|n| n == "index.html" || n == "index.htm" || n == "default.htm") {
        return Some(("", "static files"));
    }
    None
}

/// Applications already served from `folder` (compared without case and
/// trailing slashes; `%SystemDrive%` read as `C:`).
fn served_from(server: &Server, folder: &str) -> Vec<String> {
    let norm = |p: &str| {
        p.trim()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
            .replace("%systemdrive%", "c:")
    };
    let want = norm(folder);
    if want.is_empty() {
        return Vec::new();
    }
    server.apps.iter().filter(|a| norm(&a.physical_path) == want).map(|a| a.display_name()).collect()
}

/// A pool name from a folder or path segment: letters, digits, `-`, `_`, `.`.
fn pool_name_from(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect()
}

/// An existing site a folder can be added to, as an application of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteChoice {
    pub name: String,
    /// As shown: the label given to it in Sightframe, else IIS's name.
    pub title: String,
    /// Where it answers: `api.contoso.com, *:8080`.
    pub addresses: String,
    /// Its applications: (URL path, appcmd name, pool, web.config on this machine).
    pub apps: Vec<(String, String, String, Option<PathBuf>)>,
}

/// `api.contoso.com`, `api.contoso.com:8443`, `any name :8080`: one web
/// binding as people know it (no port for a host name on http 80 or https
/// 443; always the port for a binding without one, which answers every name).
fn binding_label(b: &np_iis_manager::Binding) -> String {
    if b.host.is_empty() {
        return format!("any name :{}", b.port);
    }
    let default = (b.protocol == "http" && b.port == "80") || (b.protocol == "https" && b.port == "443");
    if default { b.host.to_lowercase() } else { format!("{}:{}", b.host.to_lowercase(), b.port) }
}

/// Every web binding of `site`, without repeats.
pub(crate) fn site_addresses(site: &np_iis_manager::Site) -> String {
    let mut out: Vec<String> = Vec::new();
    for b in site.bindings.iter().filter(|b| b.is_web()) {
        let l = binding_label(b);
        if !out.contains(&l) {
            out.push(l);
        }
    }
    if out.is_empty() { "no web address".into() } else { out.join(", ") }
}

/// The URL path of a new application: `/api`, `/api/v2` (a leading `/` is
/// added; no trailing one).
fn check_app_path(p: &str) -> Result<String, String> {
    let t = p.trim().trim_end_matches('/');
    if t.is_empty() {
        return Err("Path: where it answers below the site, e.g. /api.".into());
    }
    let t = if t.starts_with('/') { t.to_string() } else { format!("/{t}") };
    if t.split('/').skip(1).any(|s| s.is_empty() || s == "." || s == "..") || t.chars().any(|c| "\\?*:\"<>|%#".contains(c)) {
        return Err(format!("Path: \"{p}\" is not a URL path such as /api or /api/v2."));
    }
    Ok(t)
}

/// The application a new one at `path` is below: the deepest whose path is
/// `path`'s parent (the site's root `/` if none).
fn parent_app<'a>(apps: &'a [(String, String, String, Option<PathBuf>)], path: &str) -> Option<&'a (String, String, String, Option<PathBuf>)> {
    let path = path.to_lowercase();
    apps.iter()
        .filter(|(p, ..)| {
            let p = p.trim_end_matches('/').to_lowercase();
            p.is_empty() || path.starts_with(&format!("{p}/"))
        })
        .max_by_key(|(p, ..)| p.trim_end_matches('/').len())
}

/// What a new application inherits from its parent's web.config.
fn read_inherits(parent_web_config: Option<&PathBuf>) -> Result<Option<Vec<String>>, String> {
    match parent_web_config {
        None => Ok(None),
        Some(p) => match std::fs::read_to_string(p) {
            Err(e) => Err(format!("Could not read {}: {e}", p.display())),
            Ok(text) => match np_formats::webconfig::inheritance(&text) {
                Ok(np_formats::webconfig::Inheritance::Inherited(s)) => Ok(Some(s)),
                Ok(np_formats::webconfig::Inheritance::Excluded) => Ok(None),
                Err(e) => Err(e),
            },
        },
    }
}

/// A host name for a binding: lower case letters, digits, hyphens and dots
/// (a leading `*.` for a wildcard), as it appears in the browser's address bar.
pub(crate) fn check_host(host: &str) -> Result<String, String> {
    let h = host.trim().to_lowercase();
    if h.is_empty() {
        return Ok(h);
    }
    if h.contains("://") {
        return Err("Host name: just the name, without http:// (e.g. api.contoso.com).".into());
    }
    if h.contains('/') || h.contains(':') || h.contains(' ') {
        return Err("Host name: just the name, without a path, port or spaces (e.g. api.contoso.com).".into());
    }
    let body = h.strip_prefix("*.").unwrap_or(&h);
    let ok = body.len() <= 253
        && body.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if !ok {
        return Err(format!("Host name: \"{host}\" is not a valid name (letters, digits, hyphens, separated by dots)."));
    }
    Ok(h)
}

fn minutes_text(m: Option<u64>) -> String {
    m.map(|m| m.to_string()).unwrap_or_default()
}

impl IisEdit {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ws: WeakEntity<Workspace>,
        server: Server,
        elevated: bool,
        demo: bool,
        form: Form,
        review: Option<Vec<Change>>,
        sites: Vec<SiteChoice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Settings shown: the pool's own, or for a new application's new
        // pool, its parent's (the child usually runs the same stack).
        let pool = match &form {
            Form::Pool(name) => server.pool(name).cloned(),
            Form::Promote { parent, .. } => server.app_by_id(parent).and_then(|a| server.pool(&a.pool)).cloned(),
            _ => None,
        };
        let input = |value: String, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let folder_value = match &form {
            Form::Folder(app) => server.app_by_id(app).map(|a| a.physical_path.clone()).unwrap_or_default(),
            _ => String::new(),
        };
        // A new application: same pool as its parent unless chosen otherwise
        // (IIS itself would put it in DefaultAppPool), and what it would
        // inherit from the parent's web.config.
        let (site_pool, inherits) = match &form {
            Form::Promote { parent, parent_web_config, .. } => {
                (server.app_by_id(parent).map(|a| a.pool.clone()), read_inherits(parent_web_config.as_ref()))
            }
            _ => (None, Ok(None)),
        };
        // The next free port from 8080, for a new site.
        let used: BTreeSet<String> =
            server.sites.iter().flat_map(|s| s.bindings.iter().map(|b| b.port.clone())).collect();
        let port = (8080..9000).map(|p| p.to_string()).find(|p| !used.contains(p)).unwrap_or_default();
        // A new pool's suggested name: for an application, its parent's pool
        // and the folder (ApiPool-admin-tools); for a site, the site's name.
        let suggested = match &form {
            Form::Promote { path, .. } => {
                let leaf = pool_name_from(path.rsplit('/').next().unwrap_or(path));
                match &site_pool {
                    Some(parent) => format!("{parent}-{leaf}"),
                    None => leaf,
                }
            }
            _ => String::new(),
        };
        let pool_name = input(
            suggested,
            if form == Form::NewSite { "Named after the site, or the application's path" } else { "Same as the site's name" },
            window,
            cx,
        );
        let folder = input(folder_value, r"C:\inetpub\MySite", window, cx);
        let app_path = input(String::new(), "/api", window, cx);
        let subs = vec![
            cx.subscribe_in(&folder, window, |this: &mut Self, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::Change) {
                    this.folder_changed(window, cx);
                }
            }),
            cx.subscribe_in(&app_path, window, |this: &mut Self, _, e: &InputEvent, _, cx| {
                if matches!(e, InputEvent::Change) {
                    this.find_parent(cx);
                }
            }),
        ];
        IisEdit {
            show_commands: false,
            pool_name,
            detected: None,
            auto_name: None,
            sites,
            into_site: None,
            pick_site: false,
            app_path,
            auto_path: None,
            parent: None,
            _subs: subs,
            ws,
            elevated,
            demo,
            review,
            error: None,
            runtime: pool.as_ref().map_or(String::new(), |p| p.runtime.clone()),
            pipeline: pool.as_ref().map_or("Integrated".into(), |p| p.pipeline.clone()),
            start_mode: pool.as_ref().map_or("OnDemand".into(), |p| p.start_mode.clone()),
            enable_32bit: pool.as_ref().and_then(|p| p.enable_32bit).unwrap_or(false),
            auto_start: pool.as_ref().and_then(|p| p.auto_start).unwrap_or(true),
            idle: input(minutes_text(pool.as_ref().and_then(Pool::idle_minutes)), "IIS default (20)", window, cx),
            recycle: input(
                minutes_text(pool.as_ref().and_then(Pool::recycle_minutes)),
                "IIS default (1740 = 29 h)",
                window,
                cx,
            ),
            name: input(String::new(), "Name", window, cx),
            folder,
            port: input(port, "8080", window, cx),
            host: input(String::new(), "Any (optional, e.g. api.contoso.com)", window, cx),
            exclude: matches!(inherits, Ok(Some(_))),
            site_pool,
            inherits,
            server,
            form,
        }
    }

    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    /// Minutes from an input: empty leaves the setting alone.
    fn minutes(input: &Entity<InputState>, what: &str, cx: &App) -> Result<Option<u64>, String> {
        let t = Self::text(input, cx);
        if t.is_empty() {
            return Ok(None);
        }
        t.parse::<u64>().map(Some).map_err(|_| format!("{what}: a number of minutes (0 = never)."))
    }

    fn settings(&self, cx: &App) -> Result<PoolSettings, String> {
        Ok(PoolSettings {
            runtime: Some(self.runtime.clone()),
            pipeline: Some(self.pipeline.clone()),
            start_mode: Some(self.start_mode.clone()),
            idle_minutes: Self::minutes(&self.idle, "Idle timeout", cx)?,
            recycle_minutes: Self::minutes(&self.recycle, "Scheduled recycle", cx)?,
            enable_32bit: Some(self.enable_32bit),
            auto_start: Some(self.auto_start),
        })
    }

    fn check_name(&self, name: &str, what: &str) -> Result<(), String> {
        if name.is_empty() {
            return Err(format!("Give the {what} a name."));
        }
        if name.chars().any(|c| "/\\\"<>|:*?".contains(c)) {
            return Err(format!("A {what} name cannot contain / \\ \" < > | : * ?"));
        }
        Ok(())
    }

    /// The changes the form describes.
    fn build(&self, cx: &App) -> Result<Vec<Change>, String> {
        match &self.form {
            Form::Pool(name) => {
                let pool = self.server.pool(name).ok_or("The pool is gone; read IIS again.")?;
                let settings = self.settings(cx)?.changed_from(pool);
                if settings.is_empty() {
                    return Err("Nothing changed.".into());
                }
                Ok(vec![Change::PoolSettings { pool: name.clone(), settings }])
            }
            Form::NewPool => {
                let name = Self::text(&self.name, cx);
                self.check_name(&name, "pool")?;
                if self.server.pool(&name).is_some() {
                    return Err(format!("There is already a pool named {name}."));
                }
                Ok(vec![Change::AddPool { name, settings: self.settings(cx)? }])
            }
            Form::NewSite if self.into_site.is_some() => {
                let site = self.into_site.clone().unwrap_or_default();
                if self.server.site(&site).is_none() {
                    return Err(format!("There is no site named {site} any more: read IIS again."));
                }
                let folder = Self::text(&self.folder, cx);
                if folder.is_empty() {
                    return Err("Choose the application's folder.".into());
                }
                let path = check_app_path(&Self::text(&self.app_path, cx))?;
                if let Some(what) = self.server.path_taken(&site, &path) {
                    return Err(format!("{site}{path} is already {what}: choose another path."));
                }
                if let Err(e) = &self.inherits {
                    return Err(format!("{e}. Fix the parent's web.config first."));
                }
                let mut changes = Vec::new();
                let pool = match &self.site_pool {
                    Some(p) => p.clone(),
                    None => {
                        let typed = Self::text(&self.pool_name, cx);
                        let pool = if typed.is_empty() { pool_name_from(path.rsplit('/').next().unwrap_or(&path)) } else { typed };
                        self.check_name(&pool, "pool")?;
                        if self.server.pool(&pool).is_some() {
                            return Err(format!("A pool named {pool} exists already: pick it under Existing pool instead."));
                        }
                        changes.push(Change::AddPool { name: pool.clone(), settings: self.settings(cx)? });
                        pool
                    }
                };
                changes.push(Change::AddApp { site, path, physical_path: folder, pool });
                Ok(changes)
            }
            Form::NewSite if self.pick_site => Err("Choose the site it goes into (or A new site).".into()),
            Form::NewSite => {
                let name = Self::text(&self.name, cx);
                self.check_name(&name, "site")?;
                if self.server.site(&name).is_some() {
                    return Err(format!("There is already a site named {name}."));
                }
                let folder = Self::text(&self.folder, cx);
                if folder.is_empty() {
                    return Err("Choose the site's folder.".into());
                }
                let port: u16 = Self::text(&self.port, cx).parse().map_err(|_| "Port: a number such as 8080.")?;
                let host = check_host(&Self::text(&self.host, cx))?;
                let binding = format!("http/*:{port}:{host}");
                if let Some(other) = self.server.sites.iter().find(|s| {
                    s.bindings.iter().any(|b| b.protocol == "http" && b.port == port.to_string() && b.host.eq_ignore_ascii_case(&host))
                }) {
                    return Err(format!("Site {} already answers on http :{port}{}.", other.name, if host.is_empty() { String::new() } else { format!(" {host}") }));
                }
                let mut changes = Vec::new();
                let pool = match &self.site_pool {
                    Some(p) => p.clone(),
                    None => {
                        let typed = Self::text(&self.pool_name, cx);
                        let pool = if typed.is_empty() { name.clone() } else { typed };
                        self.check_name(&pool, "pool")?;
                        if self.server.pool(&pool).is_some() {
                            return Err(format!("A pool named {pool} exists already: pick it under Existing pool instead."));
                        }
                        changes.push(Change::AddPool { name: pool.clone(), settings: self.settings(cx)? });
                        pool
                    }
                };
                changes.push(Change::AddSite { name, physical_path: folder, binding, pool });
                Ok(changes)
            }
            Form::Folder(app) => {
                let path = Self::text(&self.folder, cx);
                let current = self.server.app_by_id(app).map(|a| a.physical_path.clone()).unwrap_or_default();
                if path.is_empty() || path == current {
                    return Err("Nothing changed.".into());
                }
                Ok(vec![Change::PhysicalPath { app: app.clone(), path }])
            }
            Form::Promote { site, path, physical_path, .. } => {
                if let Some(what) = self.server.path_taken(site, path) {
                    // appcmd would add it anyway and leave both, in a state its
                    // own delete cannot undo.
                    return Err(format!("{site}{path} is already {what}."));
                }
                if let Err(e) = &self.inherits {
                    return Err(format!("{e}. Fix the parent's web.config first."));
                }
                let mut changes = Vec::new();
                let pool = match &self.site_pool {
                    Some(p) => p.clone(),
                    None => {
                        let name = Self::text(&self.pool_name, cx);
                        self.check_name(&name, "pool")?;
                        if self.server.pool(&name).is_some() {
                            return Err(format!("A pool named {name} exists already: pick it under Existing pool instead."));
                        }
                        changes.push(Change::AddPool { name: name.clone(), settings: self.settings(cx)? });
                        name
                    }
                };
                changes.push(Change::AddApp {
                    site: site.clone(),
                    path: path.clone(),
                    physical_path: physical_path.clone(),
                    pool,
                });
                Ok(changes)
            }
            Form::Review => Ok(self.review.clone().unwrap_or_default()),
        }
    }

    fn show_review(&mut self, cx: &mut Context<Self>) {
        match self.build(cx) {
            Ok(changes) => {
                self.review = Some(changes);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(changes) = self.review.clone() else { return };
        let webconfig = self.webconfig_edit().map(|(p, _)| p);
        window.close_dialog(cx);
        let _ = self.ws.update(cx, |ws, cx| ws.iis_apply(changes, webconfig, window, cx));
    }

    fn browse_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.folder.update(cx, |s, cx| s.set_value(p.display().to_string(), window, cx));
                this.folder_changed(window, cx);
            });
        })
        .detach();
    }

    /// New site: the folder was chosen or typed. Fill in the name (unless
    /// the person typed one) and the pool's runtime from what is in it.
    fn folder_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form != Form::NewSite {
            return;
        }
        let folder = Self::text(&self.folder, cx);
        let dir = Path::new(&folder);
        // Either separator: a Windows path typed on any machine.
        let leaf = folder.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or_default().to_string();
        let name = Self::text(&self.name, cx);
        if !leaf.is_empty() && (name.is_empty() || self.auto_name.as_deref() == Some(name.as_str())) {
            self.name.update(cx, |s, cx| s.set_value(leaf.clone(), window, cx));
            self.auto_name = Some(leaf.clone());
        }
        // Into an existing site: `/api` from a folder named Api.
        let path = Self::text(&self.app_path, cx);
        let auto = format!("/{}", leaf.to_lowercase().replace(' ', "-"));
        if !leaf.is_empty() && (path.is_empty() || self.auto_path.as_deref() == Some(path.as_str())) {
            self.app_path.update(cx, |s, cx| s.set_value(auto.clone(), window, cx));
            self.auto_path = Some(auto);
            self.find_parent(cx);
        }
        self.detected = detect_runtime(dir).map(|(runtime, why)| {
            self.runtime = runtime.into();
            why
        });
        cx.notify();
    }

    /// The dialog's width: a new site or pool has a long form with wide
    /// rows; an application in a site a few short ones, which at that width
    /// made a wide, flat dialog.
    fn dialog_width(&self) -> f32 {
        // A new pool's settings (a dozen rows) need the width.
        let pool_fields = self.review.is_none() && self.site_pool.is_none();
        let short = match &self.form {
            Form::NewSite if self.pick_site && self.into_site.is_none() => true,
            Form::NewSite if self.into_site.is_some() => !pool_fields,
            Form::NewSite => false,
            Form::Promote { .. } => !pool_fields,
            Form::Folder(_) | Form::Review => true,
            Form::Pool(_) | Form::NewPool => false,
        };
        if short || self.review.is_some() { 540. } else { 640. }
    }

    /// New site from a folder: make a new site (`None`), or add the folder
    /// to an existing site as an application.
    fn set_into_site(&mut self, site: Option<String>, cx: &mut Context<Self>) {
        self.into_site = site;
        self.pick_site = false;
        self.error = None;
        if self.into_site.is_none() {
            self.parent = None;
            self.site_pool = None;
            self.inherits = Ok(None);
            self.exclude = false;
        }
        self.find_parent(cx);
        cx.notify();
    }

    /// Into an existing site: the application the new one is below (from the
    /// path typed), what it would inherit from its web.config, and its pool
    /// as the default (as for Make application).
    fn find_parent(&mut self, cx: &mut Context<Self>) {
        let Some(site) = self.into_site.as_ref().and_then(|s| self.sites.iter().find(|c| c.name == *s)) else { return };
        let path = check_app_path(&Self::text(&self.app_path, cx)).unwrap_or_else(|_| "/new".into());
        let found = parent_app(&site.apps, &path).map(|(_, id, pool, wc)| (id.clone(), pool.clone(), wc.clone()));
        if found == self.parent {
            return;
        }
        let old_pool = self.parent.as_ref().map(|(_, pool, _)| pool.clone());
        if self.site_pool.is_none() || self.site_pool == old_pool {
            self.site_pool = found.as_ref().map(|(_, pool, _)| pool.clone());
        }
        self.inherits = read_inherits(found.as_ref().and_then(|(.., wc)| wc.as_ref()));
        self.exclude = matches!(self.inherits, Ok(Some(_)));
        self.parent = found;
        cx.notify();
    }

    /// The web.config edit that goes with a new application, if any: its
    /// parent's, wrapped so the parent keeps those sections to itself.
    fn webconfig_edit(&self) -> Option<(PathBuf, Vec<String>)> {
        let path = match &self.form {
            Form::Promote { parent_web_config, .. } => parent_web_config.clone(),
            Form::NewSite if self.into_site.is_some() => self.parent.as_ref().and_then(|(.., wc)| wc.clone()),
            _ => None,
        }?;
        match &self.inherits {
            Ok(Some(sections)) if self.exclude => Some((path, sections.clone())),
            _ => None,
        }
    }

    /// The parent application whose web.config would be edited (appcmd name).
    fn edited_parent(&self) -> Option<String> {
        match &self.form {
            Form::Promote { parent, .. } => Some(parent.clone()),
            Form::NewSite if self.into_site.is_some() => self.parent.as_ref().map(|(id, ..)| id.clone()),
            _ => None,
        }
    }

    /// A new application: what it would inherit from its parent's
    /// web.config, with the switch that keeps it with the parent.
    fn inherit_rows(&self, parent_web_config: Option<&PathBuf>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let note: AnyElement = match (&self.inherits, parent_web_config) {
            (_, None) => div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("The parent has no web.config: nothing to inherit.")
                .into_any_element(),
            (Ok(None), Some(_)) => div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("The parent's web.config already keeps its settings to itself (inheritInChildApplications=\"false\").")
                .into_any_element(),
            (Ok(Some(sections)), Some(p)) => gpui_kit::component::switch::Switch::new("ap-exclude")
                .checked(self.exclude)
                .small()
                .label(format!(
                    "Keep the parent's <{}> out of the new application (edits {})",
                    sections.join(">, <"),
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                ))
                .on_click(cx.listener(|this, on: &bool, _, cx| {
                    this.exclude = *on;
                    cx.notify();
                }))
                .into_any_element(),
            (Err(e), _) => div().text_sm().text_color(theme.danger).child(e.clone()).into_any_element(),
        };
        let mut out = vec![note];
        if matches!(self.inherits, Ok(Some(_))) && !self.exclude {
            out.push(
                div()
                    .text_xs()
                    .text_color(theme.warning)
                    .child("Without it the new application inherits the parent's handlers and settings; the same entry in both gives a 500.19 error.")
                    .into_any_element(),
            );
        }
        out
    }

    /// New site from a folder: where it goes, a new site or one of the
    /// sites there are (with where each answers, since site names are often
    /// unhelpful).
    fn site_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = match self.into_site.as_ref().and_then(|s| self.sites.iter().find(|c| c.name == *s)) {
            Some(c) => format!("{} — {}", c.title, c.addresses),
            None if self.pick_site => "Choose a site…".to_string(),
            None => "A new site".to_string(),
        };
        let me = cx.entity().downgrade();
        let (sites, current, picking) = (self.sites.clone(), self.into_site.clone(), self.pick_site);
        Button::new("iis-into-site")
            .label(label)
            .xsmall()
            .dropdown_menu(move |mut menu, _, _| {
                let m = me.clone();
                menu = menu.item(PopupMenuItem::new("A new site").checked(current.is_none() && !picking).on_click(move |_, _, cx| {
                    let _ = m.update(cx, |this, cx| this.set_into_site(None, cx));
                }));
                menu = menu.separator();
                for c in &sites {
                    let (m, name) = (me.clone(), c.name.clone());
                    let text = if c.title == c.name { format!("{} — {}", c.name, c.addresses) } else { format!("{} ({}) — {}", c.title, c.name, c.addresses) };
                    menu = menu.item(PopupMenuItem::new(text).checked(current.as_deref() == Some(c.name.as_str())).on_click(
                        move |_, _, cx| {
                            let _ = m.update(cx, |this, cx| this.set_into_site(Some(name.clone()), cx));
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    /// Which pool: the parent's (a new application), a new one with a name,
    /// or any existing one from a menu (servers can have dozens).
    fn pool_picker(&self, parent_pool: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut row = h_flex().gap_1p5().items_center().flex_wrap();
        if let Some(parent) = parent_pool.clone() {
            let p = parent.clone();
            row = row.child(
                Button::new("pp-parent")
                    .label(format!("Parent's pool: {parent}"))
                    .xsmall()
                    .selected(self.site_pool.as_deref() == Some(parent.as_str()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.site_pool = Some(p.clone());
                        cx.notify();
                    })),
            );
        }
        row = row.child(Button::new("pp-new").label("New pool").xsmall().selected(self.site_pool.is_none()).on_click(
            cx.listener(|this, _, _, cx| {
                this.site_pool = None;
                cx.notify();
            }),
        ));
        let other = self.site_pool.clone().filter(|p| Some(p) != parent_pool.as_ref());
        let pools: Vec<String> = self.server.pools.iter().map(|p| p.name.clone()).collect();
        let me = cx.entity().downgrade();
        let current = other.clone();
        row = row.child(
            Button::new("pp-other")
                .label(match &other {
                    Some(p) => format!("Existing: {p}"),
                    None => format!("Existing pool ({})", pools.len()),
                })
                .xsmall()
                .selected(other.is_some())
                .dropdown_menu(move |mut menu, _, _| {
                    for p in &pools {
                        let (me, name) = (me.clone(), p.clone());
                        menu = menu.item(PopupMenuItem::new(p.clone()).checked(current.as_deref() == Some(p.as_str())).on_click(
                            move |_, _, cx| {
                                let _ = me.update(cx, |this, cx| {
                                    this.site_pool = Some(name.clone());
                                    cx.notify();
                                });
                            },
                        ));
                    }
                    menu
                }),
        );
        v_flex()
            .gap_1p5()
            .child(row)
            .when(self.site_pool.is_none(), |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().text_color(theme.muted_foreground).child("Name"))
                        .child(div().w(px(280.)).child(Input::new(&self.pool_name).small())),
                )
            })
            .into_any_element()
    }

    /// What to watch out for in these changes.
    fn warnings(&self, changes: &[Change]) -> Vec<String> {
        let mut out = Vec::new();
        // Wrapping the parent's web.config keeps its WebDAV removal from the
        // new application too.
        if let Some((path, _)) = self.webconfig_edit()
            && std::fs::read_to_string(&path).is_ok_and(|t| np_formats::webconfig::webdav_removed(&t))
        {
            out.push(
                "The parent takes WebDAV out (for PUT and DELETE); once its settings stay with the parent, the new application no longer gets that. If it also takes PUT or DELETE, add <modules><remove name=\"WebDAVModule\" /></modules> and <handlers><remove name=\"WebDAV\" /></handlers> to its own web.config.".into(),
            );
        }
        for c in changes {
            match c {
                Change::MoveApp { app, to_pool } => {
                    let (Some(a), Some(to)) = (self.server.app_by_id(app), self.server.pool(to_pool)) else { continue };
                    if let Some(from) = self.server.pool(&a.pool) {
                        if from.runtime != to.runtime || from.pipeline != to.pipeline {
                            out.push(format!(
                                "{} runs {} ({}); {} is {} ({}). Make sure the application runs there.",
                                from.name,
                                from.runtime_label(),
                                from.pipeline,
                                to.name,
                                to.runtime_label(),
                                to.pipeline
                            ));
                        }
                        if from.account() != to.account() {
                            out.push(format!(
                                "It will run as {} instead of {}. Folder permissions (logs, uploads) given to the old account do not carry over: run Check log folders afterwards.",
                                to.account(),
                                from.account()
                            ));
                        }
                    }
                }
                Change::Preload { on: true, .. } => out.push(
                    "Preloading needs IIS's Application Initialization feature (Web-AppInit). Without it the setting is saved but does nothing.".into(),
                ),
                Change::PoolSettings { settings, .. } | Change::AddPool { settings, .. }
                    if settings.start_mode.as_deref() == Some("AlwaysRunning") =>
                {
                    out.push("AlwaysRunning keeps a worker process (and its memory) alive even when no one uses the site.".into())
                }
                Change::PhysicalPath { path, .. } | Change::AddSite { physical_path: path, .. } | Change::AddApp { physical_path: path, .. }
                    if !self.demo && !Path::new(path).is_dir() =>
                {
                    out.push(format!("{path} does not exist yet: the site serves errors until it does."))
                }
                Change::AddSite { physical_path, .. } | Change::AddApp { physical_path, .. }
                    if !served_from(&self.server, physical_path).is_empty() =>
                {
                    out.push(format!(
                        "{physical_path} is already served by {}: both would share its files and web.config.",
                        served_from(&self.server, physical_path).join(", ")
                    ))
                }
                _ => {}
            }
        }
        out.dedup();
        out
    }
}

impl Render for IisEdit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let label = |t: &'static str| div().text_xs().text_color(theme.muted_foreground).child(t);
        let row = |l: &'static str, content: AnyElement| {
            h_flex()
                .gap_3()
                .items_center()
                .child(div().w(px(150.)).flex_shrink_0().child(label(l)))
                .child(div().flex_1().min_w_0().child(content))
        };

        if let Some(changes) = self.review.clone() {
            // ----- Review -----
            let edit = self.webconfig_edit();
            let mut restarts: BTreeSet<String> = changes.iter().flat_map(|c| c.restarts(&self.server)).collect();
            if let (Some(_), Some(parent)) = (&edit, self.edited_parent()) {
                // Saving its web.config restarts the parent application.
                if let Some(a) = self.server.app_by_id(&parent) {
                    restarts.insert(a.display_name());
                }
            }
            let mut list = v_flex().gap_1();
            if let Some((path, sections)) = &edit {
                list = list.child(h_flex().gap_2().items_start().child("•").child(div().flex_1().min_w_0().text_sm().child(format!(
                    "First, in {}: keep <{}> to the parent application (wrapped in <location path=\".\" inheritInChildApplications=\"false\">), so the new application does not inherit its handlers and settings. Saved with a History snapshot.",
                    path.display(),
                    sections.join(">, <")
                ))));
            }
            for c in &changes {
                list = list.child(h_flex().gap_2().items_start().child("•").child(div().flex_1().min_w_0().text_sm().child(c.describe())));
            }
            let warnings = self.warnings(&changes);
            let mut commands = script(&changes);
            if let Some((path, sections)) = &edit {
                commands.push_str(&format!(
                    "REM Not in this script: {} wraps <{}> in <location path=\".\" inheritInChildApplications=\"false\"> (done by Sightframe, saved with a History snapshot).\r\n",
                    path.display(),
                    sections.join(">, <")
                ));
            }
            let copy = commands.clone();
            let needs_admin = !self.elevated;
            return v_flex()
                .gap_3()
                .child(list)
                .child(div().text_sm().text_color(theme.muted_foreground).child(if restarts.is_empty() {
                    "Nothing restarts.".to_string()
                } else {
                    format!(
                        "Restarts: {} (requests in flight finish first).",
                        restarts.into_iter().collect::<Vec<_>>().join(", ")
                    )
                }))
                .children(warnings.into_iter().map(|w| {
                    div()
                        .text_sm()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .bg(theme.warning.opacity(0.1))
                        .text_color(theme.foreground)
                        .child(w)
                }))
                .child(
                    v_flex()
                        .gap_1()
                        .items_start()
                        .child(
                            Button::new("iis-show-commands")
                                .label(if self.show_commands {
                                    "Hide the commands"
                                } else {
                                    "Show the commands (to repeat on another server)"
                                })
                                .icon(if self.show_commands { IconName::ChevronDown } else { IconName::ChevronRight })
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_commands = !this.show_commands;
                                    cx.notify();
                                })),
                        )
                        .when(self.show_commands, |el| el.child(
                            div()
                                .id("iis-commands")
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .p_2()
                                .rounded(px(4.))
                                .bg(theme.muted)
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .child(commands.replace("\r\n", "\n").trim_end().to_string()),
                        )),
                )
                .when(!self.demo, |el| {
                    el.child(div().text_xs().text_color(theme.muted_foreground).child(
                        "A backup of the IIS configuration is taken first; the message afterwards names it (appcmd restore backup <name> undoes everything).",
                    ))
                })
                .when(needs_admin, |el| {
                    el.child(div().text_sm().text_color(theme.warning).child(
                        "Changing IIS needs administrator rights: copy the commands, or restart Sightframe as administrator.",
                    ))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("iis-copy")
                                .label("Copy commands")
                                .small()
                                .ghost()
                                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                        )
                        .child(div().flex_1())
                        .when(self.form != Form::Review, |el| {
                            el.child(Button::new("iis-back").label("Back").small().on_click(cx.listener(|this, _, _, cx| {
                                this.review = None;
                                cx.notify();
                            })))
                        })
                        .when(self.form == Form::Review, |el| {
                            el.child(
                                Button::new("iis-cancel")
                                    .label("Cancel")
                                    .small()
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                        })
                        .child(
                            Button::new("iis-apply")
                                .label(if self.demo { "Apply (demo)" } else { "Apply" })
                                .small()
                                .primary()
                                .disabled(needs_admin)
                                .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                        ),
                )
                .into_any_element();
        }

        // ----- Form -----
        let choice = |id: &'static str,
                      options: &[(&'static str, &'static str)],
                      current: &str,
                      set: fn(&mut IisEdit, &str),
                      cx: &mut Context<Self>| {
            let mut g = h_flex().gap_1();
            for (i, (value, text)) in options.iter().enumerate() {
                let value = *value;
                g = g.child(
                    Button::new((id, i))
                        .label(*text)
                        .xsmall()
                        .selected(current == value)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            set(this, value);
                            cx.notify();
                        })),
                );
            }
            g.into_any_element()
        };
        let pool_fields = |this: &Self, cx: &mut Context<Self>| {
            v_flex()
                .gap_2()
                .child(row(
                    ".NET runtime",
                    choice(
                        "rt",
                        &[("", "No managed code"), ("v4.0", "v4.0"), ("v2.0", "v2.0")],
                        &this.runtime,
                        |t, v| t.runtime = v.into(),
                        cx,
                    ),
                ))
                .child(row(
                    "Pipeline",
                    choice(
                        "pl",
                        &[("Integrated", "Integrated"), ("Classic", "Classic")],
                        &this.pipeline,
                        |t, v| t.pipeline = v.into(),
                        cx,
                    ),
                ))
                .child(row(
                    "Start mode",
                    choice(
                        "sm",
                        &[("OnDemand", "On demand"), ("AlwaysRunning", "Always running")],
                        &this.start_mode,
                        |t, v| t.start_mode = v.into(),
                        cx,
                    ),
                ))
                .child(row(
                    "Idle timeout (min)",
                    h_flex()
                        .gap_2()
                        .child(div().w(px(200.)).child(Input::new(&this.idle).small()))
                        .child(label("0 = never stops when idle"))
                        .into_any_element(),
                ))
                .child(row(
                    "Scheduled recycle (min)",
                    h_flex()
                        .gap_2()
                        .child(div().w(px(200.)).child(Input::new(&this.recycle).small()))
                        .child(label("0 = no scheduled recycle"))
                        .into_any_element(),
                ))
                .child(row(
                    "32-bit applications",
                    choice(
                        "32",
                        &[("false", "Off"), ("true", "On")],
                        if this.enable_32bit { "true" } else { "false" },
                        |t, v| t.enable_32bit = v == "true",
                        cx,
                    ),
                ))
                .child(row(
                    "Start with IIS",
                    choice(
                        "as",
                        &[("true", "Yes"), ("false", "No")],
                        if this.auto_start { "true" } else { "false" },
                        |t, v| t.auto_start = v == "true",
                        cx,
                    ),
                ))
        };

        let mut body = v_flex().gap_3();
        match self.form.clone() {
            Form::Pool(_) => {
                body = body
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        "Changing these recycles the pool: its applications restart.",
                    ))
                    .child(pool_fields(self, cx));
            }
            Form::NewPool => {
                body = body
                    .child(row("Name", div().w(px(280.)).child(Input::new(&self.name).small()).into_any_element()))
                    .child(pool_fields(self, cx));
            }
            Form::NewSite => {
                let into = self.into_site.as_ref().and_then(|s| self.sites.iter().find(|c| c.name == *s)).cloned();
                let picker = self.pool_picker(if into.is_some() { self.parent.as_ref().map(|(_, pool, _)| pool.clone()) } else { None }, cx);
                let detected = self.detected;
                body = body
                    .child(div().text_xs().text_color(theme.muted_foreground).child(if into.is_some() || self.pick_site {
                        "Pick the folder with the published application: it is added to the site below the path you give, and the pool's .NET runtime is filled in from it."
                    } else {
                        "Pick the folder with the published site: the name and the pool's .NET runtime are filled in from it, and a pool is made for it unless you pick an existing one."
                    }))
                    .child(row("Put it in", h_flex().child(self.site_picker(cx)).into_any_element()))
                    .child(row(
                        "Folder",
                        h_flex()
                            .gap_2()
                            .flex_1()
                            .child(div().flex_1().child(Input::new(&self.folder).small()))
                            .child(
                                Button::new("iis-browse-folder")
                                    .label("Browse…")
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| this.browse_folder(window, cx))),
                            )
                            .into_any_element(),
                    ))
                    .when_some(detected, |el, why| {
                        el.child(row(
                            "",
                            div()
                                .text_xs()
                                .text_color(theme.success)
                                .child(format!(
                                    "Looks like: {why}. Runtime set to {}.",
                                    if self.runtime.is_empty() { "No managed code".to_string() } else { format!(".NET CLR {}", self.runtime) }
                                ))
                                .into_any_element(),
                        ))
                    })
                    .children({
                        let served = served_from(&self.server, &Self::text(&self.folder, cx));
                        (!served.is_empty()).then(|| {
                            row(
                                "",
                                div()
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .child(format!(
                                        "Already served by {}: both would share its files and web.config. Usually you want a copy each.",
                                        served.join(", ")
                                    ))
                                    .into_any_element(),
                            )
                        })
                    });
                match into {
                    Some(site) => {
                        let path = check_app_path(&Self::text(&self.app_path, cx));
                        let address = path.as_ref().ok().and_then(|p| {
                            let s = self.server.site(&site.name)?;
                            crate::iis_sites::address(Some(s), p)
                        });
                        let taken = path.as_ref().ok().and_then(|p| self.server.path_taken(&site.name, p).map(|w| format!("{}{p} is already {w}: choose another path.", site.name)));
                        let parent_wc = self.parent.as_ref().and_then(|(.., wc)| wc.clone());
                        let below = self.parent.as_ref().map(|(id, ..)| id.clone());
                        body = body
                            .child(row(
                                "Path",
                                h_flex()
                                    .gap_2()
                                    .child(div().w(px(200.)).child(Input::new(&self.app_path).small()))
                                    .children(address.map(|a| div().text_xs().text_color(theme.muted_foreground).child(format!("answers at {a}"))))
                                    .into_any_element(),
                            ))
                            .children(taken.map(|t| row("", div().text_xs().text_color(theme.danger).child(t).into_any_element())))
                            .children(below.filter(|b| !b.ends_with('/')).map(|b| {
                                row("", div().text_xs().text_color(theme.muted_foreground).child(format!("Below the application {b}.")).into_any_element())
                            }))
                            .child(row("Application pool", picker))
                            .when(self.site_pool.is_none(), |el| el.child(pool_fields(self, cx)))
                            .children(self.inherit_rows(parent_wc.as_ref(), cx));
                    }
                    None if self.pick_site => {}
                    None => {
                        body = body
                            .child(row("Site name", div().w(px(280.)).child(Input::new(&self.name).small()).into_any_element()))
                            .children({
                                let name = Self::text(&self.name, cx);
                                self.server.site(&name).is_some().then(|| {
                                    row(
                                        "",
                                        div()
                                            .text_xs()
                                            .text_color(theme.danger)
                                            .child(format!("There is already a site named {name}: choose another name."))
                                            .into_any_element(),
                                    )
                                })
                            })
                            .child(row(
                                "http port",
                                div().w(px(120.)).child(Input::new(&self.port).small()).into_any_element(),
                            ))
                            .child(row(
                                "Host name",
                                div().w(px(320.)).child(Input::new(&self.host).small()).into_any_element(),
                            ))
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                "The host name is what people type in the browser, e.g. api.contoso.com. IIS only answers requests for that name, so it must point to this server (a DNS record, or the hosts file for testing). Leave it empty to answer every name on this port. https needs a certificate: add that binding in IIS Manager afterwards.",
                            ))
                            .child(row("Application pool", picker))
                            .when(self.site_pool.is_none(), |el| el.child(pool_fields(self, cx)));
                    }
                }
            }
            Form::Folder(app) => {
                body = body
                    .child(div().text_sm().child(format!(
                        "The folder {} is served from. Its files are not moved or copied.",
                        app.trim_end_matches('/')
                    )))
                    .child(row(
                        "Folder",
                        h_flex()
                            .gap_2()
                            .flex_1()
                            .child(div().flex_1().child(Input::new(&self.folder).small()))
                            .child(
                                Button::new("iis-browse-folder")
                                    .label("Browse…")
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| this.browse_folder(window, cx))),
                            )
                            .into_any_element(),
                    ));
            }
            Form::Promote { site, path, physical_path, parent, parent_web_config } => {
                let parent_pool = self.server.app_by_id(&parent).map(|a| a.pool.clone());
                let pools = self.pool_picker(parent_pool, cx);
                body = body
                    .child(row("Application", div().text_sm().child(format!("{site}{path}")).into_any_element()))
                    .child(row(
                        "Folder",
                        div()
                            .text_sm()
                            .font_family(theme.mono_font_family.clone())
                            .child(physical_path.clone())
                            .into_any_element(),
                    ))
                    .child(row("Application pool", pools))
                    .when(self.site_pool.is_none(), |el| el.child(pool_fields(self, cx)))
                    .children(self.inherit_rows(parent_web_config.as_ref(), cx));
            }
            Form::Review => {}
        }
        body.children(self.error.clone().map(|e| div().text_sm().text_color(theme.danger).child(e)))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("iis-cancel").label("Cancel").small().on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(
                        Button::new("iis-review")
                            .label("Review changes")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.show_review(cx))),
                    ),
            )
            .into_any_element()
    }
}

impl Workspace {
    /// Open the change dialog on the IIS tab.
    pub(crate) fn iis_edit(&mut self, form: Form, review: Option<Vec<Change>>, window: &mut Window, cx: &mut Context<Self>) {
        self.iis_edit_into(form, review, None, window, cx);
    }

    /// Open the change dialog; for a published folder, already pointed at
    /// the existing site `into` (`None`: a new site; `Some("")`: a site the
    /// person still has to choose).
    pub(crate) fn iis_edit_into(
        &mut self,
        form: Form,
        review: Option<Vec<Change>>,
        into: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = self.iis_view_mut() else { return };
        let Some(server) = v.server.clone() else { return };
        let (elevated, demo) = (v.elevated, v.source.is_demo());
        // The sites a folder can go into, with their applications' web.config
        // (for what a new application inherits) and their friendly names.
        let mut sites: Vec<SiteChoice> = server
            .sites
            .iter()
            .map(|site| SiteChoice {
                name: site.name.clone(),
                title: site.name.clone(),
                addresses: site_addresses(site),
                apps: server
                    .apps
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.site == site.name)
                    .map(|(i, a)| (a.path.clone(), a.appcmd_id(), a.pool.clone(), v.files.get(i).and_then(|f| f.web_config.clone())))
                    .collect(),
            })
            .collect();
        for c in &mut sites {
            c.title = self.site_title(&c.name);
        }
        sites.sort_by_key(|c| c.title.to_lowercase());
        let title = match &form {
            Form::Pool(p) => format!("Pool settings: {p}"),
            Form::NewPool => "New application pool".into(),
            Form::NewSite => "Add a published folder".into(),
            Form::Folder(a) => format!("Folder: {}", a.trim_end_matches('/')),
            Form::Promote { path, .. } => format!("Make application: {path}"),
            Form::Review => "Change IIS".into(),
        };
        let ws = cx.entity().downgrade();
        let edit = cx.new(|cx| {
            let mut e = IisEdit::new(ws, server, elevated, demo, form, review, sites, window, cx);
            match into {
                // `Some("")`: an application in a site still to be chosen.
                Some(s) if s.is_empty() => e.pick_site = true,
                Some(s) => e.set_into_site(Some(s), cx),
                None => {}
            }
            e
        });
        PROBE_EDIT.with(|p| *p.borrow_mut() = Some(edit.downgrade()));
        window.open_dialog(cx, move |dialog, _, cx| {
            let w = edit.read(cx).dialog_width();
            dialog.title(title.clone()).w(px(w)).child(edit.clone())
        });
    }

    /// Review these changes (never sleep, move an application, preload).
    pub(crate) fn iis_review(&mut self, changes: Vec<Change>, window: &mut Window, cx: &mut Context<Self>) {
        if changes.is_empty() {
            self.notify_info("Nothing to change.", window, cx);
            return;
        }
        self.iis_edit(Form::Review, Some(changes), window, cx);
    }
}

impl Workspace {
    /// Probe (`NOTEPADPRO_PROBE_IIS_EDIT`): open one of the change dialogs
    /// for `pool` (the selected pool) as its button would.
    pub(crate) fn probe_iis_edit(&mut self, what: &str, pool: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.iis_view_mut().and_then(|v| v.server.clone()) else {
            println!("iis_edit=no server");
            return;
        };
        let first_app = server.apps_in_pool(pool).next().map(np_iis_manager::App::appcmd_id);
        match what.split_once(':').unwrap_or((what, "")) {
            ("settings", _) => self.iis_edit(Form::Pool(pool.to_string()), None, window, cx),
            ("newpool", _) => self.iis_edit(Form::NewPool, None, window, cx),
            ("newsite", arg) => {
                // `newsite:<folder>@<site>`: into that existing site.
                let (folder, into) = match arg.rsplit_once('@') {
                    Some((f, site)) => (f, Some(site.to_string())),
                    None => (arg, None),
                };
                self.iis_edit_into(Form::NewSite, None, into, window, cx);
                // `newsite:<folder>`: as if chosen with Browse….
                if !folder.is_empty()
                    && let Some(edit) = PROBE_EDIT.with(|p| p.borrow().clone()).and_then(|w| w.upgrade())
                {
                    let folder = folder.to_string();
                    edit.update(cx, |e, cx| {
                        e.folder.update(cx, |s, cx| s.set_value(folder, window, cx));
                        e.folder_changed(window, cx);
                    });
                }
            }
            ("folder", _) => {
                if let Some(app) = first_app {
                    self.iis_edit(Form::Folder(app), None, window, cx)
                }
            }
            ("move", to) => {
                if let Some(app) = first_app {
                    self.iis_review(vec![Change::MoveApp { app, to_pool: to.to_string() }], window, cx)
                }
            }
            ("releases", _) => {
                if let Some(app) = first_app {
                    self.iis_use_releases(app, window, cx);
                }
            }
            ("unreleases", _) => {
                if let Some(app) = first_app {
                    self.iis_stop_releases(app, window, cx);
                }
            }
            // `sitetab:Api,Reports`: those sites in tabs of their own.
            ("sitetab", sites) => {
                for site in sites.split(',').filter(|s| !s.is_empty()) {
                    self.iis_open_site_tab(site.to_string(), window, cx);
                }
            }
            ("inspect", _) => {
                if let Some(app) = first_app {
                    self.iis_select_app(app.clone(), cx);
                    self.iis_health_check(app, cx);
                }
            }
            ("logs", _) => {
                if let Some(app) = first_app {
                    self.iis_check_logs(app, cx);
                }
            }
            ("deploy", package) => {
                if let Some(app) = first_app {
                    self.iis_deploy(app, window, cx);
                    if !package.is_empty() {
                        crate::deploy_ui::probe_package(package.to_string(), window, cx);
                    }
                }
            }
            ("preload", _) => {
                if let Some(app) = first_app {
                    self.iis_review(vec![Change::Preload { app, on: true }], window, cx)
                }
            }
            ("neversleep", _) => {
                let Some(p) = server.pool(pool) else { return };
                let mut changes = vec![Change::PoolSettings {
                    pool: pool.to_string(),
                    settings: PoolSettings::never_sleep().changed_from(p),
                }];
                changes.extend(
                    server
                        .apps_in_pool(pool)
                        .filter(|a| a.preload != Some(true))
                        .map(|a| Change::Preload { app: a.appcmd_id(), on: true }),
                );
                self.iis_review(changes, window, cx)
            }
            _ => println!("iis_edit=unknown {what}"),
        }
        println!("iis_edit={what}");
    }
}

thread_local! {
    /// The open change dialog, for probes (`NOTEPADPRO_PROBE_IIS_EDIT`).
    pub(crate) static PROBE_EDIT: std::cell::RefCell<Option<WeakEntity<IisEdit>>> = const { std::cell::RefCell::new(None) };
}

/// Probe: go from the form to the review (as the button does).
pub(crate) fn probe_review(cx: &mut App) {
    if let Some(edit) = PROBE_EDIT.with(|p| p.borrow().clone()).and_then(|w| w.upgrade()) {
        edit.update(cx, |e, cx| e.show_review(cx));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{binding_label, check_app_path, check_host, parent_app};

    #[test]
    fn application_paths_are_checked() {
        assert_eq!(check_app_path("api").unwrap(), "/api");
        assert_eq!(check_app_path(" /api/v2/ ").unwrap(), "/api/v2");
        assert!(check_app_path("").is_err());
        assert!(check_app_path("/").is_err());
        assert!(check_app_path("/a//b").is_err());
        assert!(check_app_path("/../x").is_err());
        assert!(check_app_path(r"\api").is_err());
        assert!(check_app_path("/api?x").is_err());
    }

    #[test]
    fn a_new_application_goes_below_the_deepest_one_above_it() {
        let app = |p: &str| (p.to_string(), format!("Shop{p}"), "ShopPool".to_string(), None::<PathBuf>);
        let apps = vec![app("/"), app("/api"), app("/api-old")];
        assert_eq!(parent_app(&apps, "/tools").unwrap().0, "/");
        assert_eq!(parent_app(&apps, "/api/v2").unwrap().0, "/api");
        assert_eq!(parent_app(&apps, "/API/v2").unwrap().0, "/api", "paths are compared without case");
        assert_eq!(parent_app(&apps, "/api-old2").unwrap().0, "/", "a name starting the same is not a parent");
        assert!(parent_app(&[], "/x").is_none());
    }

    #[test]
    fn bindings_read_as_addresses() {
        let b = |protocol: &str, port: &str, host: &str| np_iis_manager::Binding {
            protocol: protocol.into(),
            ip: "*".into(),
            port: port.into(),
            host: host.into(),
        };
        assert_eq!(binding_label(&b("https", "443", "Api.Contoso.com")), "api.contoso.com");
        assert_eq!(binding_label(&b("http", "80", "")), "any name :80");
        assert_eq!(binding_label(&b("http", "8080", "")), "any name :8080");
        assert_eq!(binding_label(&b("https", "8443", "api.contoso.com")), "api.contoso.com:8443");
    }

    #[test]
    fn host_names_are_checked() {
        assert_eq!(check_host("").unwrap(), "");
        assert_eq!(check_host(" Api.Contoso.com ").unwrap(), "api.contoso.com");
        assert_eq!(check_host("*.contoso.com").unwrap(), "*.contoso.com");
        assert!(check_host("https://api.contoso.com").unwrap_err().contains("without http://"));
        assert!(check_host("api.contoso.com/v1").is_err());
        assert!(check_host("api.contoso.com:8080").is_err());
        assert!(check_host("-bad.contoso.com").is_err());
        assert!(check_host("two..dots").is_err());
        assert!(check_host("under_score.com").is_err());
    }
}
