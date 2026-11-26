//! Talking to IIS: `appcmd.exe` on Windows, or a folder of captured appcmd
//! output (the demo, and tests) anywhere.
//!
//! Every call starts a short-lived process and returns; nothing is kept
//! running and nothing polls unless the app asks.

use std::path::{Path, PathBuf};

use crate::{Action, Change, Server};

/// Where pools and sites come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The local IIS, through `%windir%\system32\inetsrv\appcmd.exe`.
    Appcmd,
    /// A folder with `pools.xml`, `sites.xml`, `apps.xml`, `vdirs.xml` and
    /// optionally `wps.xml` (the output of the matching `appcmd list … /xml`).
    /// Actions change only the in-memory state.
    Fixtures(PathBuf),
}

impl Source {
    /// The IIS on this machine (Windows with IIS installed), else the demo
    /// folder named by `NOTEPADPRO_IIS_DEMO`, else nothing.
    pub fn detect() -> Option<Source> {
        if let Some(dir) = std::env::var_os("NOTEPADPRO_IIS_DEMO") {
            return Some(Source::Fixtures(PathBuf::from(dir)));
        }
        appcmd_path().filter(|p| p.is_file()).map(|_| Source::Appcmd)
    }

    pub fn is_demo(&self) -> bool {
        matches!(self, Source::Fixtures(_))
    }
}

/// Whether IIS's WebDAV Publishing feature is installed here; `None`
/// without IIS on this machine. Read once.
///
/// IIS's own list of modules (`applicationHost.config`, readable as
/// administrator) says it as soon as the feature is added or removed; the
/// module's file (`inetsrv\webdav.dll`), the fallback, stays on disk after
/// an uninstall until the server restarts.
pub fn webdav_installed() -> Option<bool> {
    static ANSWER: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ANSWER.get_or_init(|| {
        let appcmd = appcmd_path().filter(|p| p.is_file())?;
        let inetsrv = appcmd.parent()?;
        match std::fs::read_to_string(inetsrv.join("config").join("applicationHost.config")) {
            Ok(config) => Some(webdav_registered(&config)),
            Err(_) => Some(inetsrv.join("webdav.dll").is_file()),
        }
    })
}

/// What this IIS server has, for checking a web.config against it
/// (modules, ARR's proxy switch, .NET runtimes, .NET Framework). `None`
/// without IIS on this machine. Read once per run.
pub fn server_facts() -> Option<&'static np_formats::webconfig::ServerFacts> {
    static FACTS: std::sync::OnceLock<Option<np_formats::webconfig::ServerFacts>> = std::sync::OnceLock::new();
    FACTS
        .get_or_init(|| {
            let appcmd = appcmd_path().filter(|p| p.is_file())?;
            let inetsrv = appcmd.parent()?;
            // Readable as administrator only; without it, no module guesses.
            let config = std::fs::read_to_string(inetsrv.join("config").join("applicationHost.config")).ok();
            Some(np_formats::webconfig::ServerFacts {
                modules: config.as_deref().map(global_modules),
                proxy_enabled: config.as_deref().map(proxy_enabled),
                runtimes: dotnet_runtimes(),
                netfx_release: netfx_release(),
            })
        })
        .as_ref()
}

/// The names in `<globalModules>` of applicationHost.config.
pub fn global_modules(application_host_config: &str) -> Vec<String> {
    let Some(start) = application_host_config.find("<globalModules") else {
        return Vec::new();
    };
    let rest = &application_host_config[start..];
    let block = &rest[..rest.find("</globalModules>").unwrap_or(rest.len())];
    block
        .split("<add ")
        .skip(1)
        .filter_map(|a| {
            let at = a.find("name=\"")? + 6;
            Some(a[at..at + a[at..].find('"')?].to_string())
        })
        .collect()
}

/// Is Application Request Routing's proxy on (`<proxy enabled="true">`)?
pub fn proxy_enabled(application_host_config: &str) -> bool {
    application_host_config
        .split("<proxy")
        .skip(1)
        .filter(|t| t.starts_with(' ') || t.starts_with('>') || t.starts_with('/'))
        .any(|t| t[..t.find('>').unwrap_or(t.len())].contains("enabled=\"true\""))
}

/// Installed .NET runtimes, from `%ProgramFiles%\dotnet\shared\<name>\<version>`.
fn dotnet_runtimes() -> Option<Vec<(String, String)>> {
    let root = std::env::var_os("ProgramFiles")?;
    let shared = Path::new(&root).join("dotnet").join("shared");
    let mut out = Vec::new();
    for fw in std::fs::read_dir(&shared).into_iter().flatten().flatten() {
        let name = fw.file_name().to_string_lossy().into_owned();
        for v in std::fs::read_dir(fw.path()).into_iter().flatten().flatten() {
            if v.path().is_dir() {
                out.push((name.clone(), v.file_name().to_string_lossy().into_owned()));
            }
        }
    }
    Some(out)
}

/// .NET Framework 4.x: `Release` under `HKLM\SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full`.
fn netfx_release() -> Option<u32> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let (key, value) = (wide(r"SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full"), wide("Release"));
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: NUL-terminated strings; a u32 buffer of the size passed.
        let err = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut data).cast(),
                &mut size,
            )
        };
        (err == 0).then_some(data)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Is the WebDAV module among IIS's global modules?
pub fn webdav_registered(application_host_config: &str) -> bool {
    let Some(start) = application_host_config.find("<globalModules") else {
        return false;
    };
    let rest = &application_host_config[start..];
    let end = rest.find("</globalModules>").unwrap_or(rest.len());
    rest[..end].contains("\"WebDAVModule\"")
}

/// `%windir%\system32\inetsrv\appcmd.exe` (Windows only).
pub fn appcmd_path() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let windir = std::env::var_os("windir").or_else(|| std::env::var_os("SystemRoot"))?;
    Some(Path::new(&windir).join("system32").join("inetsrv").join("appcmd.exe"))
}

/// Run appcmd with `args`; its output, or the message of its `ERROR ( … )`.
fn appcmd(args: &[&str]) -> Result<String, String> {
    let exe = appcmd_path().ok_or("IIS is not installed on this machine.")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A windowed app starting a console program: no console window flashing.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("Could not run appcmd: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(text)
    } else {
        Err(error_message(&text, &String::from_utf8_lossy(&out.stderr)))
    }
}

/// appcmd reports failures as `ERROR ( message:Cannot find APPPOOL object with identifier "X". )`.
pub fn error_message(stdout: &str, stderr: &str) -> String {
    let all = format!("{stdout}\n{stderr}");
    if let Some(start) = all.find("message:") {
        let rest = &all[start + "message:".len()..];
        let end = rest.rfind(')').unwrap_or(rest.len());
        let msg = rest[..end].trim().trim_end_matches('.').trim();
        if msg.contains("insufficient permissions") || msg.contains("Access is denied") {
            return "IIS needs administrator rights for this. Restart Sightframe as administrator.".into();
        }
        return format!("{msg}.");
    }
    let msg = all.trim();
    if msg.is_empty() { "appcmd failed.".into() } else { msg.to_string() }
}

fn read(dir: &Path, name: &str) -> Result<String, String> {
    std::fs::read_to_string(dir.join(name)).map_err(|e| format!("{}: {e}", dir.join(name).display()))
}

/// Read every pool, site and application.
pub fn load(source: &Source) -> Result<Server, String> {
    let (pools, sites, apps, vdirs, wps) = match source {
        Source::Appcmd => (
            appcmd(&["list", "apppool", "/config:*", "/xml"])?,
            appcmd(&["list", "site", "/xml"])?,
            appcmd(&["list", "app", "/config:*", "/xml"])?,
            appcmd(&["list", "vdir", "/xml"])?,
            appcmd(&["list", "wp", "/xml"]).ok(),
        ),
        Source::Fixtures(dir) => (
            read(dir, "pools.xml")?,
            read(dir, "sites.xml")?,
            read(dir, "apps.xml")?,
            read(dir, "vdirs.xml")?,
            read(dir, "wps.xml").ok(),
        ),
    };
    Server::from_xml(&pools, &sites, &apps, &vdirs, wps.as_deref()).map_err(|e| e.to_string())
}

/// Bring states and worker processes up to date (cheap: three small lists).
pub fn refresh(source: &Source, server: &mut Server) -> Result<(), String> {
    match source {
        Source::Appcmd => {
            let pools = appcmd(&["list", "apppool", "/xml"])?;
            let sites = appcmd(&["list", "site", "/xml"])?;
            let wps = appcmd(&["list", "wp", "/xml"]).ok();
            server.update_states(&pools, &sites, wps.as_deref()).map_err(|e| e.to_string())
        }
        // The demo's state lives in memory.
        Source::Fixtures(_) => Ok(()),
    }
}

/// Start, stop or recycle; on success the server's state is updated too.
pub fn perform(source: &Source, server: &mut Server, action: Action, name: &str) -> Result<(), String> {
    if let Source::Appcmd = source {
        let args = action.appcmd_args(name);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        appcmd(&args)?;
    }
    action.apply(server, name);
    Ok(())
}

/// Start, stop or recycle on IIS only (a worker thread that holds no copy of
/// the server); the demo does nothing.
pub fn run_action(source: &Source, action: Action, name: &str) -> Result<(), String> {
    if let Source::Appcmd = source {
        let args = action.appcmd_args(name);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        appcmd(&args)?;
    }
    Ok(())
}

/// What `apply` got done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The IIS configuration backup taken first (`appcmd restore backup <name>`
    /// puts everything back as it was).
    pub backup: Option<String>,
    /// Changes completed, in order.
    pub done: usize,
}

/// Apply `changes` in order. On a real IIS: first a configuration backup,
/// then each change's commands; it stops at the first command that fails
/// (the error says which changes were done). `server` gets every completed
/// change; read IIS again afterwards for what it really holds now.
pub fn apply(source: &Source, server: &mut Server, changes: &[Change]) -> Result<Applied, (Applied, String)> {
    let mut applied = Applied::default();
    if let Source::Appcmd = source {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = format!("NotePadPro-{stamp}");
        appcmd(&["add", "backup", &name])
            .map_err(|e| (applied.clone(), format!("Nothing was changed: the IIS backup failed ({e})")))?;
        applied.backup = Some(name);
    }
    for change in changes {
        if let Source::Appcmd = source {
            for args in change.commands() {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if let Err(e) = appcmd(&args) {
                    return Err((applied, e));
                }
            }
        }
        change.apply(server);
        applied.done += 1;
    }
    Ok(applied)
}

/// Whether this process can change IIS (an elevated administrator).
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        // SAFETY: no arguments; returns a BOOL.
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Start this program again elevated (the UAC prompt), with `args`. The caller
/// quits on success.
pub fn relaunch_elevated(args: &[PathBuf]) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let params: String = args
            .iter()
            .map(|a| format!("\"{}\"", a.display()))
            .collect::<Vec<_>>()
            .join(" ");
        let (verb, file, params) = (
            wide(std::ffi::OsStr::new("runas")),
            wide(exe.as_os_str()),
            wide(std::ffi::OsStr::new(&params)),
        );
        // SAFETY: NUL-terminated wide strings; no window handle or directory.
        let r = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params.as_ptr(),
                std::ptr::null(),
                1, // SW_SHOWNORMAL
            )
        };
        // Values above 32 mean success; the user may also have said no.
        if r as usize > 32 { Ok(()) } else { Err("Not restarted (the administrator prompt was declined).".into()) }
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err("Only on Windows.".into())
    }
}
