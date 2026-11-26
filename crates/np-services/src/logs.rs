//! Where a service writes its logs, and what it said in the event log.
//!
//! Log folders come from what the program is configured with (NLog.config,
//! Serilog in appsettings*.json, `log…` keys in a config file next to it)
//! and from habit (`logs\`, `log\`, `*.log` next to the program).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::diagnose::Event;
use crate::{Service, Source, folder_of, split_command};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogFolder {
    pub folder: PathBuf,
    /// Where it was found ("NLog.config file target", "logs folder").
    pub source: String,
    /// Newest first (at most 8).
    pub files: Vec<LogFile>,
}

fn is_log_file(name: &str) -> bool {
    let n = name.to_lowercase();
    let ext = n.rsplit('.').next().unwrap_or("");
    matches!(ext, "log" | "clef") || (matches!(ext, "txt" | "json") && n.contains("log"))
}

/// Log files in `dir`, newest first.
fn files_in(dir: &Path) -> Vec<LogFile> {
    let mut out: Vec<LogFile> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && is_log_file(&e.file_name().to_string_lossy())
        })
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some(LogFile {
                path: e.path(),
                size: m.len(),
                modified: m.modified().ok(),
            })
        })
        .collect();
    out.sort_by_key(|f| std::cmp::Reverse(f.modified));
    out.truncate(8);
    out
}

/// `log_file: C:\logs\sync.log`, `logDir = "logs"`, `"LogPath": "..."` in a
/// config file next to the program: (folder, key).
pub fn log_keys(text: &str, base: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim().trim_start_matches(['-', ' ']);
        let Some((k, v)) = t.split_once([':', '=']) else {
            continue;
        };
        let key = k.trim().trim_matches(['"', '\'']).to_string();
        let lk = key.to_lowercase();
        if !(lk.contains("log")
            && (lk.contains("file")
                || lk.contains("dir")
                || lk.contains("path")
                || lk.contains("folder")
                || lk == "log"))
        {
            continue;
        }
        let v = v
            .trim()
            .trim_end_matches(',')
            .trim()
            .trim_matches(['"', '\''])
            .replace("\\\\", "\\");
        // A folder key (`log_dir`) takes any value; otherwise it must look
        // like a path (`log: true` is not one).
        let folder_key = lk.contains("dir") || lk.contains("folder") || lk.contains("path");
        let pathy = v.contains('/') || v.contains('\\') || v.to_lowercase().ends_with(".log");
        if v.is_empty()
            || !(pathy
                || (folder_key && !matches!(v.to_lowercase().as_str(), "true" | "false" | "null"))
                || v.eq_ignore_ascii_case("logs"))
        {
            continue;
        }
        let p = PathBuf::from(&v);
        let p = if v.starts_with('/') || v.starts_with('\\') || v.chars().nth(1) == Some(':') {
            p
        } else {
            base.join(&v)
        };
        // A file setting names its folder.
        let folder = if v.to_lowercase().ends_with(".log") || v.contains('{') {
            p.parent().map(Path::to_path_buf).unwrap_or(p)
        } else {
            p
        };
        out.push((folder, key));
    }
    out
}

/// The service's log folders that exist, with their newest files.
pub fn find_logs(svc: &Service) -> Vec<LogFolder> {
    let (exe, _) = split_command(&svc.command_line);
    let Some(dir) = folder_of(Path::new(&exe)) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    // NLog and Serilog, the way the IIS check reads them.
    let nlog = read("NLog.config").or_else(|| read("nlog.config"));
    let settings: Vec<(String, String)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n.to_lowercase().starts_with("appsettings") && n.to_lowercase().ends_with(".json"))
                .then(|| Some((n.clone(), std::fs::read_to_string(e.path()).ok()?)))
                .flatten()
        })
        .collect();
    let refs: Vec<(&str, &str)> = settings
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    for t in np_iis::log_targets(&dir, None, &refs, nlog.as_deref()) {
        found.push((t.folder, t.source));
    }
    // `log…` keys in its config files.
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let ext = n.rsplit('.').next().unwrap_or("").to_lowercase();
        if matches!(
            ext.as_str(),
            "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "json"
        ) && !n.ends_with(".deps.json")
            && !n.ends_with(".runtimeconfig.json")
            && !n.to_lowercase().starts_with("appsettings")
            && let Ok(text) = std::fs::read_to_string(e.path())
        {
            for (folder, key) in log_keys(&text, &dir) {
                found.push((folder, format!("{key} in {n}")));
            }
        }
    }
    // Habit.
    for name in ["logs", "log", "Logs", "Log"] {
        found.push((dir.join(name), format!("{name} folder next to the program")));
    }
    found.push((dir.clone(), "next to the program".into()));
    let mut out: Vec<LogFolder> = Vec::new();
    for (folder, source) in found {
        if !folder.is_dir() || out.iter().any(|o| same_dir(&o.folder, &folder)) {
            continue;
        }
        let files = files_in(&folder);
        // A habit folder without log files says nothing.
        if files.is_empty()
            && (source.ends_with("next to the program")
                || source.ends_with("folder next to the program"))
        {
            continue;
        }
        out.push(LogFolder {
            folder,
            source,
            files,
        });
    }
    out
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .to_lowercase()
        .trim_end_matches(['\\', '/'])
        == b.to_string_lossy()
            .to_lowercase()
            .trim_end_matches(['\\', '/'])
}

/// What the service wrote to the Application log itself (under its own
/// name, its display name or its program's name: .NET workers log as
/// their application name), and Windows' own entries about it (started,
/// stopped, start type changed, installed), over the last `days` days.
pub fn recent_events(source: &Source, svc: &Service, days: u32) -> Vec<Event> {
    if source.is_demo() || !cfg!(windows) {
        return Vec::new();
    }
    use crate::eventlog::{Query, about_any, run, within};
    let window = within(u64::from(days) * 86_400_000);
    let (exe, _) = split_command(&svc.command_line);
    let stem = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map_or("", |(a, _)| a)
        .to_string();
    let mut names: Vec<String> = vec![svc.name.clone(), svc.display_name.clone(), stem];
    names.retain(|n| !n.is_empty() && !n.contains('\'') && !n.contains('"'));
    names.dedup();
    let providers = names.iter().map(|n| format!("@Name='{n}'")).collect::<Vec<_>>().join(" or ");
    // Both logs at once, each filtered to this service in the query itself
    // (the service manager's entries by the service's name in their data),
    // so a busy server's log is not read and rendered in full.
    let mut queries = Vec::new();
    if !providers.is_empty() {
        queries.push(Query::rendered("Application", format!("*[System[Provider[{providers}] and {window}]]"), 80));
    }
    let about = about_any(&[&svc.display_name, &svc.name]);
    if let Some(about) = &about {
        queries.push(Query::rendered(
            "System",
            format!(
                "*[System[Provider[@Name='Service Control Manager'] and (EventID=7036 or EventID=7040 or EventID=7045 or EventID=7000 or EventID=7009 or EventID=7031 or EventID=7034) and {window}] and {about}]"
            ),
            80,
        ));
    }
    let mut results = run(queries).into_iter();
    let mut out = if providers.is_empty() { Vec::new() } else { results.next().unwrap_or_default() };
    if about.is_some() {
        out.extend(results.next().unwrap_or_default().into_iter().filter(|e| crate::diagnose::about_service(e, svc)));
    }
    out.sort_by(|a, b| b.date.cmp(&a.date));
    out.truncate(60);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_settings_in_config_files() {
        let base = Path::new("/svc/sync");
        let yaml = "listen: 8081\nlog_file: logs/sync.log\nlogging:\n  level: info\nLogDir = \"D:\\\\logs\\\\sync\"\n";
        let keys = log_keys(yaml, base);
        assert_eq!(keys.len(), 2, "{keys:?}");
        assert_eq!(keys[0].0, base.join("logs"));
        assert_eq!(keys[1].0, PathBuf::from("D:\\logs\\sync"));
    }

    #[test]
    fn log_folders_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let svc_dir = dir.path().join("svc");
        std::fs::create_dir_all(svc_dir.join("logs")).unwrap();
        std::fs::create_dir_all(svc_dir.join("data")).unwrap();
        std::fs::write(svc_dir.join("sync.exe"), "x").unwrap();
        std::fs::write(svc_dir.join("config.yaml"), "log_dir: data\n").unwrap();
        std::fs::write(svc_dir.join("logs").join("sync-20261125.log"), "line").unwrap();
        std::fs::write(svc_dir.join("data").join("sync.log"), "line").unwrap();
        std::fs::write(
            svc_dir.join("NLog.config"),
            r#"<nlog><targets><target name="f" xsi:type="File" fileName="${basedir}/nlogs/app.log" /></targets></nlog>"#,
        )
        .unwrap();
        let svc = Service {
            name: "sync".into(),
            display_name: "Sync".into(),
            description: String::new(),
            state: crate::State::Stopped,
            start_type: crate::StartType::Manual,
            account: String::new(),
            command_line: format!("\"{}\"", svc_dir.join("sync.exe").display()),
            pid: None,
            exit_code: 0,
            service_exit_code: 0,
        };
        let found = find_logs(&svc);
        let sources: Vec<&str> = found.iter().map(|f| f.source.as_str()).collect();
        // data (config key) and logs (habit); nlogs does not exist yet.
        assert!(
            found
                .iter()
                .any(|f| f.folder.ends_with("data") && f.source.contains("config.yaml")),
            "{sources:?}"
        );
        assert!(
            found
                .iter()
                .any(|f| f.folder.ends_with("logs") && f.files.len() == 1),
            "{sources:?}"
        );
        assert!(!found.iter().any(|f| f.folder.ends_with("nlogs")));
    }
}
