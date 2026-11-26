//! Which settings files below the root are the server's, found per file
//! rather than by folder name (a `config` folder may hold DLLs too, and
//! settings live in folders of any name). A `.json` / `.config` / `.xml`
//! file the server has is kept when one of these says it is settings:
//!
//! - the application points at it: named in a root settings file
//!   (`configSource="config\db.config"`, an NLog path in appsettings) or
//!   compiled into its main DLL (`AddJsonFile("config/appsettings.json")`);
//! - its name is a settings name (`appsettings*.json`, `NLog.config`, …);
//! - the package's copy has placeholders (`#{Db}#`);
//! - the server's copy holds its own connection strings or secrets.
//!
//! Each kept file says which, and can be taken from the package instead.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use regex::Regex;

/// Settings names, below the root (the root has its own rules).
const SETTINGS_NAMES: [&str; 7] = [
    "appsettings*.json",
    "secrets.json",
    "nlog.config",
    "nlog.*.config",
    "log4net.config",
    "connectionstrings*.config",
    "*.settings.json",
];

/// Keys whose values are the server's own.
const SECRET_WORDS: [&str; 8] = [
    "connectionstring",
    "password",
    "pwd",
    "secret",
    "apikey",
    "api_key",
    "token",
    "accesskey",
];

/// Files the application names: lowercased path (`/` separated, as written)
/// → where it is named.
pub(crate) struct References(BTreeMap<String, String>);

fn normalize(p: &str) -> String {
    let p = p.trim().replace('\\', "/").to_lowercase();
    let p = p
        .trim_start_matches("~/")
        .trim_start_matches("./")
        .trim_start_matches('/');
    p.to_string()
}

impl References {
    /// Read the root settings files (server's and package's) and the main
    /// DLL for the files they name.
    pub(crate) fn find(package: &Path, target: &Path, package_files: &[String]) -> References {
        let mut out = BTreeMap::new();
        let quoted =
            Regex::new(r#"["'>]([^"'<>\r\n]{1,200}?\.(?:json|config|xml))["'<]"#).expect("regex");
        for root in [target, package] {
            for e in fs::read_dir(root).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !e.file_type().is_ok_and(|t| t.is_file()) || !crate::is_config_name(&name) {
                    continue;
                }
                let Ok(text) = fs::read_to_string(e.path()) else {
                    continue;
                };
                for c in quoted.captures_iter(&text) {
                    out.entry(normalize(&c[1])).or_insert_with(|| name.clone());
                }
            }
        }
        // The main DLL: the one a runtimeconfig is named after.
        for f in package_files.iter().filter(|f| !f.contains('/')) {
            let Some(stem) = f.strip_suffix(".runtimeconfig.json") else {
                continue;
            };
            let dll = format!("{stem}.dll");
            let path = package.join(&dll);
            if fs::metadata(&path).is_ok_and(|m| m.len() < 64 << 20)
                && let Ok(bytes) = fs::read(&path)
            {
                for s in utf16_strings(&bytes) {
                    out.entry(normalize(&s)).or_insert_with(|| dll.clone());
                }
            }
        }
        References(out)
    }

    /// Where `rel` is named, if it is: by its path, or by its bare name
    /// when that is all that was written (`AddJsonFile("db.json")`).
    pub(crate) fn naming(&self, rel: &str) -> Option<&str> {
        let lower = rel.to_lowercase();
        let name = lower.rsplit('/').next().unwrap_or(&lower);
        self.0
            .get(&lower)
            .or_else(|| {
                self.0
                    .iter()
                    .find(|(k, _)| lower.ends_with(&format!("/{k}")))
                    .map(|(_, v)| v)
            })
            .or_else(|| self.0.get(name).filter(|_| name != "web.config"))
            .map(String::as_str)
    }
}

/// UTF-16 strings in a .NET assembly naming a settings file.
fn utf16_strings(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    // Strings in an assembly follow a length byte: they start at odd
    // offsets as often as at even ones.
    for start in 0..2.min(bytes.len()) {
        let mut cur = String::new();
        for pair in bytes[start..].as_chunks::<2>().0 {
            let c = pair[0];
            if pair[1] == 0 && (c.is_ascii_graphic() || c == b' ') {
                cur.push(c as char);
                continue;
            }
            let l = cur.to_lowercase();
            if cur.len() >= 6
                && (l.ends_with(".json") || l.ends_with(".config") || l.ends_with(".xml"))
            {
                out.push(std::mem::take(&mut cur));
            }
            cur.clear();
        }
    }
    out
}

/// Why the server's copy of `rel` (below the root) is its own settings,
/// if it is. `server` / `ours`: the two copies' text.
pub(crate) fn why_kept(rel: &str, refs: &References, server: &str, ours: &str) -> Option<String> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if let Some(by) = refs.naming(rel) {
        return Some(format!("the application loads it (named in {by})"));
    }
    if SETTINGS_NAMES.iter().any(|p| crate::matches(p, name)) {
        return Some("a settings file, by its name".into());
    }
    if let Some(p) = crate::placeholders(rel, ours).into_iter().next() {
        return Some(format!("the package's copy has placeholders ({})", p.text));
    }
    let (theirs, mine) = (crate::settings(name, server), crate::settings(name, ours));
    let own = theirs.iter().any(|(key, v)| {
        let k = key.to_lowercase().replace(['.', ':', '-', '/', '@'], "");
        SECRET_WORDS.iter().any(|w| k.contains(w))
            && !v.trim().is_empty()
            && mine.get(key) != Some(v)
    });
    own.then(|| "the server's copy holds its own connection strings or secrets".into())
}
