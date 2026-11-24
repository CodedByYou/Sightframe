//! Tab labels that tell same-named files apart.
//!
//! Two open `appsettings.json` files get the shortest trailing folder path that
//! distinguishes them, e.g. `appsettings.json · Prod\Api` and
//! `appsettings.json · Staging\Api`.

use std::path::{Component, Path};

/// One label per path: `(file name, distinguishing folder suffix)`. The suffix
/// is empty when the file name is already unique among `paths`.
pub fn tab_labels(paths: &[Option<&Path>]) -> Vec<(String, String)> {
    let names: Vec<String> = paths
        .iter()
        .map(|p| match p {
            Some(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
            None => String::new(),
        })
        .collect();

    let folders: Vec<Vec<String>> = paths
        .iter()
        .map(|p| match p.and_then(|p| p.parent()) {
            Some(parent) => parent
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect(),
            None => Vec::new(),
        })
        .collect();

    let mut out = Vec::with_capacity(paths.len());
    for (i, name) in names.iter().enumerate() {
        if paths[i].is_none() {
            out.push((String::new(), String::new()));
            continue;
        }
        let rivals: Vec<usize> = (0..paths.len())
            .filter(|&j| j != i && paths[j].is_some() && names[j].eq_ignore_ascii_case(name))
            .collect();
        if rivals.is_empty() {
            out.push((name.clone(), String::new()));
            continue;
        }
        let mine = &folders[i];
        // Use the fewest trailing folders that no rival shares.
        let mut depth = 1;
        while depth < mine.len() {
            let suffix = &mine[mine.len() - depth..];
            let clash = rivals.iter().any(|&j| {
                let theirs = &folders[j];
                theirs.len() >= depth && theirs[theirs.len() - depth..] == *suffix
            });
            if !clash {
                break;
            }
            depth += 1;
        }
        let depth = depth.min(mine.len());
        let suffix = mine[mine.len() - depth..].join(std::path::MAIN_SEPARATOR_STR);
        out.push((name.clone(), suffix));
    }
    out
}

/// The full path, with the home folder shortened to `~` on unix-like systems.
pub fn display_path(path: &Path) -> String {
    #[cfg(not(windows))]
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn unique_names_have_no_suffix() {
        let a = PathBuf::from("/srv/api/appsettings.json");
        let b = PathBuf::from("/srv/api/web.config");
        let labels = tab_labels(&[Some(&a), Some(&b)]);
        assert_eq!(labels[0], ("appsettings.json".into(), "".into()));
        assert_eq!(labels[1], ("web.config".into(), "".into()));
    }

    #[test]
    fn same_names_get_the_shortest_distinguishing_folders() {
        let sep = std::path::MAIN_SEPARATOR_STR;
        let a = PathBuf::from("/deploy/prod/Api/appsettings.json");
        let b = PathBuf::from("/deploy/staging/Api/appsettings.json");
        let c = PathBuf::from("/other/Web/appsettings.json");
        let labels = tab_labels(&[Some(&a), Some(&b), Some(&c), None]);
        assert_eq!(labels[0].1, format!("prod{sep}Api"));
        assert_eq!(labels[1].1, format!("staging{sep}Api"));
        assert_eq!(labels[2].1, "Web");
        assert_eq!(labels[3], (String::new(), String::new()));
    }
}
