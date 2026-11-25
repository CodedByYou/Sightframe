//! Changes to IIS configuration: pool settings, which pool an application
//! runs in, preload, a site's folder, new pools and sites.
//!
//! A change is data first: the appcmd commands it runs (shown before it is
//! applied, and copyable to repeat on other servers), a sentence saying what
//! it does, the applications it restarts, and the same change done to a
//! `Server` in memory (the demo, and the screen until IIS is read again).

use crate::{Pool, Server};

/// Pool settings to set; `None` leaves a setting as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PoolSettings {
    /// `v4.0`, `v2.0`, or empty for "No managed code".
    pub runtime: Option<String>,
    /// `Integrated` or `Classic`.
    pub pipeline: Option<String>,
    /// `OnDemand` or `AlwaysRunning`.
    pub start_mode: Option<String>,
    /// Minutes without requests before the worker process stops; 0 = never.
    pub idle_minutes: Option<u64>,
    /// Minutes between scheduled recycles; 0 = no scheduled recycle.
    pub recycle_minutes: Option<u64>,
    pub enable_32bit: Option<bool>,
    pub auto_start: Option<bool>,
}

impl PoolSettings {
    /// "Never sleep": started with IIS and kept running without requests.
    pub fn never_sleep() -> Self {
        PoolSettings {
            start_mode: Some("AlwaysRunning".into()),
            idle_minutes: Some(0),
            auto_start: Some(true),
            ..Default::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == PoolSettings::default()
    }

    /// Only the settings that differ from `pool` (unknown values count as
    /// different, so they are set).
    pub fn changed_from(&self, pool: &Pool) -> PoolSettings {
        let keep = |new: &Option<String>, old: &str| new.clone().filter(|n| n != old);
        PoolSettings {
            runtime: keep(&self.runtime, &pool.runtime),
            pipeline: keep(&self.pipeline, &pool.pipeline),
            start_mode: keep(&self.start_mode, &pool.start_mode),
            idle_minutes: self.idle_minutes.filter(|m| pool.idle_timeout.as_deref().and_then(timespan_minutes) != Some(*m)),
            recycle_minutes: self
                .recycle_minutes
                .filter(|m| pool.recycle_time.as_deref().and_then(timespan_minutes) != Some(*m)),
            enable_32bit: self.enable_32bit.filter(|b| pool.enable_32bit != Some(*b)),
            auto_start: self.auto_start.filter(|b| pool.auto_start != Some(*b)),
        }
    }

    /// appcmd `/name:value` arguments, in a fixed order.
    fn args(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(v) = &self.runtime {
            out.push(format!("/managedRuntimeVersion:{v}"));
        }
        if let Some(v) = &self.pipeline {
            out.push(format!("/managedPipelineMode:{v}"));
        }
        if let Some(v) = &self.start_mode {
            out.push(format!("/startMode:{v}"));
        }
        if let Some(m) = self.idle_minutes {
            out.push(format!("/processModel.idleTimeout:{}", minutes_timespan(m)));
        }
        if let Some(m) = self.recycle_minutes {
            out.push(format!("/recycling.periodicRestart.time:{}", minutes_timespan(m)));
        }
        if let Some(b) = self.enable_32bit {
            out.push(format!("/enable32BitAppOnWin64:{b}"));
        }
        if let Some(b) = self.auto_start {
            out.push(format!("/autoStart:{b}"));
        }
        out
    }

    /// "start mode AlwaysRunning, never idle-stops".
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = &self.runtime {
            parts.push(if v.is_empty() { "No managed code".to_string() } else { format!(".NET CLR {v}") });
        }
        if let Some(v) = &self.pipeline {
            parts.push(format!("{v} pipeline"));
        }
        if let Some(v) = &self.start_mode {
            parts.push(format!("start mode {v}"));
        }
        if let Some(m) = self.idle_minutes {
            parts.push(idle_label(Some(m)));
        }
        if let Some(m) = self.recycle_minutes {
            parts.push(recycle_label(Some(m)));
        }
        if let Some(b) = self.enable_32bit {
            parts.push(if b { "32-bit applications on" } else { "32-bit applications off" }.into());
        }
        if let Some(b) = self.auto_start {
            parts.push(if b { "starts with IIS" } else { "does not start with IIS" }.into());
        }
        parts.join(", ")
    }

    fn apply(&self, pool: &mut Pool) {
        if let Some(v) = &self.runtime {
            pool.runtime = v.clone();
        }
        if let Some(v) = &self.pipeline {
            pool.pipeline = v.clone();
        }
        if let Some(v) = &self.start_mode {
            pool.start_mode = v.clone();
        }
        if let Some(m) = self.idle_minutes {
            pool.idle_timeout = Some(minutes_timespan(m));
        }
        if let Some(m) = self.recycle_minutes {
            pool.recycle_time = Some(minutes_timespan(m));
        }
        if let Some(b) = self.enable_32bit {
            pool.enable_32bit = Some(b);
        }
        if let Some(b) = self.auto_start {
            pool.auto_start = Some(b);
        }
    }
}

/// One change. Applications are named the way appcmd names them:
/// `Default Web Site/` for a site's root, `Default Web Site/reports` below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    PoolSettings { pool: String, settings: PoolSettings },
    /// Run an application in another pool.
    MoveApp { app: String, to_pool: String },
    /// Start the application when its pool starts (Application Initialization).
    Preload { app: String, on: bool },
    /// The folder of an application's root virtual directory.
    PhysicalPath { app: String, path: String },
    AddPool { name: String, settings: PoolSettings },
    /// Make a folder below a site an application: `path` like `/tools` or
    /// `/api/v2`, run in `pool` (IIS would otherwise put it in DefaultAppPool).
    AddApp { site: String, path: String, physical_path: String, pool: String },
    /// A site with one binding (`http/*:8080:` or `https/*:443:host`), its
    /// root application in `pool`.
    AddSite { name: String, physical_path: String, binding: String, pool: String },
}

impl Change {
    /// The appcmd argument lists, in order (no shell: one element per argument).
    pub fn commands(&self) -> Vec<Vec<String>> {
        let v = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            Change::PoolSettings { pool, settings } => {
                let mut c = v(&["set", "apppool", &format!("/apppool.name:{pool}")]);
                c.extend(settings.args());
                vec![c]
            }
            Change::MoveApp { app, to_pool } => {
                vec![v(&["set", "app", app, &format!("/applicationPool:{to_pool}")])]
            }
            Change::Preload { app, on } => vec![v(&["set", "app", app, &format!("/preloadEnabled:{on}")])],
            Change::PhysicalPath { app, path } => {
                vec![v(&["set", "vdir", &root_vdir(app), &format!("/physicalPath:{path}")])]
            }
            Change::AddPool { name, settings } => {
                let mut c = v(&["add", "apppool", &format!("/name:{name}")]);
                c.extend(settings.args());
                vec![c]
            }
            Change::AddApp { site, path, physical_path, pool } => vec![
                v(&[
                    "add",
                    "app",
                    &format!("/site.name:{site}"),
                    &format!("/path:{path}"),
                    &format!("/physicalPath:{physical_path}"),
                ]),
                v(&["set", "app", &format!("{site}{path}"), &format!("/applicationPool:{pool}")]),
            ],
            Change::AddSite { name, physical_path, binding, pool } => vec![
                v(&[
                    "add",
                    "site",
                    &format!("/name:{name}"),
                    &format!("/physicalPath:{physical_path}"),
                    &format!("/bindings:{binding}"),
                ]),
                v(&["set", "app", &format!("{name}/"), &format!("/applicationPool:{pool}")]),
            ],
        }
    }

    /// One sentence: "ApiPool: start mode AlwaysRunning, never stops when idle."
    pub fn describe(&self) -> String {
        match self {
            Change::PoolSettings { pool, settings } => format!("{pool}: {}.", settings.describe()),
            Change::MoveApp { app, to_pool } => format!("Run {} in pool {to_pool}.", app_label(app)),
            Change::Preload { app, on: true } => format!("Preload {} when its pool starts.", app_label(app)),
            Change::Preload { app, on: false } => format!("Stop preloading {}.", app_label(app)),
            Change::PhysicalPath { app, path } => format!("Serve {} from {path}.", app_label(app)),
            Change::AddPool { name, settings } if settings.is_empty() => format!("New pool {name}."),
            Change::AddPool { name, settings } => format!("New pool {name}: {}.", settings.describe()),
            Change::AddApp { site, path, physical_path, pool } => {
                format!("Make {site}{path} an application in pool {pool}, serving {physical_path}.")
            }
            Change::AddSite { name, physical_path, binding, pool } => format!(
                "New site {name} on {} in pool {pool}, serving {physical_path}.",
                crate::Binding::parse(binding).map_or(binding.clone(), |b| b.label())
            ),
        }
    }

    /// The applications this change restarts (their worker process or
    /// application domain starts again; requests in flight finish first).
    pub fn restarts(&self, server: &Server) -> Vec<String> {
        match self {
            Change::PoolSettings { pool, .. } => {
                server.apps_in_pool(pool).map(crate::App::display_name).collect()
            }
            Change::MoveApp { app, .. } | Change::Preload { app, .. } | Change::PhysicalPath { app, .. } => {
                server.app_by_id(app).map(|a| vec![a.display_name()]).unwrap_or_default()
            }
            Change::AddPool { .. } | Change::AddSite { .. } | Change::AddApp { .. } => Vec::new(),
        }
    }

    /// Done to `server` in memory.
    pub fn apply(&self, server: &mut Server) {
        match self {
            Change::PoolSettings { pool, settings } => {
                if let Some(p) = server.pools.iter_mut().find(|p| &p.name == pool) {
                    settings.apply(p);
                }
            }
            Change::MoveApp { app, to_pool } => {
                if let Some(a) = server.app_by_id_mut(app) {
                    a.pool = to_pool.clone();
                }
            }
            Change::Preload { app, on } => {
                if let Some(a) = server.app_by_id_mut(app) {
                    a.preload = Some(*on);
                }
            }
            Change::PhysicalPath { app, path } => {
                if let Some(a) = server.app_by_id_mut(app) {
                    a.physical_path = path.clone();
                }
            }
            Change::AddPool { name, settings } => {
                let mut p = Pool {
                    name: name.clone(),
                    state: crate::State::Started,
                    runtime: "v4.0".into(),
                    pipeline: "Integrated".into(),
                    identity_type: "ApplicationPoolIdentity".into(),
                    user_name: String::new(),
                    start_mode: "OnDemand".into(),
                    idle_timeout: None,
                    recycle_time: None,
                    enable_32bit: None,
                    auto_start: None,
                    pids: Vec::new(),
                };
                settings.apply(&mut p);
                server.pools.push(p);
                server.pools.sort_by_key(|p| p.name.to_lowercase());
            }
            Change::AddApp { site, path, physical_path, pool } => {
                server.apps.push(crate::App {
                    site: site.clone(),
                    path: path.clone(),
                    pool: pool.clone(),
                    physical_path: physical_path.clone(),
                    preload: None,
                });
                server.apps.sort_by_key(|a| (a.site.to_lowercase(), a.path.to_lowercase()));
            }
            Change::AddSite { name, physical_path, binding, pool } => {
                let id = server.sites.iter().map(|s| s.id).max().unwrap_or(0) + 1;
                server.sites.push(crate::Site {
                    name: name.clone(),
                    id,
                    state: crate::State::Started,
                    bindings: crate::Binding::parse(binding).into_iter().collect(),
                });
                server.apps.push(crate::App {
                    site: name.clone(),
                    path: "/".into(),
                    pool: pool.clone(),
                    physical_path: physical_path.clone(),
                    preload: None,
                });
                server.sites.sort_by_key(|s| s.name.to_lowercase());
                server.apps.sort_by_key(|a| (a.site.to_lowercase(), a.path.to_lowercase()));
            }
        }
    }
}

/// `Api/` → `Api`, `Api/v1` → `Api/v1`.
fn app_label(app: &str) -> String {
    app.strip_suffix('/').unwrap_or(app).to_string()
}

/// The root virtual directory of an application: `Api/` → `Api/`,
/// `Default Web Site/reports` → `Default Web Site/reports/`.
fn root_vdir(app: &str) -> String {
    if app.ends_with('/') { app.to_string() } else { format!("{app}/") }
}

/// IIS timespans: `00:20:00`, `1.05:00:00` (days.hours:minutes:seconds).
pub fn timespan_minutes(s: &str) -> Option<u64> {
    let s = s.trim();
    let (days, rest) = match s.split_once('.') {
        Some((d, r)) if !d.contains(':') => (d.parse::<u64>().ok()?, r),
        _ => (0, s),
    };
    let mut parts = rest.split(':');
    let h: u64 = parts.next()?.parse().ok()?;
    let m: u64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(days * 24 * 60 + h * 60 + m + (sec / 60.0) as u64)
}

pub fn minutes_timespan(m: u64) -> String {
    let (d, h, min) = (m / (24 * 60), (m / 60) % 24, m % 60);
    if d > 0 { format!("{d}.{h:02}:{min:02}:00") } else { format!("{h:02}:{min:02}:00") }
}

fn duration_label(m: u64) -> String {
    match m {
        m if m % (24 * 60) == 0 => format!("{} d", m / (24 * 60)),
        m if m % 60 == 0 => format!("{} h", m / 60),
        m if m > 60 => format!("{} h {} min", m / 60, m % 60),
        m => format!("{m} min"),
    }
}

/// "Stops after 20 min idle" / "Never stops when idle" / "Idle timeout: IIS default".
pub fn idle_label(minutes: Option<u64>) -> String {
    match minutes {
        Some(0) => "never stops when idle".into(),
        Some(m) => format!("stops after {} idle", duration_label(m)),
        None => "idle timeout: IIS default".into(),
    }
}

pub fn recycle_label(minutes: Option<u64>) -> String {
    match minutes {
        Some(0) => "no scheduled recycle".into(),
        Some(m) => format!("recycles every {}", duration_label(m)),
        None => "scheduled recycle: IIS default".into(),
    }
}

/// The commands as one Command Prompt script (run as administrator), to
/// repeat the change on another server.
pub fn script(changes: &[Change]) -> String {
    let mut out = String::from("REM NotePad Pro: run in an administrator Command Prompt\r\n");
    for c in changes {
        out.push_str(&format!("REM {}\r\n", c.describe()));
        for args in c.commands() {
            out.push_str(r"%windir%\system32\inetsrv\appcmd.exe");
            for a in &args {
                out.push(' ');
                out.push_str(&cmd_quote(a));
            }
            out.push_str("\r\n");
        }
    }
    out
}

/// Quote one argument for cmd.exe: in quotes when it has spaces or
/// characters cmd would act on.
fn cmd_quote(a: &str) -> String {
    if !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || "&|<>^()\",;=".contains(c)) {
        return a.to_string();
    }
    format!("\"{}\"", a.replace('"', "\"\""))
}
