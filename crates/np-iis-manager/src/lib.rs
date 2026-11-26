//! IIS application pools, the sites and applications each one runs, and the
//! start / stop / recycle actions, read from `appcmd.exe … /xml`.
//!
//! UI-free and small: a server with dozens of pools is a few KB. Parsing and
//! joining are plain functions over the XML text, so they are tested on any OS
//! from captured output (`tests/fixtures`); only `run` talks to IIS (Windows).

mod change;
mod parse;
pub mod events;
pub mod probe;
pub mod run;
pub mod workers;

pub use change::{Change, PoolSettings, idle_label, minutes_timespan, recycle_label, script, timespan_minutes};

use std::path::PathBuf;

pub use parse::ParseError;

/// Runtime state of a pool or site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Started,
    Stopped,
    Starting,
    Stopping,
    Unknown,
}

impl State {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "started" => State::Started,
            "stopped" => State::Stopped,
            "starting" => State::Starting,
            "stopping" => State::Stopping,
            _ => State::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            State::Started => "Started",
            State::Stopped => "Stopped",
            State::Starting => "Starting",
            State::Stopping => "Stopping",
            State::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pool {
    pub name: String,
    pub state: State,
    /// `v4.0`, `v2.0`, or empty for "No Managed Code" (ASP.NET Core).
    pub runtime: String,
    /// `Integrated` or `Classic`.
    pub pipeline: String,
    /// `ApplicationPoolIdentity`, `NetworkService`, `LocalSystem`,
    /// `LocalService` or `SpecificUser`.
    pub identity_type: String,
    pub user_name: String,
    /// `OnDemand` or `AlwaysRunning`.
    pub start_mode: String,
    /// `processModel.idleTimeout` as IIS writes it (`00:20:00`); `None` when
    /// appcmd did not say (the server's default applies).
    pub idle_timeout: Option<String>,
    /// `recycling.periodicRestart.time` (`1.05:00:00`); `None` as above.
    pub recycle_time: Option<String>,
    pub enable_32bit: Option<bool>,
    pub auto_start: Option<bool>,
    /// Worker process ids (`appcmd list wp`).
    pub pids: Vec<u32>,
}

impl Pool {
    /// The Windows account the worker process runs as.
    pub fn account(&self) -> String {
        match self.identity_type.as_str() {
            "NetworkService" => r"NT AUTHORITY\NETWORK SERVICE".into(),
            "LocalSystem" => r"NT AUTHORITY\SYSTEM".into(),
            "LocalService" => r"NT AUTHORITY\LOCAL SERVICE".into(),
            "SpecificUser" if !self.user_name.is_empty() => self.user_name.clone(),
            _ => format!(r"IIS AppPool\{}", self.name),
        }
    }

    /// Minutes without requests before the worker process stops (0 = never).
    pub fn idle_minutes(&self) -> Option<u64> {
        self.idle_timeout.as_deref().and_then(timespan_minutes)
    }

    pub fn recycle_minutes(&self) -> Option<u64> {
        self.recycle_time.as_deref().and_then(timespan_minutes)
    }

    /// Started with IIS and never stopped for being idle.
    pub fn never_sleeps(&self) -> bool {
        self.start_mode == "AlwaysRunning" && self.idle_minutes() == Some(0)
    }

    pub fn runtime_label(&self) -> String {
        if self.runtime.is_empty() {
            "No managed code".into()
        } else {
            format!(".NET CLR {}", self.runtime)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub protocol: String,
    /// `*` for all addresses.
    pub ip: String,
    pub port: String,
    /// Host header; empty for any host.
    pub host: String,
}

impl Binding {
    /// One entry of appcmd's `bindings` attribute: `https/*:443:api.contoso.com`.
    pub fn parse(s: &str) -> Option<Binding> {
        let (protocol, info) = s.trim().split_once('/')?;
        // HTTP: `ip:port:host` (the ip may be `[::1]`, with colons of its own).
        // Others: `port:host` (`net.tcp/808:*`) or a single value.
        let parts: Vec<&str> = info.split(':').collect();
        let (ip, port, host) = match parts.as_slice() {
            [.., port, host] if parts.len() >= 3 => {
                (parts[..parts.len() - 2].join(":"), *port, *host)
            }
            [port, host] => (String::new(), *port, *host),
            _ => (String::new(), info, ""),
        };
        let host = if host == "*" { "" } else { host };
        Some(Binding {
            protocol: protocol.to_string(),
            ip,
            port: port.to_string(),
            host: host.to_string(),
        })
    }

    pub fn is_web(&self) -> bool {
        self.protocol == "http" || self.protocol == "https"
    }

    /// `https://api.contoso.com/v1` (localhost when the binding has no host).
    pub fn url(&self, app_path: &str) -> Option<String> {
        if !self.is_web() {
            return None;
        }
        let host = if self.host.is_empty() {
            match self.ip.as_str() {
                "" | "*" => "localhost".to_string(),
                ip => ip.to_string(),
            }
        } else {
            self.host.clone()
        };
        let default = (self.protocol == "http" && self.port == "80")
            || (self.protocol == "https" && self.port == "443");
        let port = if default { String::new() } else { format!(":{}", self.port) };
        let path = if app_path == "/" { "" } else { app_path };
        Some(format!("{}://{host}{port}{path}", self.protocol))
    }

    /// Short label: `https :443 api.contoso.com`.
    pub fn label(&self) -> String {
        let mut s = format!("{} :{}", self.protocol, self.port);
        if !self.host.is_empty() {
            s.push(' ');
            s.push_str(&self.host);
        } else if !self.ip.is_empty() && self.ip != "*" {
            s.push(' ');
            s.push_str(&self.ip);
        }
        s
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub name: String,
    pub id: u32,
    pub state: State,
    pub bindings: Vec<Binding>,
}

impl Site {
    /// The host names it answers to (`api.contoso.com`), or `*` for bindings
    /// without one (every name), in binding order without repeats.
    pub fn hosts(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for b in self.bindings.iter().filter(|b| b.is_web()) {
            let h = if b.host.is_empty() { "*".to_string() } else { b.host.to_lowercase() };
            if !out.contains(&h) {
                out.push(h);
            }
        }
        out
    }

    /// The address to open in a browser: the first https binding, else http.
    pub fn url(&self, app_path: &str) -> Option<String> {
        let web = |p: &str| self.bindings.iter().find(|b| b.protocol == p);
        web("https").or_else(|| web("http"))?.url(app_path)
    }
}

/// An application: a site's root (`/`) or a sub-application (`/api`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub site: String,
    /// `/` or `/v1`.
    pub path: String,
    pub pool: String,
    /// As configured, environment variables unexpanded (`%SystemDrive%\inetpub\wwwroot`).
    pub physical_path: String,
    /// `preloadEnabled` (Application Initialization); `None` when not reported.
    pub preload: Option<bool>,
}

impl App {
    /// The name appcmd uses: `Api/` for a site root, `Api/v1` below it.
    pub fn appcmd_id(&self) -> String {
        if self.path == "/" { format!("{}/", self.site) } else { format!("{}{}", self.site, self.path) }
    }

    /// `Api` for a site root, `Api/v1` for a sub-application.
    pub fn display_name(&self) -> String {
        if self.path == "/" {
            self.site.clone()
        } else {
            format!("{}{}", self.site, self.path)
        }
    }
}

/// A virtual directory below an application's root (`/aspnet_client`):
/// a URL path served from another folder, without being an application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualDir {
    /// The application it belongs to, as appcmd names it (`Api/`).
    pub app: String,
    /// Below the application: `/assets`.
    pub path: String,
    pub physical_path: String,
}

/// Everything appcmd reports for one server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Server {
    pub pools: Vec<Pool>,
    pub sites: Vec<Site>,
    pub apps: Vec<App>,
    /// Virtual directories that are not an application's root.
    pub vdirs: Vec<VirtualDir>,
}

impl Server {
    /// Join appcmd's lists: `list apppool /config /xml`, `list site /xml`,
    /// `list app /xml`, `list vdir /xml` and (optional) `list wp /xml`.
    pub fn from_xml(
        pools: &str,
        sites: &str,
        apps: &str,
        vdirs: &str,
        wps: Option<&str>,
    ) -> Result<Server, ParseError> {
        let mut server = Server {
            pools: parse::pools(pools)?,
            sites: parse::sites(sites)?,
            apps: parse::apps(apps, vdirs)?,
            vdirs: parse::virtual_dirs(vdirs)?,
        };
        if let Some(wps) = wps {
            server.set_worker_processes(&parse::worker_processes(wps)?);
        }
        server.pools.sort_by_key(|p| p.name.to_lowercase());
        server.sites.sort_by_key(|s| s.name.to_lowercase());
        server.apps.sort_by_key(|a| (a.site.to_lowercase(), a.path.to_lowercase()));
        Ok(server)
    }

    /// Refresh only what changes at run time: pool and site states and worker
    /// processes (`list apppool /xml`, `list site /xml`, `list wp /xml`).
    pub fn update_states(&mut self, pools: &str, sites: &str, wps: Option<&str>) -> Result<(), ParseError> {
        for p in parse::pool_states(pools)? {
            if let Some(pool) = self.pools.iter_mut().find(|x| x.name == p.0) {
                pool.state = p.1;
            }
        }
        for s in parse::site_states(sites)? {
            if let Some(site) = self.sites.iter_mut().find(|x| x.name == s.0) {
                site.state = s.1;
            }
        }
        if let Some(wps) = wps {
            self.set_worker_processes(&parse::worker_processes(wps)?);
        }
        Ok(())
    }

    fn set_worker_processes(&mut self, wps: &[(u32, String)]) {
        for pool in &mut self.pools {
            pool.pids = wps.iter().filter(|(_, p)| *p == pool.name).map(|(pid, _)| *pid).collect();
        }
    }

    /// What a URL path of `site` already is: an application or a virtual
    /// directory (`None`: a plain folder, free to become an application).
    pub fn path_taken(&self, site: &str, path: &str) -> Option<&'static str> {
        let path = path.trim_end_matches('/');
        let same = |a: &str| a.trim_end_matches('/').eq_ignore_ascii_case(path);
        if self.apps.iter().any(|a| a.site == site && same(&a.path)) {
            return Some("an application");
        }
        let vdir = self.vdirs.iter().any(|v| {
            let Some(app) = self.app_by_id(&v.app) else { return false };
            app.site == site && same(&format!("{}{}", app.path.trim_end_matches('/'), v.path))
        });
        vdir.then_some("a virtual directory")
    }

    /// An application by its appcmd name (`Api/`, `Api/v1`).
    pub fn app_by_id(&self, id: &str) -> Option<&App> {
        self.apps.iter().find(|a| a.appcmd_id().eq_ignore_ascii_case(id))
    }

    pub fn app_by_id_mut(&mut self, id: &str) -> Option<&mut App> {
        self.apps.iter_mut().find(|a| a.appcmd_id().eq_ignore_ascii_case(id))
    }

    pub fn pool(&self, name: &str) -> Option<&Pool> {
        self.pools.iter().find(|p| p.name == name)
    }

    pub fn site(&self, name: &str) -> Option<&Site> {
        self.sites.iter().find(|s| s.name == name)
    }

    /// Applications a pool runs.
    pub fn apps_in_pool<'a>(&'a self, pool: &'a str) -> impl Iterator<Item = &'a App> + 'a {
        self.apps.iter().filter(move |a| a.pool == pool)
    }

    /// Sites with at least one application in the pool.
    pub fn sites_in_pool<'a>(&'a self, pool: &'a str) -> Vec<&'a str> {
        let mut names: Vec<&str> = self.apps_in_pool(pool).map(|a| a.site.as_str()).collect();
        names.dedup();
        names
    }

    /// Applications of a site, in every pool.
    pub fn apps_in_site<'a>(&'a self, site: &'a str) -> impl Iterator<Item = &'a App> + 'a {
        self.apps.iter().filter(move |a| a.site == site)
    }
}

/// Replace `%Name%` with environment values (`%SystemDrive%\inetpub` →
/// `C:\inetpub`); unknown names are left as they are.
pub fn expand_vars(path: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match lookup(name) {
                    Some(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Something to do to a pool or a site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    StartPool,
    StopPool,
    RecyclePool,
    StartSite,
    StopSite,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Action::StartPool | Action::StartSite => "Start",
            Action::StopPool | Action::StopSite => "Stop",
            Action::RecyclePool => "Recycle",
        }
    }

    pub fn is_pool(self) -> bool {
        matches!(self, Action::StartPool | Action::StopPool | Action::RecyclePool)
    }

    /// appcmd arguments: `recycle apppool /apppool.name:ApiPool`.
    pub fn appcmd_args(self, name: &str) -> Vec<String> {
        let verb = self.verb().to_ascii_lowercase();
        if self.is_pool() {
            vec![verb, "apppool".into(), format!("/apppool.name:{name}")]
        } else {
            vec![verb, "site".into(), format!("/site.name:{name}")]
        }
    }

    /// The state after it succeeded.
    pub fn result_state(self) -> State {
        match self {
            Action::StopPool | Action::StopSite => State::Stopped,
            _ => State::Started,
        }
    }

    /// Done to a server in memory (the demo source, and right after a real
    /// action until the next refresh).
    pub fn apply(self, server: &mut Server, name: &str) {
        if self.is_pool() {
            if let Some(p) = server.pools.iter_mut().find(|p| p.name == name) {
                p.state = self.result_state();
                if self == Action::StopPool {
                    p.pids.clear();
                }
            }
        } else if let Some(s) = server.sites.iter_mut().find(|s| s.name == name) {
            s.state = self.result_state();
        }
    }
}

/// Where a folder of the server lives on this machine (the demo maps drive
/// letters into its fixture folder; on Windows this is the path itself).
pub fn local_path(source: &run::Source, physical_path: &str) -> PathBuf {
    let expanded = expand_vars(physical_path, |name| match source {
        run::Source::Appcmd => std::env::var(name).ok(),
        run::Source::Fixtures(_) => match name.to_ascii_lowercase().as_str() {
            "systemdrive" => Some("C:".into()),
            "windir" | "systemroot" => Some(r"C:\Windows".into()),
            _ => None,
        },
    });
    match source {
        run::Source::Appcmd => PathBuf::from(expanded),
        run::Source::Fixtures(dir) => {
            // `D:\sites\Api` → `<fixtures>/drives/D/sites/Api`.
            let mut p = dir.join("drives");
            let mut parts = expanded.split(['\\', '/']).filter(|s| !s.is_empty());
            if let Some(drive) = parts.next() {
                p.push(drive.trim_end_matches(':'));
            }
            for part in parts {
                p.push(part);
            }
            p
        }
    }
}

#[cfg(test)]
mod tests;
