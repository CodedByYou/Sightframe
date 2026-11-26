//! Deploying a published app (a folder, e.g. `dotnet publish` output) to the
//! folder of an IIS application, without the usual accidents:
//!
//! - The server's configuration is kept: the root `web.config`,
//!   `appsettings*.json` and other root `*.config` files, and settings files
//!   found elsewhere (see `detect`: by what names them, not by folder), hold the server's
//!   real settings, while a package's copies often hold placeholders
//!   (`#{ConnectionString}#`, `__DbPassword__`). Settings the package adds
//!   are listed (names only), and placeholders are pointed out.
//! - Other applications are left alone: a site's folder can hold the
//!   folders of its sub-applications and virtual directories; whatever the
//!   package has there is skipped unless asked for.
//! - Nothing on the server is deleted (logs, uploads, `App_Data` stay).
//! - Logs are never written: a package's `logs/` folder and `*.log` files
//!   (some builds ship them) are skipped, so a server log of the same name
//!   is never replaced. Not being replaced, logs are never backed up either.
//!
//! `plan` only reads. Files are compared by content, since publishing
//! touches every timestamp.

mod detect;
pub mod link;
mod placeholders;
pub mod release;
pub mod run;
pub mod unpack;

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub use placeholders::{Placeholder, placeholders};

/// Which files are kept from the server, which always come from the package.
#[derive(Clone, Debug)]
pub struct Rules {
    /// File name patterns (`*` wildcard), at the application's root only:
    /// the server's copy is kept when it has one.
    pub keep: Vec<String>,
    /// Patterns (any folder) always taken from the package, even when `keep`
    /// matches: they belong to the build (`App.dll.config`, runtime files).
    pub always_take: Vec<String>,
    /// Files (relative paths) the user chose to take from the package
    /// although they would be kept.
    pub take: Vec<String>,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            keep: [
                "web.config",
                "appsettings*.json",
                "*.config",
                "secrets.json",
            ]
            .map(String::from)
            .to_vec(),
            always_take: [
                "*.runtimeconfig.json",
                "*.deps.json",
                "*.dll.config",
                "*.exe.config",
            ]
            .map(String::from)
            .to_vec(),
            take: Vec::new(),
        }
    }
}

/// `*` matches any run of characters; case-insensitive (Windows).
pub fn matches(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.to_lowercase(), name.to_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == n;
    }
    let mut rest = n.as_str();
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else {
                return false;
            };
            rest = r;
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else {
                return false;
            };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

/// A folder in the target that belongs to another application or a virtual
/// directory: the package's files there are not copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skip {
    /// Relative to the target, `/` separated: `api`, `api/v2`.
    pub rel: String,
    /// "application /api", "virtual directory /assets".
    pub what: String,
}

/// Folders under `target` that are other applications' or virtual
/// directories' (`others`: their physical folder and a label), as relative
/// paths. Paths compare without case, with either separator.
pub fn nested(target: &Path, others: &[(PathBuf, String)]) -> Vec<Skip> {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string()
    };
    let root = norm(target);
    let mut out: Vec<Skip> = others
        .iter()
        .filter_map(|(dir, what)| {
            let d = norm(dir);
            // `root` + `/…`, compared without (ASCII) case, on the original text.
            let head = d.get(..root.len())?;
            if !head.eq_ignore_ascii_case(&root) {
                return None;
            }
            let rel = d[root.len()..].strip_prefix('/')?;
            // `site/../elsewhere` is not inside the site.
            let inside = !rel.is_empty()
                && !rel
                    .split('/')
                    .any(|c| c == ".." || c == "." || c.is_empty());
            inside.then(|| Skip {
                rel: rel.to_string(),
                what: what.clone(),
            })
        })
        .collect();
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    out.dedup_by(|a, b| a.rel.eq_ignore_ascii_case(&b.rel));
    out
}

/// A configuration file the server keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptConfig {
    pub rel: String,
    /// Why it is the server's: "kept at the root", "the application loads
    /// it (named in web.config)", …
    pub why: String,
    /// The package's copy differs from the server's.
    pub differs: bool,
    /// Settings the package's copy has and the server's lacks (names only):
    /// the new version may expect them.
    pub new_keys: Vec<String>,
    /// Those of them whose value in the package is a placeholder: (name,
    /// placeholder). Merged as they are, they would bring it in.
    pub placeholder_keys: Vec<(String, String)>,
    /// Problems the kept file would have with the new files (an ASP.NET
    /// Core web.config starting a DLL the package no longer has).
    pub warnings: Vec<String>,
}

/// What a deploy would do.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub new_files: Vec<String>,
    pub changed: Vec<String>,
    pub unchanged: usize,
    /// Bytes of `new_files` and `changed`.
    pub bytes: u64,
    pub kept: Vec<KeptConfig>,
    /// The package's folders left alone, and why; with the files skipped.
    pub skipped: Vec<(Skip, usize)>,
    /// Files only on the server (left alone).
    pub server_only: usize,
    /// Files that would be kept, taken from the package as the user chose
    /// (`Rules::take`), with why they would have been kept.
    pub taken: Vec<(String, String)>,
    /// Log files in the package (`logs/`, `*.log`): never deployed.
    pub logs_skipped: usize,
    /// Placeholders in configuration files that will be in use after the
    /// deploy: the package's (copied) or the server's (kept).
    pub placeholders: Vec<Placeholder>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.new_files.is_empty() && self.changed.is_empty()
    }

    /// New configuration files at the application's root
    /// (`appsettings.Staging.json`), with when they take effect.
    pub fn new_configs(&self) -> Vec<(String, String)> {
        self.new_files
            .iter()
            .filter(|f| {
                let name = f.rsplit('/').next().unwrap_or(f);
                is_config_name(name)
                    && (!f.contains('/') || name.to_lowercase().starts_with("appsettings"))
            })
            // Build output (`*.deps.json`, `*.runtimeconfig.json`) is not settings.
            .filter(|f| {
                let name = f.rsplit('/').next().unwrap_or(f);
                !Rules::default()
                    .always_take
                    .iter()
                    .any(|p| matches(p, name))
            })
            .map(|f| {
                let name = f.rsplit('/').next().unwrap_or(f);
                let lower = name.to_lowercase();
                let when = match lower
                    .strip_prefix("appsettings.")
                    .and_then(|r| r.strip_suffix(".json"))
                {
                    Some(env) if !env.is_empty() => {
                        let env = &name["appsettings.".len()..name.len() - ".json".len()];
                        format!("used when ASPNETCORE_ENVIRONMENT is {env}")
                    }
                    _ => "read by the application or IIS".to_string(),
                };
                (f.clone(), when)
            })
            .collect()
    }

    /// Program files (`.dll`, `.exe`) the deploy replaces or adds: the
    /// running application holds those, so it must stop for them. Without
    /// any (static files, views, scripts) it can stay up: each file is
    /// swapped in one step.
    pub fn programs(&self) -> Vec<&str> {
        self.changed
            .iter()
            .chain(&self.new_files)
            .map(String::as_str)
            .filter(|f| {
                let l = f.to_lowercase();
                l.ends_with(".dll") || l.ends_with(".exe")
            })
            .collect()
    }
}

/// Every file under `root`, relative, `/` separated (hidden folders such as
/// `.git` left out).
fn files(root: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in fs::read_dir(root.join(&rel))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = rel.join(&name);
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                out.push(path.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Same bytes? Sizes first; then streamed, never both files whole in memory.
pub(crate) fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (ma, mb) = (fs::metadata(a)?, fs::metadata(b)?);
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

pub(crate) fn is_config_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.ends_with(".config") || n.ends_with(".json") || n.ends_with(".xml")
}

/// Settings in a configuration file (JSON keys, XML paths) with their
/// values; empty when it does not parse.
pub(crate) fn settings(name: &str, text: &str) -> std::collections::BTreeMap<String, String> {
    let entries = if name.to_lowercase().ends_with(".json") {
        np_formats::json::flatten(text).unwrap_or_default()
    } else {
        np_formats::xml::flatten(text).unwrap_or_default()
    };
    entries.into_iter().map(|e| (e.path, e.value)).collect()
}

/// What deploying `package` to `target` would do. `skips`: other
/// applications' folders (`nested`); `include`: those of them to deploy
/// anyway.
pub fn plan(
    package: &Path,
    target: &Path,
    skips: &[Skip],
    include: &[String],
    rules: &Rules,
) -> io::Result<Plan> {
    let mut plan = Plan::default();
    let package_files = files(package)?;
    let target_files: BTreeSet<String> = if target.is_dir() {
        files(target)?
            .into_iter()
            .map(|f| f.to_lowercase())
            .collect()
    } else {
        BTreeSet::new()
    };
    let skipped_dir = |rel: &str| {
        let lower = rel.to_lowercase();
        skips.iter().position(|s| {
            let d = s.rel.to_lowercase();
            (lower.starts_with(&d) && lower[d.len()..].starts_with('/'))
                && !include.iter().any(|i| i.eq_ignore_ascii_case(&s.rel))
        })
    };
    let mut skip_counts = vec![0usize; skips.len()];
    // What the application names (read once, when a file below the root
    // needs it).
    let mut refs: Option<detect::References> = None;
    let is_log = |rel: &str| {
        let l = rel.to_lowercase();
        l.starts_with("logs/") || l.ends_with(".log")
    };
    let mut package_lower = BTreeSet::new();
    for rel in &package_files {
        package_lower.insert(rel.to_lowercase());
        if let Some(i) = skipped_dir(rel) {
            skip_counts[i] += 1;
            continue;
        }
        if is_log(rel) {
            plan.logs_skipped += 1;
            continue;
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let at_root = !rel.contains('/');
        let src = package.join(rel);
        let dst = target.join(rel);
        let on_server = target_files.contains(&rel.to_lowercase());
        let build_file = rules.always_take.iter().any(|p| matches(p, name));
        let (server, ours) = if on_server && is_config_name(name) && !build_file {
            (
                fs::read_to_string(&dst).unwrap_or_default(),
                fs::read_to_string(&src).unwrap_or_default(),
            )
        } else {
            Default::default()
        };
        let why = if !on_server || build_file || !is_config_name(name) {
            None
        } else if at_root {
            rules
                .keep
                .iter()
                .any(|p| matches(p, name))
                .then(|| "the server's settings, at the application's root".to_string())
        } else {
            let refs = refs
                .get_or_insert_with(|| detect::References::find(package, target, &package_files));
            detect::why_kept(rel, refs, &server, &ours)
        };
        let why = match why {
            Some(w) if rules.take.iter().any(|t| t.eq_ignore_ascii_case(rel)) => {
                plan.taken.push((rel.clone(), w));
                None
            }
            w => w,
        };
        if let Some(why) = why {
            let (theirs, mine) = (settings(name, &server), settings(name, &ours));
            let new_keys: Vec<String> = mine
                .keys()
                .filter(|k| !theirs.contains_key(*k))
                .cloned()
                .collect();
            let placeholder_keys = new_keys
                .iter()
                .filter_map(|k| {
                    Some((
                        k.clone(),
                        placeholders(rel, &mine[k]).into_iter().next()?.text,
                    ))
                })
                .collect();
            plan.placeholders.extend(placeholders(rel, &server));
            plan.kept.push(KeptConfig {
                rel: rel.clone(),
                why,
                differs: ours != server,
                new_keys,
                placeholder_keys,
                warnings: Vec::new(),
            });
            continue;
        }
        if on_server {
            if same_content(&src, &dst)? {
                plan.unchanged += 1;
                continue;
            }
            plan.changed.push(rel.clone());
        } else {
            plan.new_files.push(rel.clone());
        }
        plan.bytes += fs::metadata(&src)?.len();
        if is_config_name(name) {
            plan.placeholders.extend(placeholders(
                rel,
                &fs::read_to_string(&src).unwrap_or_default(),
            ));
        }
    }
    // Files only on the server, outside other applications' folders (those
    // are listed as left alone already).
    let in_skipped = |f: &str| {
        skips.iter().any(|s| {
            let d = s.rel.to_lowercase();
            f.starts_with(&d) && f[d.len()..].starts_with('/')
        })
    };
    plan.server_only = target_files
        .iter()
        .filter(|f| !package_lower.contains(*f) && !in_skipped(f))
        .count();
    plan.skipped = skips
        .iter()
        .cloned()
        .zip(skip_counts)
        .filter(|(_, n)| *n > 0)
        .collect();

    // A kept ASP.NET Core web.config must still start a program that exists.
    let after = |rel: &str| {
        let l = rel.to_lowercase();
        package_lower.contains(&l) || target_files.contains(&l)
    };
    for k in plan
        .kept
        .iter_mut()
        .filter(|k| k.rel.eq_ignore_ascii_case("web.config"))
    {
        let text = fs::read_to_string(target.join(&k.rel)).unwrap_or_default();
        k.warnings = np_formats::webconfig::file_issues(&text, after)
            .into_iter()
            .map(|i| i.message)
            .collect();
    }
    Ok(plan)
}

#[cfg(test)]
mod tests;
