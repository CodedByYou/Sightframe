//! Where a setting comes from, across an app's config files.
//!
//! An ASP.NET Core app reads one `IConfiguration` built from several files:
//! `appsettings.json`, `appsettings.{Environment}.json`, environment
//! variables (which IIS sets from web.config's `<aspNetCore>
//! <environmentVariables>`), and any other `name.json` / `name.{Env}.json`
//! set the app adds itself (`auth.json`, …). `System.Configuration`
//! (`ConfigurationManager`) reads a second store: web.config's
//! `<connectionStrings>` and `<appSettings>` on .NET Framework, or
//! `App.dll.config` on .NET (Core).
//!
//! [`Sources`] gathers the definitions from those files; [`Sources::resolve`]
//! says which one a lookup gets in a given environment, using the order the
//! default host loads them:
//!
//! 1. `appsettings.json`, then `appsettings.{Env}.json` on top;
//! 2. environment variables (`ConnectionStrings__Default`) on top of those;
//! 3. other JSON sets: the app adds them in `Program.cs`, so their place in
//!    the order is not known here. When one of them and the above both set a
//!    key, no winner is named ([`Resolution::ambiguous`]).
//!
//! The environment is web.config's `ASPNETCORE_ENVIRONMENT` (or
//! `DOTNET_ENVIRONMENT`); without one the host uses `Production`, unless it
//! is set on the server (app pool or machine), which these files cannot show.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::{json, layers, xml};

/// Which store and file kind a [`Definition`] is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// `name.json` (`env: None`) or `name.{Env}.json`.
    Json { stem: String, env: Option<String> },
    /// `<connectionStrings><add name=… connectionString=…>`, in web.config
    /// or (`dll_config`) in `App.dll.config`.
    ConnectionString { dll_config: bool },
    /// `<appSettings><add key=… value=…>`, as above.
    AppSetting { dll_config: bool },
    /// web.config `<aspNetCore><environmentVariables><environmentVariable>`.
    EnvironmentVariable,
}

/// One place a value is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    /// Index into [`Sources::files`].
    pub file: usize,
    pub origin: Origin,
    /// The name looked up: a JSON key path (`ConnectionStrings:Default`),
    /// an `<add>` name or key, or an environment variable name.
    pub name: String,
    pub value: String,
    /// The flattened key path in its file, for masking secrets
    /// (`configuration/connectionStrings/add[@name=Default]/@connectionString`).
    pub path: String,
    /// Zero-based line of the value.
    pub line: usize,
    /// Byte range of the value as written.
    pub span: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFile {
    pub path: PathBuf,
    /// Short name for the UI: the file name, with its folder when it is not
    /// next to the app (`config/appsettings.json`).
    pub label: String,
}

/// The config files of one app, and every value they set.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub files: Vec<SourceFile>,
    pub defs: Vec<Definition>,
    /// The `ASPNETCORE_ENVIRONMENT` / `DOTNET_ENVIRONMENT` definition in
    /// web.config, if any (index into `defs`).
    pub environment: Option<usize>,
    /// Environments that have a file (`appsettings.Production.json` →
    /// `Production`), sorted.
    pub environments: Vec<String>,
    /// .NET (Core): a `*.runtimeconfig.json`, or web.config starts the app
    /// through the ASP.NET Core Module. Its `ConfigurationManager` reads
    /// `App.dll.config`, not web.config.
    pub net_core: bool,
    /// The folder the app runs from (NLog's `${basedir}`): where web.config
    /// or the runtimeconfig is, else the first folder read.
    pub app_root: Option<PathBuf>,
    /// The app's `*.deps.json` (which packages it ships with).
    pub deps: Option<String>,
    /// Files that do not parse: `(file index, message)`. Their values are
    /// missing from `defs`.
    pub broken: Vec<(usize, String)>,
}

/// What a consumer asks for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Lookup {
    /// An `IConfiguration` key, `:`-separated (`ConnectionStrings:Default`).
    Config(String),
    /// `ConfigurationManager.ConnectionStrings[name]`.
    ConnectionString(String),
    /// `ConfigurationManager.AppSettings[key]`.
    AppSetting(String),
    /// An environment variable.
    Environment(String),
}

impl Lookup {
    /// `ConnectionStrings:Default`, `connectionStrings › Default`, ….
    pub fn label(&self) -> String {
        match self {
            Lookup::Config(k) => k.clone(),
            Lookup::ConnectionString(n) => format!("connectionStrings › {n}"),
            Lookup::AppSetting(k) => format!("appSettings › {k}"),
            Lookup::Environment(n) => format!("%{n}%"),
        }
    }
}

/// What a lookup gets in one environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolution {
    pub environment: String,
    /// Definitions that apply in this environment (indexes into `defs`),
    /// the winner first when there is one.
    pub candidates: Vec<usize>,
    pub winner: Option<usize>,
    /// Set by an app-added JSON file *and* by another source: which wins
    /// depends on the order `Program.cs` adds them.
    pub ambiguous: bool,
    /// The key names a section (it has child keys), not a value.
    pub section: bool,
    /// A .NET (Core) app whose web.config has it, while `ConfigurationManager`
    /// reads `App.dll.config` (which does not).
    pub only_in_web_config: bool,
}

impl Resolution {
    pub fn found(&self) -> bool {
        !self.candidates.is_empty()
    }
}

const MAX_FILE: u64 = 4 << 20;

/// JSON files that are not configuration.
fn not_config_json(lower: &str) -> bool {
    lower.ends_with(".deps.json")
        || lower.ends_with(".runtimeconfig.json")
        || lower.ends_with(".runtimeconfig.dev.json")
        || lower.ends_with(".staticwebassets.runtime.json")
        || lower.ends_with(".endpoints.json")
        || matches!(
            lower,
            "package.json"
                | "package-lock.json"
                | "tsconfig.json"
                | "launchsettings.json"
                | "libman.json"
                | "bundleconfig.json"
                | "global.json"
                | "web.config.json"
        )
}

impl Sources {
    /// Read the config files of the app that `dir` belongs to: `dir` itself
    /// and, when `dir` has no web.config but its parent does (settings kept
    /// in a `config\` folder), the parent too.
    pub fn load(dir: &Path) -> Self {
        Self::load_with(dir, |p| {
            let bytes = std::fs::read(p).ok()?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            Some(
                text.strip_prefix('\u{feff}')
                    .map(str::to_string)
                    .unwrap_or(text),
            )
        })
    }

    /// [`Sources::load`] with a reader of its own (decoding, open editors).
    pub fn load_with(dir: &Path, read: impl Fn(&Path) -> Option<String>) -> Self {
        let mut dirs = vec![dir.to_path_buf()];
        let has = |d: &Path, name: &str| d.join(name).is_file();
        if !has(dir, "web.config")
            && let Some(parent) = dir.parent()
            && (has(parent, "web.config") || dir_has_runtimeconfig(parent))
        {
            dirs.insert(0, parent.to_path_buf());
        }
        let root = dirs[0].clone();
        let mut files = Vec::new();
        for d in &dirs {
            let Ok(list) = std::fs::read_dir(d) else {
                continue;
            };
            let mut names: Vec<PathBuf> = list
                .flatten()
                .filter(|e| {
                    e.file_type().is_ok_and(|t| t.is_file())
                        && e.metadata().is_ok_and(|m| m.len() <= MAX_FILE)
                })
                .map(|e| e.path())
                .filter(|p| interesting(p))
                .collect();
            names.sort();
            for p in names {
                if let Some(text) = read(&p) {
                    files.push((p, text));
                }
            }
        }
        let mut s = Self::from_texts(files);
        s.app_root = Some(root.clone());
        for f in &mut s.files {
            f.label = label(&root, &f.path);
        }
        s
    }

    /// Build from file texts (path, text); the paths' names decide what each
    /// file is.
    pub fn from_texts(files: Vec<(PathBuf, String)>) -> Self {
        let mut s = Sources::default();
        // Base JSON files present, per folder: `stem.Env.json` is an
        // environment layer only next to its `stem.json`.
        let bases: Vec<(PathBuf, String)> = files
            .iter()
            .filter_map(|(p, _)| {
                let lower = p.file_name()?.to_string_lossy().to_lowercase();
                if not_config_json(&lower) {
                    return None;
                }
                match layers::layer_name(p)? {
                    (stem, None) => Some((p.parent()?.to_path_buf(), stem.to_lowercase())),
                    _ => None,
                }
            })
            .collect();
        let mut envs: Vec<String> = Vec::new();
        for (path, text) in files {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let lower = name.to_lowercase();
            let file = s.files.len();
            let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
            if lower.ends_with(".runtimeconfig.json") {
                s.net_core = true;
                if s.app_root.is_none() {
                    s.app_root = Some(dir);
                }
                continue;
            }
            if lower.ends_with(".deps.json") {
                s.deps = Some(text);
                continue;
            }
            if lower.ends_with(".json") {
                if not_config_json(&lower) {
                    continue;
                }
                let Some((stem, env)) = layers::layer_name(&path) else {
                    continue;
                };
                let (stem, env) = match env {
                    Some(e)
                        if bases
                            .iter()
                            .any(|(d, b)| *d == dir && *b == stem.to_lowercase()) =>
                    {
                        (stem, Some(e))
                    }
                    Some(e) => (format!("{stem}.{e}"), None),
                    None => (stem, None),
                };
                s.files.push(SourceFile {
                    path: path.clone(),
                    label: name,
                });
                if let Some(e) = &env
                    && !envs.iter().any(|x| x.eq_ignore_ascii_case(e))
                {
                    envs.push(e.clone());
                }
                match json::flatten(&text) {
                    Ok(entries) => {
                        for e in entries {
                            s.defs.push(Definition {
                                file,
                                origin: Origin::Json {
                                    stem: stem.clone(),
                                    env: env.clone(),
                                },
                                name: e.path.clone(),
                                value: e.value,
                                path: e.path,
                                line: e.line,
                                span: e.span,
                            });
                        }
                    }
                    Err(issue) => s
                        .broken
                        .push((file, format!("line {}: {}", issue.line + 1, issue.message))),
                }
                continue;
            }
            let web = lower == "web.config";
            let dll = lower.ends_with(".dll.config") || lower.ends_with(".exe.config");
            if !(web || dll) {
                continue;
            }
            if web && s.app_root.is_none() {
                s.app_root = Some(dir);
            }
            s.files.push(SourceFile {
                path: path.clone(),
                label: name,
            });
            match xml::flatten(&text) {
                Ok(entries) => s.read_xml(file, &entries, dll),
                Err(issue) => s
                    .broken
                    .push((file, format!("line {}: {}", issue.line + 1, issue.message))),
            }
        }
        envs.sort_by_key(|e| e.to_lowercase());
        s.environments = envs;
        s.environment = s
            .defs
            .iter()
            .rposition(|d| {
                d.origin == Origin::EnvironmentVariable
                    && d.name.eq_ignore_ascii_case("ASPNETCORE_ENVIRONMENT")
            })
            .or_else(|| {
                s.defs.iter().rposition(|d| {
                    d.origin == Origin::EnvironmentVariable
                        && d.name.eq_ignore_ascii_case("DOTNET_ENVIRONMENT")
                })
            });
        s
    }

    fn read_xml(&mut self, file: usize, entries: &[crate::Entry], dll_config: bool) {
        for e in entries {
            let lower = e.path.to_ascii_lowercase();
            let (origin, name) = if let Some(n) = last_identity(
                &e.path,
                "/connectionStrings/add[@name=",
                "]/@connectionString",
            ) {
                (Origin::ConnectionString { dll_config }, n)
            } else if let Some(n) = last_identity(&e.path, "/appSettings/add[@key=", "]/@value") {
                (Origin::AppSetting { dll_config }, n)
            } else if !dll_config
                && let Some(n) = last_identity(
                    &e.path,
                    "/environmentVariables/environmentVariable[@name=",
                    "]/@value",
                )
            {
                (Origin::EnvironmentVariable, n)
            } else {
                if !dll_config
                    && (lower.ends_with("/aspnetcore/@processpath")
                        || lower.ends_with("/handlers/add[@name=aspnetcore]/@modules"))
                {
                    self.net_core = true;
                }
                continue;
            };
            self.defs.push(Definition {
                file,
                origin,
                name,
                value: e.value.clone(),
                path: e.path.clone(),
                line: e.line,
                span: e.span.clone(),
            });
        }
    }

    /// The environment the app runs as, and whether web.config says so
    /// (otherwise `Production`, the host's default, is assumed).
    pub fn running_environment(&self) -> (String, bool) {
        match self.environment.map(|i| &self.defs[i]) {
            Some(d) if !d.value.trim().is_empty() => (d.value.trim().to_string(), true),
            _ => ("Production".to_string(), false),
        }
    }

    /// The running environment first, then every other environment that has
    /// a file.
    pub fn environments_to_check(&self) -> Vec<String> {
        let (run, _) = self.running_environment();
        let mut out = vec![run.clone()];
        out.extend(
            self.environments
                .iter()
                .filter(|e| !e.eq_ignore_ascii_case(&run))
                .cloned(),
        );
        out
    }

    /// Display name of a definition's file.
    pub fn file_label(&self, def: usize) -> &str {
        &self.files[self.defs[def].file].label
    }

    /// Every definition for `what`, in any environment.
    pub fn defined(&self, what: &Lookup) -> Vec<usize> {
        (0..self.defs.len())
            .filter(|&i| self.matches(i, what))
            .collect()
    }

    fn matches(&self, i: usize, what: &Lookup) -> bool {
        let d = &self.defs[i];
        match (what, &d.origin) {
            (Lookup::Config(k), Origin::Json { .. }) => d.name.eq_ignore_ascii_case(k),
            (Lookup::Config(k), Origin::EnvironmentVariable) => {
                d.name.replace("__", ":").eq_ignore_ascii_case(k)
            }
            (Lookup::ConnectionString(n), Origin::ConnectionString { .. }) => {
                d.name.eq_ignore_ascii_case(n)
            }
            (Lookup::AppSetting(n), Origin::AppSetting { .. }) => d.name.eq_ignore_ascii_case(n),
            (Lookup::Environment(n), Origin::EnvironmentVariable) => d.name.eq_ignore_ascii_case(n),
            _ => false,
        }
    }

    /// Which definition `what` gets when the app runs as `environment`.
    pub fn resolve(&self, what: &Lookup, environment: &str) -> Resolution {
        let mut r = Resolution {
            environment: environment.to_string(),
            ..Default::default()
        };
        let all = self.defined(what);
        match what {
            Lookup::Config(key) => {
                // Per JSON set: the environment layer, else the base (the
                // last one in a file wins, as .NET reads it).
                let mut stems: Vec<(String, Option<usize>, Option<usize>)> = Vec::new();
                let mut env_var = None;
                for &i in &all {
                    match &self.defs[i].origin {
                        Origin::Json { stem, env } => {
                            let slot = match stems
                                .iter()
                                .position(|(s, _, _)| s.eq_ignore_ascii_case(stem))
                            {
                                Some(p) => p,
                                None => {
                                    stems.push((stem.clone(), None, None));
                                    stems.len() - 1
                                }
                            };
                            match env {
                                None => stems[slot].1 = Some(i),
                                Some(e) if e.eq_ignore_ascii_case(environment) => {
                                    stems[slot].2 = Some(i)
                                }
                                Some(_) => {}
                            }
                        }
                        Origin::EnvironmentVariable => env_var = Some(i),
                        _ => {}
                    }
                }
                let pick = |(_, base, env): &(String, Option<usize>, Option<usize>)| env.or(*base);
                let app = stems
                    .iter()
                    .find(|(s, _, _)| s.eq_ignore_ascii_case("appsettings"))
                    .and_then(pick);
                let others: Vec<usize> = stems
                    .iter()
                    .filter(|(s, _, _)| !s.eq_ignore_ascii_case("appsettings"))
                    .filter_map(pick)
                    .collect();
                let main = env_var.or(app);
                if others.is_empty() {
                    r.winner = main;
                } else if main.is_none() && others.len() == 1 {
                    r.winner = Some(others[0]);
                } else {
                    r.ambiguous = true;
                }
                r.candidates = r.winner.into_iter().collect();
                for c in env_var.into_iter().chain(app).chain(others) {
                    if !r.candidates.contains(&c) {
                        r.candidates.push(c);
                    }
                }
                let prefix = format!("{}:", key.to_ascii_lowercase());
                r.section = self.defs.iter().any(|d| {
                    matches!(d.origin, Origin::Json { .. })
                        && d.name.to_ascii_lowercase().starts_with(&prefix)
                });
            }
            Lookup::ConnectionString(_) | Lookup::AppSetting(_) => {
                let dll = |i: &usize| {
                    matches!(
                        self.defs[*i].origin,
                        Origin::ConnectionString { dll_config: true }
                            | Origin::AppSetting { dll_config: true }
                    )
                };
                let read: Vec<usize> = all
                    .iter()
                    .copied()
                    .filter(|i| dll(i) == self.net_core)
                    .collect();
                if read.is_empty() && self.net_core && !all.is_empty() {
                    r.only_in_web_config = true;
                }
                r.winner = read.last().copied();
                r.candidates = read.into_iter().rev().collect();
            }
            Lookup::Environment(_) => {
                r.winner = all.last().copied();
                r.candidates = all.into_iter().rev().collect();
            }
        }
        r
    }

    /// Every connection string the app's files set, as lookups (JSON
    /// `ConnectionStrings:*`, web.config / App.dll.config `<connectionStrings>`,
    /// `ConnectionStrings__*` environment variables), in file order.
    pub fn connection_strings(&self) -> Vec<Lookup> {
        let mut out: Vec<Lookup> = Vec::new();
        for d in &self.defs {
            let l = match &d.origin {
                Origin::Json { .. } | Origin::EnvironmentVariable => {
                    let k = d.name.replace("__", ":");
                    let lower = k.to_ascii_lowercase();
                    match lower.strip_prefix("connectionstrings:") {
                        Some(rest) if !rest.contains(':') => Lookup::Config(format!(
                            "ConnectionStrings:{}",
                            &k["ConnectionStrings:".len()..]
                        )),
                        _ => continue,
                    }
                }
                Origin::ConnectionString { .. } => Lookup::ConnectionString(d.name.clone()),
                Origin::AppSetting { .. } => continue,
            };
            if !out.iter().any(|o| same_lookup(o, &l)) {
                out.push(l);
            }
        }
        out
    }
}

/// Same lookup, names compared as .NET does (case-insensitively).
pub fn same_lookup(a: &Lookup, b: &Lookup) -> bool {
    match (a, b) {
        (Lookup::Config(x), Lookup::Config(y))
        | (Lookup::ConnectionString(x), Lookup::ConnectionString(y))
        | (Lookup::AppSetting(x), Lookup::AppSetting(y))
        | (Lookup::Environment(x), Lookup::Environment(y)) => x.eq_ignore_ascii_case(y),
        _ => false,
    }
}

/// `…/connectionStrings/add[@name=Default]/@connectionString` → `Default`
/// (the last such segment; tags compared case-insensitively).
fn last_identity(path: &str, open: &str, close: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    if !lower.ends_with(&close.to_ascii_lowercase()) {
        return None;
    }
    let at = lower.rfind(&open.to_ascii_lowercase())?;
    let start = at + open.len();
    let end = path.len() - close.len();
    (start <= end).then(|| path[start..end].to_string())
}

fn interesting(p: &Path) -> bool {
    let Some(name) = p.file_name() else {
        return false;
    };
    let lower = name.to_string_lossy().to_lowercase();
    lower.ends_with(".json")
        || lower == "web.config"
        || lower.ends_with(".dll.config")
        || lower.ends_with(".exe.config")
}

fn dir_has_runtimeconfig(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .ends_with(".runtimeconfig.json")
        })
}

fn label(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}
