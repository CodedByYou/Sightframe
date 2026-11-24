//! Which deployment environment a file belongs to, guessed from its path.
//!
//! `D:\sites\prod\Api\appsettings.json`, `appsettings.Production.json` and
//! `C:\inetpub\Api-Staging\web.config` are recognised, so the UI can flag a
//! production file before it is edited.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Environment {
    Production,
    Staging,
    Uat,
    Qa,
    Test,
    Development,
    Local,
}

impl Environment {
    pub fn badge(self) -> &'static str {
        match self {
            Environment::Production => "PROD",
            Environment::Staging => "STAGING",
            Environment::Uat => "UAT",
            Environment::Qa => "QA",
            Environment::Test => "TEST",
            Environment::Development => "DEV",
            Environment::Local => "LOCAL",
        }
    }

    /// Full name for labels: "Production", "Staging", ….
    pub fn name(self) -> &'static str {
        match self {
            Environment::Production => "Production",
            Environment::Staging => "Staging",
            Environment::Uat => "UAT",
            Environment::Qa => "QA",
            Environment::Test => "Test",
            Environment::Development => "Development",
            Environment::Local => "Local",
        }
    }

    /// Production is the one to be careful with; pre-production is close.
    pub fn risk(self) -> Risk {
        match self {
            Environment::Production => Risk::High,
            Environment::Staging | Environment::Uat => Risk::Medium,
            _ => Risk::Low,
        }
    }

    fn from_token(token: &str) -> Option<Self> {
        Some(match token.to_ascii_lowercase().as_str() {
            "production" | "prod" | "prd" | "live" => Environment::Production,
            "staging" | "stage" | "stg" | "preprod" | "preproduction" => Environment::Staging,
            "uat" => Environment::Uat,
            "qa" => Environment::Qa,
            "test" | "tst" | "testing" => Environment::Test,
            "development" | "dev" => Environment::Development,
            "local" | "localhost" => Environment::Local,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    High,
    Medium,
    Low,
}

fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(['.', '-', '_', ' ', '@']).filter(|t| !t.is_empty())
}

/// The environment named by the file name (`appsettings.Production.json`)
/// or, failing that, by the nearest folder (`…\prod\Api\`, `Api-Staging`).
pub fn detect_environment(path: &Path) -> Option<Environment> {
    if let Some(name) = path.file_name().map(|n| n.to_string_lossy())
        && let Some(env) = tokens(&name).find_map(Environment::from_token)
    {
        return Some(env);
    }
    let parent = path.parent()?;
    let folders: Vec<String> = parent
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    folders
        .iter()
        .rev()
        .find_map(|f| tokens(f).find_map(Environment::from_token))
}

/// One clickable piece of a path breadcrumb.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub name: String,
    /// The folder (or file) this segment points at.
    pub path: PathBuf,
}

/// Split a path into breadcrumb segments, the home folder collapsed to `~`.
pub fn breadcrumb(path: &Path) -> Vec<Segment> {
    let home = home_dir();
    let (start, rest): (Vec<Segment>, &Path) = match home
        .as_deref()
        .and_then(|h| path.strip_prefix(h).ok().map(|r| (h, r)))
    {
        Some((h, r)) => (
            vec![Segment {
                name: "~".into(),
                path: h.to_path_buf(),
            }],
            r,
        ),
        None => (Vec::new(), path),
    };
    let mut out = start;
    let mut acc = out.last().map(|s| s.path.clone()).unwrap_or_default();
    for c in rest.components() {
        acc.push(c.as_os_str());
        let name = match c {
            Component::RootDir => continue,
            Component::Prefix(p) => p.as_os_str().to_string_lossy().into_owned(),
            other => other.as_os_str().to_string_lossy().into_owned(),
        };
        out.push(Segment {
            name,
            path: acc.clone(),
        });
    }
    out
}

fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        None // Windows paths read fine as-is; C:\Users\me is not noise there.
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environments() {
        let d = |p: &str| detect_environment(Path::new(p));
        assert_eq!(
            d("/srv/prod/Api/appsettings.json"),
            Some(Environment::Production)
        );
        assert_eq!(
            d("/srv/Api/appsettings.Staging.json"),
            Some(Environment::Staging)
        );
        // The file name wins over the folder.
        assert_eq!(
            d("/srv/prod/Api/appsettings.Development.json"),
            Some(Environment::Development)
        );
        assert_eq!(d("/inetpub/Api-UAT/web.config"), Some(Environment::Uat));
        // Nearest folder wins.
        assert_eq!(
            d("/deploy/test/prod/web.config"),
            Some(Environment::Production)
        );
        // Whole tokens only: "devices" is not "dev", "product" is not "prod".
        assert_eq!(d("/srv/devices/product/appsettings.json"), None);
        assert_eq!(Environment::Production.risk(), Risk::High);
    }

    #[test]
    fn breadcrumb_segments() {
        let segs = breadcrumb(Path::new("/srv/deploy/prod/web.config"));
        let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["srv", "deploy", "prod", "web.config"]);
        assert_eq!(segs[2].path, Path::new("/srv/deploy/prod"));
    }
}
