//! Why a service does not start (or keeps stopping): what Windows said
//! (exit codes, the System and Application event logs), what is wrong with
//! how it is set up (path, account, rights, runtime), and running the
//! program directly to read its own output.

use std::path::{Path, PathBuf};

use crate::{ExeKind, Service, Source, State, command, inspect_exe, split_command};

/// The Win32 errors services end with, in plain words.
pub fn meaning(code: u32) -> Option<&'static str> {
    Some(match code {
        2 => "the program file was not found: check the path (and quotes) in its command line",
        3 => "a folder in its path does not exist",
        5 => "access denied: its account may not run the program or read its folder",
        193 => "not a valid Windows program (wrong file, or 32/64-bit mismatch)",
        1053 => {
            "it did not report \"running\" within 30 s: usually a console program not written as a service, or startup that blocks or crashes"
        }
        1058 => "it is disabled",
        1067 => "the program ended unexpectedly (it crashed or exited on its own)",
        1068 => "a service it depends on did not start",
        1069 => {
            "its account could not log on (password, or the account lacks \"Log on as a service\")"
        }
        1075 => "a service it depends on does not exist",
        1077 => "it has not been started since the machine started",
        1079 => "its account differs from other services in the same process",
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Problem,
    Warning,
    Info,
    Ok,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub title: String,
    pub detail: String,
    /// A command that fixes it (shown, copied; never run by itself).
    pub fix: Option<String>,
    /// A runtime to install, and how.
    pub install: Option<np_formats::runtime::InstallHelp>,
}

fn f(level: Level, title: impl Into<String>, detail: impl Into<String>) -> Finding {
    Finding {
        level,
        title: title.into(),
        detail: detail.into(),
        fix: None,
        install: None,
    }
}

/// What this server has installed: the .NET shared runtimes and the .NET
/// Framework 4.x release.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installed {
    /// (`Microsoft.NETCore.App`, `8.0.11`).
    pub runtimes: Vec<(String, String)>,
    pub netfx_release: Option<u32>,
}

impl Installed {
    /// The runtimes under a `dotnet\shared` folder.
    pub fn read_shared(shared: &Path) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for fw in std::fs::read_dir(shared).into_iter().flatten().flatten() {
            let name = fw.file_name().to_string_lossy().into_owned();
            for v in std::fs::read_dir(fw.path()).into_iter().flatten().flatten() {
                if v.path().is_dir() {
                    out.push((name.clone(), v.file_name().to_string_lossy().into_owned()));
                }
            }
        }
        out.sort();
        out
    }
}

/// This machine's runtimes (Windows; elsewhere `None`: not checked).
pub fn installed() -> Option<Installed> {
    if !cfg!(windows) {
        return None;
    }
    let shared = PathBuf::from(std::env::var_os("ProgramFiles")?)
        .join("dotnet")
        .join("shared");
    let netfx_release = command("reg")
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full",
            "/v",
            "Release",
        ])
        .output()
        .ok()
        .and_then(|o| parse_reg_dword(&String::from_utf8_lossy(&o.stdout)));
    Some(Installed {
        runtimes: Installed::read_shared(&shared),
        netfx_release,
    })
}

/// What `source`'s server has installed: this machine's, or for the demo a
/// server with only .NET 6 and .NET Framework 4.8 (so the demo's .NET 8
/// worker shows what a missing runtime looks like).
pub fn installed_for(source: &Source) -> Option<Installed> {
    match source {
        Source::Demo(_) => Some(Installed {
            runtimes: vec![("Microsoft.NETCore.App".into(), "6.0.36".into())],
            netfx_release: Some(528_040),
        }),
        Source::Local => installed(),
    }
}

/// `    Release    REG_DWORD    0x82348` → 533320.
pub fn parse_reg_dword(text: &str) -> Option<u32> {
    let v = text
        .lines()
        .find_map(|l| l.split_once("REG_DWORD").map(|(_, v)| v.trim().to_string()))?;
    u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()
}

/// What the program needs to run and whether it is here: (what it runs on,
/// install help when missing). `None`: nothing to say (not .NET, or the
/// server's runtimes are unknown).
pub fn runtime_status(
    exe: &Path,
    kind: &ExeKind,
    installed: &Installed,
) -> Option<(String, Option<np_formats::runtime::InstallHelp>)> {
    use np_formats::runtime::{
        Host, Need, friendly, install_help, missing, netfx_help, netfx_wanted, parse_runtimeconfig,
    };
    let dir = crate::folder_of(exe)?;
    let file = exe
        .to_string_lossy()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_string();
    let stem = file
        .rsplit_once('.')
        .map_or(file.as_str(), |(a, _)| a)
        .to_string();
    match kind {
        ExeKind::DotNet { .. } => {
            let text =
                std::fs::read_to_string(dir.join(format!("{stem}.runtimeconfig.json"))).ok()?;
            match parse_runtimeconfig(&text)? {
                Need::SelfContained => {
                    Some(("Self-contained: it brings its own .NET".into(), None))
                }
                need @ Need::Frameworks { .. } => {
                    let Need::Frameworks { frameworks, .. } = &need else {
                        return None;
                    };
                    let label = frameworks
                        .iter()
                        .map(friendly)
                        .collect::<Vec<_>>()
                        .join(" + ");
                    let gone = missing(&need, &installed.runtimes);
                    Some((label, install_help(&gone, Host::OnItsOwn)))
                }
            }
        }
        ExeKind::DotNetFramework { .. } => {
            let config = std::fs::read_to_string(dir.join(format!("{file}.config"))).ok()?;
            let wanted = netfx_wanted(&config)?;
            Some((
                format!(".NET Framework {wanted}"),
                netfx_help(&wanted, installed.netfx_release),
            ))
        }
        _ => None,
    }
}

/// Everything that can be told without the event log.
pub fn check(svc: &Service) -> Vec<Finding> {
    check_with(svc, installed().as_ref())
}

/// `check`, with what this server has installed given (tests; `None`: not
/// checked).
pub fn check_with(svc: &Service, installed: Option<&Installed>) -> Vec<Finding> {
    let mut out = Vec::new();
    let (exe, _) = split_command(&svc.command_line);
    let exe = PathBuf::from(exe);

    // What Windows said when it last stopped.
    match (svc.exit_code, svc.service_exit_code) {
        (0, _) | (1077, _) => {}
        (1066, c) => out.push(f(
            Level::Problem,
            format!("It stopped with its own error code {c}"),
            "The program reported this code itself: its log or output says what it means.",
        )),
        (c, _) => out.push(f(
            Level::Problem,
            format!("Windows: error {c}"),
            meaning(c).map_or_else(
                || "See the event log entries below.".to_string(),
                str::to_string,
            ),
        )),
    }

    // The command line.
    let raw = svc.command_line.trim();
    if !raw.starts_with('"') && exe.to_string_lossy().contains(' ') {
        // What Windows tries first: the path up to the first space, + .exe.
        let first = exe
            .to_string_lossy()
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_string();
        let mut fix = f(
            Level::Problem,
            "Its path has spaces and no quotes",
            format!(
                "Windows tries the path piece by piece, {first}.exe first: it may fail, or start another program put there."
            ),
        );
        let args = split_command(raw).1;
        fix.fix = Some(if args.is_empty() {
            format!(
                "sc.exe config \"{}\" binPath= \"\\\"{}\\\"\"",
                svc.name,
                exe.display()
            )
        } else {
            format!(
                "sc.exe config \"{}\" binPath= \"\\\"{}\\\" {}\"",
                svc.name,
                exe.display(),
                args
            )
        });
        out.push(fix);
    }
    // Relative paths in its arguments: looked for in System32.
    let (_, args) = split_command(raw);
    let rel = crate::args::relative_paths(&args, &exe);
    if !rel.is_empty() {
        let mut fixed = args.clone();
        for (r, full) in &rel {
            let full = if full.contains(' ') {
                format!("\"{full}\"")
            } else {
                full.clone()
            };
            fixed = fixed.replace(r.as_str(), &full);
        }
        let mut w = f(
            Level::Warning,
            "Its arguments use relative paths",
            format!(
                "{} would be looked for in C:\\Windows\\System32 (where services start), not next to the program.",
                rel.iter()
                    .map(|(r, _)| r.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        w.fix = Some(format!(
            "sc.exe config \"{}\" binPath= \"\\\"{}\\\" {}\"",
            svc.name,
            exe.display(),
            fixed.replace('"', "\\\"")
        ));
        out.push(w);
    }
    if !exe.as_os_str().is_empty() && !exe.is_file() && !svc.is_system() {
        out.push(f(
            Level::Problem,
            "Its program is not there",
            format!("{} does not exist.", exe.display()),
        ));
    }

    // Who it runs as.
    if svc.is_local_system() && !svc.is_system() {
        let mut w = f(
            Level::Warning,
            "It runs as LocalSystem",
            "Every right on the machine: a bug or a breach in it owns the server. Its own virtual account is enough for most services (then grant it its folders).",
        );
        w.fix = Some(format!(
            "sc.exe config \"{0}\" obj= \"NT SERVICE\\{0}\"",
            svc.name
        ));
        out.push(w);
    }

    // Can it be a service at all?
    if exe.is_file() {
        let kind = inspect_exe(&exe);
        if let Some(advice) = kind.advice() {
            out.push(f(
                if kind.is_service() == Some(false) {
                    Level::Problem
                } else {
                    Level::Info
                },
                if kind.is_service() == Some(false) {
                    format!("{} program, not written as a service", kind.label())
                } else {
                    "Can't tell whether it is written as a service".to_string()
                },
                advice,
            ));
        } else {
            out.push(f(
                Level::Ok,
                format!("{} service program", kind.label()),
                "It speaks to the service manager.",
            ));
        }
        // The runtime it needs, and how to install it when it is missing.
        match installed.and_then(|inst| runtime_status(&exe, &kind, inst)) {
            Some((on, Some(help))) => {
                let mut p = f(
                    Level::Problem,
                    format!("Needs the {}, which isn't installed here", help.product),
                    format!("It is built for {on}."),
                );
                p.install = Some(help);
                out.push(p);
            }
            Some((on, None)) if on.starts_with("Self-contained") => {
                out.push(f(Level::Ok, on, "Nothing to install for it."));
            }
            Some((on, None)) => out.push(f(
                Level::Ok,
                format!("Runs on {on}: installed here"),
                "The runtime it needs is on this server.",
            )),
            None => {}
        }
        // Can its account read its folder?
        if let Some(dir) = exe.parent()
            && !svc.is_local_system()
            && let Some(false) = can_read(dir, &svc.account, &svc.name)
        {
            let mut p = f(
                Level::Problem,
                "Its account may not read its folder",
                format!(
                    "No permission on {} names {} (or a group it is in).",
                    dir.display(),
                    svc.account
                ),
            );
            p.fix = Some(format!(
                "icacls \"{}\" /grant \"{}:(OI)(CI)RX\"",
                dir.display(),
                svc.account
            ));
            out.push(p);
        }
    }

    // Its program can be changed by anyone who signs in (a folder under C:\\
    // inherits "Authenticated Users: Modify"): they could make it run their
    // code under the service's account.
    if exe.is_file()
        && let Some(dir) = crate::folder_of(&exe)
        && let Some(who) = writable_by_anyone(&dir)
    {
        let mut w = f(
            Level::Warning,
            "Anyone who signs in can change its program",
            format!(
                "{who} may write to {}: replacing the program runs their code as this service.",
                dir.display()
            ),
        );
        // Stop inheriting (keeping a copy), then remove the broad groups by
        // SID (names differ by language).
        w.fix = Some(format!(
            "icacls \"{0}\" /inheritance:d && icacls \"{0}\" /remove:g *S-1-5-11 *S-1-5-32-545 *S-1-1-0",
            dir.display()
        ));
        out.push(w);
    }
    // Working folder: services start in System32.
    if matches!(svc.state, State::Stopped) && out.iter().all(|x| x.level != Level::Problem) {
        out.push(f(
            Level::Info,
            "Services start in C:\\Windows\\System32",
            "A program that opens files by relative path (appsettings.json, logs\\) looks there. .NET's UseWindowsService() sets the content root to the program's folder; Go programs should use the folder of os.Executable().",
        ));
    }
    out.sort_by_key(|x| x.level);
    out
}

/// Which broad group (Users, Authenticated Users, Everyone) may write to
/// `dir`. Windows only.
fn writable_by_anyone(dir: &Path) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let out = command("icacls").arg(dir).output().ok()?;
    writable_by_anyone_in(&String::from_utf8_lossy(&out.stdout))
}

/// `icacls` output → the broad group with write access, if any.
pub fn writable_by_anyone_in(icacls: &str) -> Option<String> {
    const GROUPS: [&str; 3] = [
        "NT AUTHORITY\\Authenticated Users",
        "BUILTIN\\Users",
        "Everyone",
    ];
    icacls.lines().find_map(|l| {
        let g = GROUPS
            .iter()
            .find(|g| l.to_lowercase().contains(&format!("{}:", g.to_lowercase())))?;
        let rights = l.to_uppercase();
        let writes = ["(F)", "(M)", "(W)", "(WD)", "(AD)"]
            .iter()
            .any(|r| rights.contains(r))
            && !rights.contains("(DENY)");
        writes.then(|| g.rsplit('\\').next().unwrap_or(g).to_string())
    })
}

/// Does an ACL entry on `dir` let `account` read? `None`: cannot tell.
fn can_read(dir: &Path, account: &str, service: &str) -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let out = command("icacls").arg(dir).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let mut names = vec![
        account.to_lowercase(),
        format!("nt service\\{}", service.to_lowercase()),
    ];
    names.extend(
        [
            "builtin\\users",
            "everyone",
            "nt authority\\authenticated users",
        ]
        .map(String::from),
    );
    if account.to_lowercase().contains("localservice")
        || account.to_lowercase().contains("local service")
    {
        names.push("nt authority\\local service".into());
    }
    if account.to_lowercase().contains("networkservice")
        || account.to_lowercase().contains("network service")
    {
        names.push("nt authority\\network service".into());
    }
    Some(text.lines().any(|l| {
        names.iter().any(|n| l.contains(&format!("{n}:")))
            && ["(r)", "(rx)", "(m)", "(f)", "(gr", "(re"]
                .iter()
                .any(|r| l.contains(r))
            && !l.contains("(deny)")
    }))
}

/// An entry of the event log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// `2026-11-25 18:22:04 UTC`.
    pub date: String,
    pub id: u32,
    pub source: String,
    /// The message as Windows renders it.
    pub text: String,
    /// 1 critical, 2 error, 3 warning, 4 (or 0) information.
    pub level: u8,
    /// Its values (`param1` = the service's display name for the service
    /// manager's events; the program for crash reports).
    pub data: Vec<String>,
    /// The name of each value (`AppPoolID`, `ExitCode`), or `""`; same order
    /// as `data`.
    pub names: Vec<String>,
}

impl Event {
    /// The value named `name` (`<Data Name='AppPoolID'>`).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.names.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|i| self.data[i].as_str())
    }
}

/// The last day's event log entries about `svc`: the service manager's
/// (start failures, crashes, timeouts) naming it exactly, and crash reports
/// of its program.
pub fn events(source: &Source, svc: &Service) -> Vec<Event> {
    use crate::eventlog::{Query, about_any, run, within};
    if source.is_demo() || !cfg!(windows) {
        return Vec::new();
    }
    let day = within(86_400_000);
    let (exe, _) = split_command(&svc.command_line);
    let exe_name = exe.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    // The filters go into the queries, so a busy log is not read and
    // rendered in full: only the service's own entries come back.
    let mut queries = Vec::new();
    if let Some(about) = about_any(&[&svc.display_name, &svc.name]) {
        queries.push(Query::rendered(
            "System",
            format!(
                "*[System[Provider[@Name='Service Control Manager'] and (EventID=7000 or EventID=7009 or EventID=7011 or EventID=7022 or EventID=7023 or EventID=7024 or EventID=7031 or EventID=7034 or EventID=7038 or EventID=7041) and {day}] and {about}]"
            ),
            60,
        ));
    }
    if !exe_name.is_empty() {
        queries.push(Query::rendered(
            "Application",
            format!(
                "*[System[Provider[@Name='Application Error' or @Name='.NET Runtime' or @Name='Application Hang'] and (EventID=1000 or EventID=1002 or EventID=1026 or EventID=1023) and {day}]]"
            ),
            60,
        ));
    }
    let mut results = run(queries).into_iter();
    let mut out: Vec<Event> = Vec::new();
    if about_any(&[&svc.display_name, &svc.name]).is_some() {
        out.extend(results.next().unwrap_or_default().into_iter().filter(|e| about_service(e, svc)));
    }
    if !exe_name.is_empty() {
        out.extend(results.next().unwrap_or_default().into_iter().filter(|e| about_program(e, &exe_name)));
    }
    out.sort_by(|a, b| b.date.cmp(&a.date));
    out.truncate(20);
    out
}

/// A service manager event naming `svc` (by a whole value, never part of one).
pub fn about_service(e: &Event, svc: &Service) -> bool {
    e.data
        .iter()
        .any(|d| d.eq_ignore_ascii_case(&svc.display_name) || d.eq_ignore_ascii_case(&svc.name))
}

/// A crash report of the program `exe_name` (`crash.exe`).
pub fn about_program(e: &Event, exe_name: &str) -> bool {
    e.data.iter().any(|d| {
        let l = d.to_lowercase();
        l == exe_name
            || l.ends_with(&format!("\\{exe_name}"))
            || l.contains(&format!("application: {exe_name}"))
    })
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#xD;", "")
        .replace("&#xA;", "\n")
        .replace("&#13;", "")
        .replace("&#10;", "\n")
        .replace("&amp;", "&")
}

/// The text between `<tag…>` and `</tag>` from `from` on: (text, end).
fn element<'a>(s: &'a str, tag: &str, from: usize) -> Option<(&'a str, usize)> {
    let open = s[from..].find(&format!("<{tag}"))? + from;
    let after = open + 1 + tag.len();
    // `<Data>` / `<Data Name=…>`, not `<DataItem>`; `<x/>` is empty.
    let next = s[after..].chars().next()?;
    if !(next == '>' || next == ' ' || next == '/') {
        return element(s, tag, after);
    }
    let gt = s[after..].find('>')? + after;
    if s[..gt].ends_with('/') {
        return Some(("", gt + 1));
    }
    let close = s[gt..].find(&format!("</{tag}>"))? + gt;
    Some((&s[gt + 1..close], close + tag.len() + 3))
}

fn attribute(s: &str, name: &str) -> Option<String> {
    let at = s.find(&format!("{name}="))? + name.len() + 1;
    let quote = s[at..].chars().next()?;
    let rest = &s[at + 1..];
    Some(rest[..rest.find(quote)?].to_string())
}

/// `wevtutil qe … /f:RenderedXml`: `<Event>` elements one after another.
pub fn parse_events(xml: &str) -> Vec<Event> {
    xml.split("<Event ")
        .skip(1)
        .filter_map(|ev| {
            let id = element(ev, "EventID", 0)?.0.trim().parse().ok()?;
            let source = element(ev, "Provider", 0)
                .map(|_| ())
                .and_then(|_| attribute(&ev[ev.find("<Provider")?..], "Name"))
                .unwrap_or_default();
            let time = attribute(&ev[ev.find("<TimeCreated")?..], "SystemTime").unwrap_or_default();
            let date = if time.len() >= 19 {
                format!("{} {} UTC", &time[..10], &time[11..19])
            } else {
                time
            };
            let mut data = Vec::new();
            let mut names = Vec::new();
            let mut at = 0;
            while let Some((v, end)) = element(ev, "Data", at) {
                // The start tag of this value: the last `<Data` before its text.
                let tag_start = ev[..end].rfind("<Data").unwrap_or(at);
                let tag_end = ev[tag_start..].find('>').map_or(end, |i| tag_start + i);
                names.push(attribute(&ev[tag_start..tag_end], "Name").unwrap_or_default());
                data.push(unescape(v));
                at = end;
            }
            let text = element(ev, "Message", 0)
                .map(|(m, _)| unescape(m).split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_default();
            let level = element(ev, "Level", 0)
                .and_then(|(l, _)| l.trim().parse().ok())
                .unwrap_or(4);
            Some(Event {
                date,
                id,
                source,
                text,
                data,
                names,
                level,
            })
        })
        .collect()
}

/// The service's own environment variables (registry `Environment`).
pub fn environment(source: &Source, name: &str) -> Vec<(String, String)> {
    if source.is_demo() || !cfg!(windows) {
        return Vec::new();
    }
    let key = format!("HKLM\\SYSTEM\\CurrentControlSet\\Services\\{name}");
    let Ok(out) = command("reg")
        .args(["query", &key, "/v", "Environment"])
        .output()
    else {
        return Vec::new();
    };
    parse_reg_multi(&String::from_utf8_lossy(&out.stdout))
}

/// `reg query` output: `    Environment    REG_MULTI_SZ    A=1\0B=2`.
pub fn parse_reg_multi(text: &str) -> Vec<(String, String)> {
    text.lines()
        .find_map(|l| {
            l.split_once("REG_MULTI_SZ")
                .map(|(_, v)| v.trim().to_string())
        })
        .map(|v| {
            v.split("\\0")
                .filter_map(|kv| {
                    kv.split_once('=')
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Split a command line's arguments (Windows rules, simplified: quotes
/// group, backslash-quote is a quote).
pub fn split_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut chars = args.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
                any = true;
            }
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// Start the service's program directly, as the signed-in user (not its
/// account), in its own folder, with its arguments and environment: its
/// console output shows what it does. Output is piped; the caller reads
/// and stops it.
pub fn run_here(svc: &Service, env: &[(String, String)]) -> std::io::Result<std::process::Child> {
    let (exe, args) = split_command(&svc.command_line);
    let exe = PathBuf::from(exe);
    let mut cmd = command(&exe);
    cmd.args(split_args(&args))
        .current_dir(exe.parent().unwrap_or(Path::new(".")))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.spawn()
}
