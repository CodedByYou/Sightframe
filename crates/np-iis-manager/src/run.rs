//! Talking to IIS: `appcmd.exe` on Windows, or a folder of captured appcmd
//! output (the demo, and tests) anywhere.
//!
//! Every call starts a short-lived process and returns; nothing is kept
//! running and nothing polls unless the app asks.

use std::path::{Path, PathBuf};

use crate::{Action, Server};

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
            return "IIS needs administrator rights for this. Restart NotePad Pro as administrator.".into();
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
            appcmd(&["list", "apppool", "/config", "/xml"])?,
            appcmd(&["list", "site", "/xml"])?,
            appcmd(&["list", "app", "/xml"])?,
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
