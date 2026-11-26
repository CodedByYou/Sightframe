//! Windows services, the way people deploy them next to IIS: a .NET worker
//! service or a Go (or any) service exe in a folder, run by Windows.
//!
//! - **Read**: every service with its state, start type, account, command
//!   line and process (one PowerShell `Get-CimInstance Win32_Service`).
//! - **Create / change**: the exact `sc.exe`, `reg` and `icacls` commands,
//!   shown before they run. Least privilege by default: a virtual account
//!   (`NT SERVICE\<name>`, a per-service identity with no password and no
//!   rights beyond what is granted), only the privilege every process needs,
//!   read access to its folder and write access to its data folders only.
//! - **Diagnose** (`diagnose`): why it does not start.
//!
//! Windows only at run time; the model, commands and parsing are tested
//! everywhere. A demo folder (`services.json`) stands in for a server.

pub mod args;
pub mod diagnose;
pub mod eventlog;
pub mod net;
pub mod security;
mod exe;
pub mod logs;

use serde::Deserialize;
use std::path::{Path, PathBuf};

pub use exe::{ExeKind, inspect_exe};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Stopped,
    StartPending,
    StopPending,
    Paused,
    Unknown,
}

impl State {
    fn parse(s: &str) -> State {
        match s {
            "Running" => State::Running,
            "Stopped" => State::Stopped,
            "Start Pending" => State::StartPending,
            "Stop Pending" => State::StopPending,
            "Paused" => State::Paused,
            _ => State::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            State::Running => "Running",
            State::Stopped => "Stopped",
            State::StartPending => "Starting",
            State::StopPending => "Stopping",
            State::Paused => "Paused",
            State::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartType {
    Automatic,
    /// Automatic, a little after boot (`delayed-auto`).
    Delayed,
    Manual,
    Disabled,
}

impl StartType {
    pub fn label(self) -> &'static str {
        match self {
            StartType::Automatic => "Automatic",
            StartType::Delayed => "Automatic (delayed)",
            StartType::Manual => "Manual",
            StartType::Disabled => "Disabled",
        }
    }

    fn sc(self) -> &'static str {
        match self {
            StartType::Automatic => "auto",
            StartType::Delayed => "delayed-auto",
            StartType::Manual => "demand",
            StartType::Disabled => "disabled",
        }
    }
}

/// One service as Windows reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub state: State,
    pub start_type: StartType,
    /// `LocalSystem`, `NT AUTHORITY\LocalService`, `NT SERVICE\Api`, `.\svc`.
    pub account: String,
    /// The command line Windows runs (`"C:\svc\api.exe" --port 5000`).
    pub command_line: String,
    pub pid: Option<u32>,
    /// Win32 exit code of the last stop (1066 = see `service_exit_code`).
    pub exit_code: u32,
    pub service_exit_code: u32,
}

impl Service {
    /// The program part of the command line.
    pub fn exe(&self) -> PathBuf {
        PathBuf::from(split_command(&self.command_line).0)
    }

    /// Not to be started, stopped or removed from Sightframe: part of
    /// Windows, or endpoint security software.
    pub fn protected(&self) -> bool {
        self.is_system() || crate::security::is_security_service(self)
    }

    /// Written by Microsoft or part of Windows (its exe under the Windows
    /// folder): hidden unless asked for.
    pub fn is_system(&self) -> bool {
        let l = self.command_line.to_lowercase();
        l.contains("\\windows\\")
            || l.contains("%systemroot%")
            || l.contains("\\system32\\")
            || l.starts_with("system32")
    }

    /// Runs with every right on the machine.
    pub fn is_local_system(&self) -> bool {
        let a = self.account.to_lowercase();
        a.is_empty() || a == "localsystem" || a == "nt authority\\system"
    }
}

/// `"C:\Program Files\x\a.exe" --y` → (`C:\Program Files\x\a.exe`, `--y`).
/// Unquoted with spaces: Windows tries `C:\Program.exe` first, so it is
/// taken up to the first `.exe`.
pub fn split_command(cmd: &str) -> (String, String) {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return (rest[..end].to_string(), rest[end + 1..].trim().to_string());
        }
        return (rest.to_string(), String::new());
    }
    let lower = cmd.to_lowercase();
    match lower.find(".exe") {
        Some(i) => (cmd[..i + 4].to_string(), cmd[i + 4..].trim().to_string()),
        None => match cmd.split_once(' ') {
            Some((a, b)) => (a.to_string(), b.trim().to_string()),
            None => (cmd.to_string(), String::new()),
        },
    }
}

/// Where the services come from.
#[derive(Clone, Debug)]
pub enum Source {
    /// This Windows machine.
    Local,
    /// A folder with `services.json` (the shape `read` parses).
    Demo(PathBuf),
}

impl Source {
    /// Windows, else the demo folder named by `NOTEPADPRO_SERVICES_DEMO`.
    pub fn detect() -> Option<Source> {
        if let Some(d) = std::env::var_os("NOTEPADPRO_SERVICES_DEMO") {
            return Some(Source::Demo(PathBuf::from(d)));
        }
        cfg!(windows).then_some(Source::Local)
    }

    pub fn is_demo(&self) -> bool {
        matches!(self, Source::Demo(_))
    }
}

pub(crate) fn command(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Every service (one PowerShell call, ~1 s: off the UI thread).
pub fn read(source: &Source) -> Result<Vec<Service>, String> {
    let json = match source {
        // `$DEMO` in a command line: the demo folder (programs there are
        // real files, so the checks have something to look at).
        Source::Demo(dir) => {
            let text = std::fs::read_to_string(dir.join("services.json"))
                .map_err(|e| format!("services.json: {e}"))?;
            let mut list = parse_services(
                &text.replace("$DEMO", &dir.display().to_string().replace('\\', "\\\\")),
            )?;
            if !cfg!(windows) {
                let root = dir.display().to_string();
                for s in &mut list {
                    if s.command_line.contains(&root) {
                        s.command_line = s.command_line.replace('\\', "/");
                    }
                }
            }
            return Ok(list);
        }
        Source::Local => {
            let script = "Get-CimInstance Win32_Service | Select-Object Name,DisplayName,Description,State,StartMode,DelayedAutoStart,StartName,PathName,ProcessId,ExitCode,ServiceSpecificExitCode | ConvertTo-Json -Compress";
            let out = command("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .output()
                .map_err(|e| format!("Could not run PowerShell: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
    };
    parse_services(&json)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Raw {
    name: Option<String>,
    display_name: Option<String>,
    description: Option<String>,
    state: Option<String>,
    start_mode: Option<String>,
    delayed_auto_start: Option<bool>,
    start_name: Option<String>,
    path_name: Option<String>,
    process_id: Option<u32>,
    exit_code: Option<u32>,
    service_specific_exit_code: Option<u32>,
}

/// `ConvertTo-Json` output (an array, or one object when there is one).
pub fn parse_services(json: &str) -> Result<Vec<Service>, String> {
    let json = json.trim().trim_start_matches('\u{feff}');
    let raws: Vec<Raw> = if json.starts_with('[') {
        serde_json::from_str(json).map_err(|e| e.to_string())?
    } else {
        vec![serde_json::from_str(json).map_err(|e| e.to_string())?]
    };
    let mut out: Vec<Service> = raws
        .into_iter()
        .filter_map(|r| {
            let name = r.name?;
            Some(Service {
                display_name: r.display_name.unwrap_or_else(|| name.clone()),
                description: r.description.unwrap_or_default(),
                state: State::parse(r.state.as_deref().unwrap_or("")),
                start_type: match (r.start_mode.as_deref(), r.delayed_auto_start) {
                    (Some("Auto"), Some(true)) => StartType::Delayed,
                    (Some("Auto"), _) => StartType::Automatic,
                    (Some("Disabled"), _) => StartType::Disabled,
                    _ => StartType::Manual,
                },
                account: r.start_name.unwrap_or_default(),
                command_line: r.path_name.unwrap_or_default(),
                pid: r.process_id.filter(|p| *p != 0),
                exit_code: r.exit_code.unwrap_or(0),
                service_exit_code: r.service_specific_exit_code.unwrap_or(0),
                name,
            })
        })
        .collect();
    out.sort_by_key(|s| s.display_name.to_lowercase());
    Ok(out)
}

/// Who the service runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Account {
    /// `NT SERVICE\<name>`: its own identity, no password, no rights but
    /// those granted. The default.
    Virtual,
    /// `NT AUTHORITY\LocalService`: shared, minimal rights, anonymous on the
    /// network.
    LocalService,
    /// `NT AUTHORITY\NetworkService`: minimal rights, the computer's
    /// identity on the network (SQL Server with Windows login, shares).
    NetworkService,
    /// A group managed service account `DOMAIN\name$` (no password here).
    Managed(String),
}

impl Account {
    pub fn name(&self, service: &str) -> String {
        match self {
            Account::Virtual => format!("NT SERVICE\\{service}"),
            Account::LocalService => "NT AUTHORITY\\LocalService".into(),
            Account::NetworkService => "NT AUTHORITY\\NetworkService".into(),
            Account::Managed(a) => {
                if a.ends_with('$') {
                    a.clone()
                } else {
                    format!("{a}$")
                }
            }
        }
    }
}

/// A new service, as the dialog fills it in.
#[derive(Clone, Debug)]
pub struct NewService {
    /// Short name (`Contoso.Worker`): letters, digits, `.`, `-`, `_`.
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub exe: PathBuf,
    pub args: String,
    pub account: Account,
    pub start: StartType,
    /// Restart after a crash (1 min, 1 min, then 5 min; counters reset daily).
    pub restart_on_failure: bool,
    /// `NAME=value` pairs (e.g. `DOTNET_ENVIRONMENT=Production`).
    pub environment: Vec<(String, String)>,
    /// Folders it writes to (logs, data): granted Modify. Its own folder is
    /// granted Read & execute.
    pub write_folders: Vec<PathBuf>,
    /// Keep only the privilege every process needs (SeChangeNotifyPrivilege).
    pub least_privileges: bool,
}

/// A problem with a `NewService`, before anything runs.
pub fn check_new(s: &NewService, existing: &[Service]) -> Vec<String> {
    let mut out = Vec::new();
    if s.name.is_empty()
        || !s
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        out.push("The name can use letters, numbers, dots, dashes and underscores.".into());
    }
    if existing
        .iter()
        .any(|e| e.name.eq_ignore_ascii_case(&s.name))
    {
        out.push(format!(
            "A service called {} already exists: pick another name.",
            s.name
        ));
    }
    if !s.exe.is_absolute() {
        out.push("Choose the program with Browse (a full path is needed).".into());
    }
    if let Account::Managed(a) = &s.account
        && !a.contains('\\')
    {
        out.push("Write the managed account as DOMAIN\\name$.".into());
    }
    for (k, _) in &s.environment {
        if k.is_empty() || k.contains('=') {
            out.push(format!("\"{k}\" isn't a valid variable name."));
        }
    }
    out
}

/// One command to run (no shell: program and arguments), and what it does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub what: String,
    pub program: String,
    pub args: Vec<String>,
}

impl Step {
    fn new(what: impl Into<String>, program: &str, args: &[&str]) -> Step {
        Step {
            what: what.into(),
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }

    /// As it would be typed (for the review and for copying).
    pub fn display(&self) -> String {
        let q = |a: &String| {
            if a.is_empty() || a.contains(' ') || a.contains('"') {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a.clone()
            }
        };
        std::iter::once(&self.program)
            .chain(&self.args)
            .map(q)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The command line Windows will run: the program always in quotes (an
/// unquoted path with spaces makes Windows try `C:\Program.exe` first).
pub fn command_line(exe: &Path, args: &str) -> String {
    let exe = format!("\"{}\"", exe.display());
    if args.trim().is_empty() {
        exe
    } else {
        format!("{exe} {}", args.trim())
    }
}

/// The folder of a program path, by either separator (a Windows path read
/// anywhere: tests, the demo).
pub fn folder_of(exe: &Path) -> Option<PathBuf> {
    let t = exe.to_string_lossy();
    let cut = t.rfind(['\\', '/'])?;
    (cut > 0).then(|| PathBuf::from(&t[..cut]))
}

/// The commands that create `s`, in order.
pub fn create_steps(s: &NewService) -> Vec<Step> {
    let name = s.name.as_str();
    let account = s.account.name(name);
    let bin = command_line(&s.exe, &s.args);
    let mut steps = vec![Step::new(
        format!("Create the service, run as {account}"),
        "sc.exe",
        &[
            "create",
            name,
            "binPath=",
            &bin,
            "start=",
            s.start.sc(),
            "obj=",
            &account,
            "DisplayName=",
            &s.display_name,
        ],
    )];
    if !s.description.trim().is_empty() {
        steps.push(Step::new(
            "Description",
            "sc.exe",
            &["description", name, s.description.trim()],
        ));
    }
    // Its own SID, so permissions can name the service itself.
    steps.push(Step::new(
        "Give the service its own security identity",
        "sc.exe",
        &["sidtype", name, "unrestricted"],
    ));
    if s.least_privileges {
        steps.push(Step::new(
            "Keep only the privilege every program needs",
            "sc.exe",
            &["privs", name, "SeChangeNotifyPrivilege"],
        ));
    }
    if s.restart_on_failure {
        steps.push(Step::new(
            "Restart it when it crashes (1 min, 1 min, 5 min; counted per day)",
            "sc.exe",
            &[
                "failure",
                name,
                "reset=",
                "86400",
                "actions=",
                "restart/60000/restart/60000/restart/300000",
            ],
        ));
    }
    if !s.environment.is_empty() {
        let value = s
            .environment
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\\0");
        let key = format!("HKLM\\SYSTEM\\CurrentControlSet\\Services\\{name}");
        steps.push(Step::new(
            "Environment variables (only this service sees them)",
            "reg.exe",
            &[
                "add",
                &key,
                "/v",
                "Environment",
                "/t",
                "REG_MULTI_SZ",
                "/d",
                &value,
                "/f",
            ],
        ));
    }
    if let Some(dir) = folder_of(&s.exe) {
        let grant = format!("{account}:(OI)(CI)RX");
        steps.push(Step::new(
            format!("Let it read its folder {}", dir.display()),
            "icacls.exe",
            &[&dir.display().to_string(), "/grant", &grant],
        ));
    }
    for f in &s.write_folders {
        let grant = format!("{account}:(OI)(CI)M");
        steps.push(Step::new(
            format!("Let it write to {}", f.display()),
            "icacls.exe",
            &[&f.display().to_string(), "/grant", &grant],
        ));
    }
    steps
}

/// Start / stop / restart / remove.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Delete,
}

/// Run `steps` in order; stops at the first failure: (steps done, error).
pub fn run_steps(source: &Source, steps: &[Step]) -> Result<(), (usize, String)> {
    if source.is_demo() {
        return Ok(());
    }
    for (i, s) in steps.iter().enumerate() {
        let out = command(&s.program)
            .args(&s.args)
            .output()
            .map_err(|e| (i, format!("{}: {e}", s.program)))?;
        if !out.status.success() {
            let text = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return Err((i, format!("{} failed: {}", s.what, explain_sc(&text))));
        }
    }
    Ok(())
}

/// sc.exe's own messages are verbose: its `FAILED 1060:` line plus its
/// sentence, else the first non-empty line.
fn explain_sc(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(i) = lines.iter().position(|l| l.contains("FAILED")) {
        let code = lines[i]
            .split_whitespace()
            .find_map(|w| w.trim_end_matches(':').parse::<u32>().ok());
        let sentence = lines.get(i + 1).copied().unwrap_or("");
        return match code.and_then(diagnose::meaning) {
            Some(m) => format!("{sentence} ({m})"),
            None => sentence.to_string(),
        };
    }
    lines.first().copied().unwrap_or("failed").to_string()
}

/// The commands for an action (stop waits: a service can take seconds).
pub fn action_steps(name: &str, action: Action) -> Vec<Step> {
    let ps = |what: &str, cmd: String| {
        Step::new(
            what,
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &cmd],
        )
    };
    let q = name.replace('\'', "''");
    match action {
        Action::Start => vec![ps(
            "Start",
            format!("Start-Service -Name '{q}' -ErrorAction Stop"),
        )],
        Action::Stop => vec![ps(
            "Stop",
            format!("Stop-Service -Name '{q}' -ErrorAction Stop"),
        )],
        Action::Restart => vec![ps(
            "Restart",
            format!("Restart-Service -Name '{q}' -ErrorAction Stop"),
        )],
        Action::Delete => vec![
            ps(
                "Stop it first",
                format!("Stop-Service -Name '{q}' -ErrorAction SilentlyContinue"),
            ),
            Step::new("Remove the service", "sc.exe", &["delete", name]),
        ],
    }
}

#[cfg(test)]
mod tests;
