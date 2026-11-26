//! .NET configuration layering for `appsettings.json` and
//! `appsettings.{Environment}.json`.
//!
//! The host loads `appsettings.json`, then `appsettings.{Environment}.json`
//! on top: every key path in the later file replaces the same path (compared
//! case-insensitively) in the earlier one, and anything not mentioned falls
//! back to the base. This module computes that effective view and remembers
//! where each value came from.

use std::path::{Path, PathBuf};

use crate::{Entry, Issue, json};

/// One configuration source, in load order.
#[derive(Clone, Debug)]
pub struct Layer {
    /// Short name shown in the UI: `appsettings.json`, `Production`, ….
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effective {
    pub path: String,
    pub value: String,
    /// Index into the layers of the file that supplied the value.
    pub source: usize,
    pub line: usize,
    /// Earlier values this one replaced: `(layer index, value)`.
    pub overrides: Vec<(usize, String)>,
    /// Set in an environment file but absent from the base: often a typo
    /// (`Loging:LogLevel`), sometimes intended.
    pub only_in_override: bool,
}

/// Merge layers in order. A layer that fails to parse is reported with its
/// index.
pub fn effective(layers: &[Layer]) -> Result<Vec<Effective>, (usize, Issue)> {
    let mut out: Vec<Effective> = Vec::new();
    // Lowercased path → index in `out` (keys compare case-insensitively).
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (ix, layer) in layers.iter().enumerate() {
        let entries: Vec<Entry> = json::flatten(&layer.text).map_err(|e| (ix, e))?;
        for e in entries {
            let key = e.path.to_lowercase();
            match index.get(&key).map(|&i| &mut out[i]) {
                Some(existing) => {
                    if existing.value != e.value || existing.source != ix {
                        let old = std::mem::replace(&mut existing.value, e.value.clone());
                        if existing.source != ix {
                            existing.overrides.push((existing.source, old));
                        }
                    }
                    existing.source = ix;
                    existing.line = e.line;
                }
                None => {
                    index.insert(key, out.len());
                    out.push(Effective {
                        path: e.path,
                        value: e.value,
                        source: ix,
                        line: e.line,
                        overrides: Vec::new(),
                        only_in_override: ix > 0,
                    });
                }
            }
        }
    }
    Ok(out)
}

/// Split a layered JSON file name into `(stem, environment)`:
/// `appsettings.json` → `("appsettings", None)`,
/// `auth.Production.json` → `("auth", Some("Production"))`.
/// Any `name.json` / `name.{Env}.json` pair layers the same way, which covers
/// `appsettings`, `auth`, `ocelot`, `serilog` and custom config files. Whether
/// a dotted name really is an environment file is decided by [`siblings`],
/// which requires the base `name.json` to exist next to it.
pub fn layer_name(path: &Path) -> Option<(String, Option<String>)> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    // Byte offsets: `name.len() - 5` can fall inside a character of a
    // non-ASCII name (`تقرير.txt`), so check it is a boundary before slicing.
    let cut = name.len().checked_sub(5).filter(|&i| i > 0 && name.is_char_boundary(i))?;
    if !name[cut..].eq_ignore_ascii_case(".json") {
        return None;
    }
    let stem = &name[..cut];
    match stem.split_once('.') {
        None if !stem.is_empty() => Some((stem.to_string(), None)),
        Some((base, env)) if !base.is_empty() && !env.is_empty() && !env.contains('.') => {
            Some((base.to_string(), Some(env.to_string())))
        }
        _ => None,
    }
}

/// For a layered JSON file: the base file and every environment file next to
/// it (sorted by environment name). Returns `None` when `path` is not part of
/// a layered set (no base `name.json` beside it).
pub fn siblings(path: &Path) -> Option<(PathBuf, Vec<(String, PathBuf)>)> {
    let (stem, _) = layer_name(path)?;
    let dir = path.parent()?;
    let mut base = None;
    let mut envs = Vec::new();
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        match layer_name(&p) {
            Some((s, None)) if s.eq_ignore_ascii_case(&stem) => base = Some(p),
            Some((s, Some(env))) if s.eq_ignore_ascii_case(&stem) => envs.push((env, p)),
            _ => {}
        }
    }
    envs.sort_by_key(|(e, _)| e.to_lowercase());
    // A lone `name.json` with no environment files is not a layered set.
    if envs.is_empty() {
        return None;
    }
    Some((base?, envs))
}

#[cfg(test)]
mod tests {
    #[test]
    fn non_ascii_names_do_not_break_layering() {
        use std::path::Path;
        // The last five bytes of these cut a character in half.
        for name in ["تقرير.txt", "ملف", "日本語ファイル", "é.jsoné", "x.é"] {
            assert_eq!(super::layer_name(Path::new(name)), None, "{name}");
        }
        assert_eq!(
            super::layer_name(Path::new("إعدادات.Production.json")),
            Some(("إعدادات".to_string(), Some("Production".to_string())))
        );
        // A folder holding such a file next to a layered set.
        let dir = std::env::temp_dir().join(format!("np-layers-non-ascii-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["appsettings.json", "appsettings.Production.json", "تقرير.txt", "ملف"] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let (base, envs) = super::siblings(&dir.join("appsettings.json")).unwrap();
        assert_eq!(base, dir.join("appsettings.json"));
        assert_eq!(envs.len(), 1);
        for f in ["appsettings.json", "appsettings.Production.json", "تقرير.txt", "ملف"] {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }

    use super::*;

    fn layer(name: &str, text: &str) -> Layer {
        Layer {
            name: name.into(),
            text: text.into(),
        }
    }

    #[test]
    fn env_file_overrides_base_case_insensitively() {
        let base = r#"{ "Logging": { "LogLevel": { "Default": "Information", "Microsoft": "Warning" } },
                        "AllowedHosts": "*", "Ports": [80, 443] }"#;
        let prod = r#"{ "logging": { "loglevel": { "default": "Warning" } },
                        "Ports": [8080],
                        "Loging": { "Oops": true } }"#;
        let eff = effective(&[layer("appsettings.json", base), layer("Production", prod)]).unwrap();
        let get = |p: &str| eff.iter().find(|e| e.path.eq_ignore_ascii_case(p)).unwrap();

        let d = get("Logging:LogLevel:Default");
        assert_eq!((d.value.as_str(), d.source), ("Warning", 1));
        assert_eq!(d.overrides, vec![(0, "Information".to_string())]);
        assert!(!d.only_in_override);

        let m = get("Logging:LogLevel:Microsoft");
        assert_eq!((m.value.as_str(), m.source), ("Warning", 0));

        // Arrays merge by index, as .NET does: Ports:1 falls back to 443.
        assert_eq!(get("Ports:0").value, "8080");
        assert_eq!(get("Ports:1").value, "443");

        // A key only in the override: likely a typo.
        assert!(get("Loging:Oops").only_in_override);
    }

    #[test]
    fn layered_names() {
        let n = |p: &str| layer_name(Path::new(p));
        assert_eq!(n("/a/appsettings.json"), Some(("appsettings".into(), None)));
        assert_eq!(
            n("/a/appsettings.Production.json"),
            Some(("appsettings".into(), Some("Production".into())))
        );
        assert_eq!(
            n("/a/auth.Production.json"),
            Some(("auth".into(), Some("Production".into())))
        );
        assert_eq!(n("/a/AUTH.JSON"), Some(("AUTH".into(), None)));
        assert_eq!(n("/a/a.b.c.json"), None);
        assert_eq!(n("/a/web.config"), None);
    }

    #[test]
    fn siblings_need_a_base_file() {
        let dir = std::env::temp_dir().join(format!("np-layers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in [
            "auth.json",
            "auth.Production.json",
            "auth.Development.json",
            "my.config.json",
        ] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let (base, envs) = siblings(&dir.join("auth.Production.json")).unwrap();
        assert_eq!(base, dir.join("auth.json"));
        assert_eq!(
            envs.iter().map(|(e, _)| e.as_str()).collect::<Vec<_>>(),
            ["Development", "Production"]
        );
        // `my.config.json` has no `my.json`, so it is not a layered file.
        assert!(siblings(&dir.join("my.config.json")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
