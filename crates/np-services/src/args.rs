//! What a service program is usually started with, by kind, and what it
//! says it takes (`-h`). One rule above all: a service starts in
//! C:\Windows\System32, so a relative path in its arguments (`-config
//! sync.yaml`) points there, not next to the program.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::diagnose::split_args;
use crate::{ExeKind, command, folder_of};

/// A suggested argument (or environment variable) and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hint {
    pub text: String,
    pub why: String,
}

fn hint(text: impl Into<String>, why: impl Into<String>) -> Hint {
    Hint {
        text: text.into(),
        why: why.into(),
    }
}

/// What a program of this kind is usually started with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suggestions {
    /// One line on arguments for this kind ("usually none: …").
    pub summary: String,
    pub args: Vec<Hint>,
    /// `NAME=value` defaults (filled in when the field is empty).
    pub env: Vec<Hint>,
    /// Whether "read its options" (`-h` / `--help`) makes sense.
    pub can_ask: bool,
}

/// Configuration files next to the program (not .NET's own build files).
fn config_files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let ext = n.rsplit('.').next().unwrap_or("");
            matches!(
                ext,
                "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "hcl" | "json"
            ) && !n.ends_with(".deps.json")
                && !n.ends_with(".runtimeconfig.json")
                && !n.starts_with("appsettings")
        })
        .collect();
    out.sort();
    out.truncate(3);
    out
}

fn quoted(p: &Path) -> String {
    let s = p.display().to_string();
    if s.contains(' ') {
        format!("\"{s}\"")
    } else {
        s
    }
}

pub fn suggest(exe: &Path, kind: &ExeKind) -> Suggestions {
    let dir = folder_of(exe).unwrap_or_default();
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match kind {
        ExeKind::DotNet { hosting, .. } => {
            let deps =
                std::fs::read_to_string(dir.join(format!("{stem}.deps.json"))).unwrap_or_default();
            let web = deps.contains("Microsoft.AspNetCore");
            let mut env = vec![hint(
                "DOTNET_ENVIRONMENT=Production",
                "Which appsettings.{Environment}.json it loads. Without it .NET assumes Production, but saying so avoids surprises.",
            )];
            if web {
                env.push(hint(
                    "ASPNETCORE_URLS=http://localhost:5000",
                    "A web app: the address and port it listens on.",
                ));
            }
            let mut args = vec![hint(
                "--environment Production",
                "The same as DOTNET_ENVIRONMENT, as an argument (one of the two is enough).",
            )];
            if !hosting {
                args.push(hint(
                    format!("--contentRoot {}", quoted(&dir)),
                    "Where it finds appsettings.json. UseWindowsService() sets this by itself; without it the folder is System32.",
                ));
            }
            args.push(hint(
                "--Logging:LogLevel:Default=Warning",
                "Any setting can be given as --Section:Key=value (overrides appsettings.json).",
            ));
            Suggestions {
                summary: "Usually none: .NET reads appsettings.json.".into(),
                args,
                env,
                can_ask: false,
            }
        }
        ExeKind::DotNetFramework { .. } => Suggestions {
            summary: format!("Usually none: it reads {stem}.exe.config."),
            ..Default::default()
        },
        ExeKind::Go { .. } | ExeKind::Other => {
            let dash = if matches!(kind, ExeKind::Go { .. }) {
                "-"
            } else {
                "--"
            };
            let args = config_files(&dir)
                .into_iter()
                .map(|f| {
                    hint(
                        format!("{dash}config {}", quoted(&f)),
                        format!(
                            "{} is next to the program. Always pass a full path: a service starts in System32, where a bare file name is looked for.",
                            f.file_name().unwrap_or_default().to_string_lossy()
                        ),
                    )
                })
                .collect();
            Suggestions {
                summary: "Depends on the program.".into(),
                args,
                env: Vec::new(),
                can_ask: true,
            }
        }
    }
}

/// An option a program lists in its help.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Option_ {
    /// `-config`, `--port`.
    pub flag: String,
    /// `string`, `int`, `<path>` (empty for a switch).
    pub value: String,
    pub help: String,
}

/// Run `exe -h` (Go) or `exe --help` for at most 3 s, in its own folder,
/// and return what it printed. It is the program itself that runs: only on
/// request.
pub fn ask_options(exe: &Path, kind: &ExeKind) -> Result<String, String> {
    let flag = if matches!(kind, ExeKind::Go { .. }) {
        "-h"
    } else {
        "--help"
    };
    let mut child = command(exe)
        .arg(flag)
        .current_dir(folder_of(exe).unwrap_or_else(|| PathBuf::from(".")))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start it: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > Duration::from_secs(3) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "It did not answer {flag} within 3 s (it may have started working instead): stopped."
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text.truncate(8000);
    Ok(text)
}

/// Options in help text: Go's `flag` layout (`  -config string` then an
/// indented line) and the common `-x, --name <value>  help` layout.
pub fn parse_options(help: &str) -> Vec<Option_> {
    let mut out: Vec<Option_> = Vec::new();
    let lines: Vec<&str> = help.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if !t.starts_with('-') || t.starts_with("---") {
            continue;
        }
        // The long form when both are given ("-p, --port <n>").
        let mut words = t.split_whitespace().peekable();
        let mut flag = words.next().unwrap_or("").trim_end_matches(',').to_string();
        if let Some(next) = words.peek()
            && next.starts_with("--")
        {
            flag = words.next().unwrap_or("").trim_end_matches(',').to_string();
        }
        let flag = flag.split('=').next().unwrap_or("").to_string();
        if flag.len() < 2 || flag == "-h" || flag == "--help" || flag == "-help" {
            continue;
        }
        let rest: Vec<&str> = words.collect();
        // A value placeholder, then the help (same line, or the next,
        // indented: Go's layout).
        let placeholder = |v: &str| v.starts_with('<') || v.chars().all(|c| c.is_ascii_lowercase());
        let (value, mut help_text) = match rest.as_slice() {
            // Go: `-config string` (the help is on the next line).
            [v] if placeholder(v) => (v.trim_matches(['<', '>']).to_string(), String::new()),
            // `--port <n>  Port to listen on`.
            [v, more @ ..] if v.starts_with('<') => {
                (v.trim_matches(['<', '>']).to_string(), more.join(" "))
            }
            words => (String::new(), words.join(" ")),
        };
        if help_text.is_empty()
            && let Some(next) = lines.get(i + 1)
            && !next.trim_start().starts_with('-')
        {
            help_text = next.trim().to_string();
        }
        if !out.iter().any(|o| o.flag == flag) {
            out.push(Option_ {
                flag,
                value,
                help: help_text,
            });
        }
    }
    out
}

/// Arguments that look like files relative to the program's folder: as a
/// service they would be looked for in System32. (argument, full path).
pub fn relative_paths(args: &str, exe: &Path) -> Vec<(String, String)> {
    let Some(dir) = folder_of(exe) else {
        return Vec::new();
    };
    split_args(args)
        .into_iter()
        .filter_map(|a| {
            // `--config=sync.yaml` too.
            let v = a
                .rsplit_once('=')
                .map_or(a.as_str(), |(_, v)| v)
                .to_string();
            let looks_like_path =
                !v.starts_with('-') && (v.contains('.') || v.contains('\\') || v.contains('/'));
            let absolute =
                v.starts_with('\\') || v.starts_with('/') || v.chars().nth(1) == Some(':');
            (looks_like_path && !absolute && dir.join(&v).exists())
                .then(|| (v.clone(), dir.join(&v).display().to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn go_help_is_read() {
        let help = "Usage of sync.exe:\n  -config string\n    \tpath to the config file (default \"sync.yaml\")\n  -port int\n    \tport to listen on (default 8081)\n  -v\tverbose logging\n";
        let o = parse_options(help);
        assert_eq!(o.len(), 3, "{o:#?}");
        assert_eq!(
            o[0],
            Option_ {
                flag: "-config".into(),
                value: "string".into(),
                help: "path to the config file (default \"sync.yaml\")".into()
            }
        );
        assert_eq!(o[2].flag, "-v");
        assert_eq!(o[2].help, "verbose logging");
        let other = "Options:\n  -p, --port <n>     Port to listen on\n  --data-dir <path>  Where data goes\n  -h, --help         Show help\n";
        let o = parse_options(other);
        assert_eq!(
            o.iter().map(|x| x.flag.as_str()).collect::<Vec<_>>(),
            vec!["--port", "--data-dir"]
        );
        assert_eq!(o[0].value, "n");
        assert_eq!(o[0].help, "Port to listen on");
    }

    #[test]
    fn relative_paths_are_caught() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sync.yaml"), "a: 1").unwrap();
        let exe = dir.path().join("sync.exe");
        let found = relative_paths("-config sync.yaml --other=sync.yaml -v", &exe);
        assert_eq!(found.len(), 2);
        assert!(found[0].1.ends_with("sync.yaml") && found[0].1.len() > "sync.yaml".len());
        let full = dir.path().join("sync.yaml").display().to_string();
        assert!(relative_paths(&format!("-config {full}"), &exe).is_empty());
    }

    #[test]
    fn suggestions_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sync.yaml"), "a: 1").unwrap();
        let exe = dir.path().join("sync.exe");
        let go = suggest(&exe, &ExeKind::Go { svc: true });
        assert!(go.can_ask);
        assert!(go.args[0].text.starts_with("-config ") && go.args[0].text.contains("sync.yaml"));
        let net = suggest(
            &exe,
            &ExeKind::DotNet {
                hosting: true,
                runtime: None,
            },
        );
        assert_eq!(net.env[0].text, "DOTNET_ENVIRONMENT=Production");
        assert!(!net.args.iter().any(|a| a.text.starts_with("--contentRoot")));
        let net_plain = suggest(
            &exe,
            &ExeKind::DotNet {
                hosting: false,
                runtime: None,
            },
        );
        assert!(
            net_plain
                .args
                .iter()
                .any(|a| a.text.starts_with("--contentRoot"))
        );
    }
}
