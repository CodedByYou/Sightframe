//! IIS deployment checks for a site folder.
//!
//! "The app won't start and there are no logs" is usually one of two things:
//! the logs folder does not exist, or the app pool identity cannot write to
//! it. This crate works out:
//!
//! 1. which folders the app logs to ([`log_targets`]), from `web.config`
//!    (`aspNetCore/@stdoutLogFile`), `appsettings*.json` (Serilog file sinks)
//!    and `NLog.config` (`fileName`),
//! 2. which Windows account the site runs as ([`app_pool_for_site`]), from
//!    `applicationHost.config`,
//! 3. whether that account can write there ([`parse_icacls`] +
//!    [`write_access`]), from the output of Windows' built-in `icacls`,
//! 4. the exact commands that fix it ([`fix_commands`]).
//!
//! Steps 1, 2 and 4 are pure text processing and work on any OS. Step 3 needs
//! the folder's NTFS ACL, so [`run_icacls`] only works on Windows.

use std::path::{Path, PathBuf};

use np_formats::{json, xml};

/// Where IIS keeps its server configuration.
pub const APPLICATION_HOST_CONFIG: &str =
    r"C:\Windows\System32\inetsrv\config\applicationHost.config";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogTarget {
    /// Folder that must exist and be writable.
    pub folder: PathBuf,
    /// Where we learned about it, e.g. `web.config aspNetCore/@stdoutLogFile`.
    pub source: String,
    /// False when the setting exists but logging is switched off.
    pub enabled: bool,
}

/// Resolve a path from a config file against the site root. Handles `.\x`,
/// `~/x`, `${basedir}/x` and absolute Windows or Unix paths.
pub fn resolve(site_root: &Path, raw: &str) -> PathBuf {
    let raw = raw
        .trim()
        .replace("${basedir}", ".")
        .replace("${baseDir}", ".")
        .replace("%BASEDIR%", ".");
    let raw = raw.strip_prefix('~').unwrap_or(&raw).to_string();
    let is_windows_abs = raw.len() > 2 && raw.as_bytes()[1] == b':';
    let is_unc = raw.starts_with("\\\\");
    let is_unix_abs = !cfg!(windows) && raw.starts_with('/');
    if is_windows_abs || is_unc || is_unix_abs {
        return PathBuf::from(raw);
    }
    let mut out = site_root.to_path_buf();
    for part in raw.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            p => out.push(p),
        }
    }
    out
}

/// Log folders configured for the site rooted at `site_root`. Pass whatever
/// config texts you have; missing ones are skipped.
pub fn log_targets(
    site_root: &Path,
    web_config: Option<&str>,
    appsettings: &[(&str, &str)],
    nlog_config: Option<&str>,
) -> Vec<LogTarget> {
    let mut out: Vec<LogTarget> = Vec::new();
    let mut push = |t: LogTarget| {
        if !out.iter().any(|o| o.folder == t.folder) {
            out.push(t);
        }
    };

    if let Some(entries) = web_config.and_then(|t| xml::flatten(t).ok()) {
        let find = |suffix: &str| {
            entries
                .iter()
                .find(|e| e.path.ends_with(suffix))
                .map(|e| e.value.clone())
        };
        if let Some(file) = find("aspNetCore/@stdoutLogFile") {
            let enabled = find("aspNetCore/@stdoutLogEnabled")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"));
            let full = resolve(site_root, &file);
            // stdoutLogFile is a file-name prefix: `.\logs\stdout` → `.\logs`.
            let folder = full.parent().map(Path::to_path_buf).unwrap_or(full);
            push(LogTarget {
                folder,
                source: "web.config aspNetCore/@stdoutLogFile".into(),
                enabled,
            });
        }
    }

    for (name, text) in appsettings {
        let Ok(entries) = json::flatten(text) else {
            continue;
        };
        for e in &entries {
            let lower = e.path.to_ascii_lowercase();
            let is_file_sink_path = lower.starts_with("serilog:") && lower.ends_with(":args:path");
            let is_file_logger =
                lower.starts_with("logging:file:path") || lower == "logging:file:path";
            if (is_file_sink_path || is_file_logger) && !e.value.is_empty() {
                let full = resolve(site_root, &e.value);
                let folder = full.parent().map(Path::to_path_buf).unwrap_or(full);
                push(LogTarget {
                    folder,
                    source: format!("{name} {}", e.path),
                    enabled: true,
                });
            }
        }
    }

    if let Some(entries) = nlog_config.and_then(|t| xml::flatten(t).ok()) {
        for e in entries.iter().filter(|e| e.path.ends_with("/@fileName")) {
            // Drop layout renderers in the file name part: logs/${shortdate}.log
            let full = resolve(site_root, &e.value);
            let mut folder = full.parent().map(Path::to_path_buf).unwrap_or(full);
            while folder.to_string_lossy().contains("${") {
                if !folder.pop() {
                    break;
                }
            }
            push(LogTarget {
                folder,
                source: format!("NLog.config {}", e.path),
                enabled: true,
            });
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPool {
    pub name: String,
    /// `ApplicationPoolIdentity`, `NetworkService`, `LocalSystem`,
    /// `LocalService` or `SpecificUser`.
    pub identity_type: String,
    pub user_name: Option<String>,
    /// Site and application that matched, e.g. `Default Web Site/api`.
    pub site: String,
}

impl AppPool {
    /// The Windows account the worker process runs as.
    pub fn account(&self) -> String {
        match self.identity_type.as_str() {
            "NetworkService" => r"NT AUTHORITY\NETWORK SERVICE".into(),
            "LocalSystem" => r"NT AUTHORITY\SYSTEM".into(),
            "LocalService" => r"NT AUTHORITY\LOCAL SERVICE".into(),
            "SpecificUser" => self.user_name.clone().unwrap_or_default(),
            _ => format!(r"IIS AppPool\{}", self.name),
        }
    }
}

fn norm_win(p: &str) -> String {
    let mut s = p.trim().replace('/', "\\").to_ascii_lowercase();
    for (var, val) in [("%systemdrive%", "c:"), ("%windir%", "c:\\windows")] {
        s = s.replace(var, val);
    }
    while s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Find the app pool serving `site_root` in an `applicationHost.config`.
pub fn app_pool_for_site(application_host: &str, site_root: &Path) -> Option<AppPool> {
    let entries = xml::flatten(application_host).ok()?;
    let target = norm_win(&site_root.to_string_lossy());
    let get = |path: &str| {
        entries
            .iter()
            .find(|e| e.path == path)
            .map(|e| e.value.clone())
    };

    let default_pool = get(
        "configuration/system.applicationHost/applicationPools/applicationPoolDefaults/@name",
    )
    .or_else(|| {
        get("configuration/system.applicationHost/sites/applicationDefaults/@applicationPool")
    })
    .unwrap_or_else(|| "DefaultAppPool".into());

    // Find the virtualDirectory whose physicalPath is the site root.
    let vdir = entries.iter().find(|e| {
        e.path.contains("/sites/site[")
            && e.path.ends_with("/@physicalPath")
            && norm_win(&e.value) == target
    })?;
    // ".../site[@name=X]/application[@path=/api]/virtualDirectory[@path=/]/@physicalPath"
    let app_prefix = vdir.path.split("/virtualDirectory").next()?.to_string();
    let site_name = app_prefix
        .split("site[@name=")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .unwrap_or("")
        .to_string();
    let app_path = app_prefix
        .rsplit("application[@path=")
        .next()
        .and_then(|s| s.split(']').next())
        .unwrap_or("/")
        .to_string();
    let pool = get(&format!("{app_prefix}/@applicationPool")).unwrap_or(default_pool);

    let pool_prefix =
        format!("configuration/system.applicationHost/applicationPools/add[@name={pool}]");
    let identity_type = get(&format!("{pool_prefix}/processModel/@identityType"))
        .or_else(|| get("configuration/system.applicationHost/applicationPools/applicationPoolDefaults/processModel/@identityType"))
        .unwrap_or_else(|| "ApplicationPoolIdentity".into());
    let user_name = get(&format!("{pool_prefix}/processModel/@userName"));
    Some(AppPool {
        name: pool,
        identity_type,
        user_name,
        site: format!(
            "{site_name}{}",
            if app_path == "/" {
                String::new()
            } else {
                app_path
            }
        ),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ace {
    pub principal: String,
    /// Raw flags, e.g. `(I)(OI)(CI)(M)`.
    pub flags: String,
    pub deny: bool,
    pub inherited: bool,
    pub can_write: bool,
}

/// Principal prefixes used to find where the first ACE starts when the folder
/// echo on the first line cannot be stripped exactly.
const PRINCIPAL_PREFIXES: [&str; 9] = [
    "NT AUTHORITY\\",
    "BUILTIN\\",
    "IIS AppPool\\",
    "IIS APPPOOL\\",
    "NT SERVICE\\",
    "APPLICATION PACKAGE AUTHORITY\\",
    "CREATOR OWNER",
    "Everyone",
    "Authenticated Users",
];

/// Parse `icacls <folder>` output (English Windows). The first line repeats
/// the folder path before the first ACE, so `folder` is needed to split it.
pub fn parse_icacls(output: &str, folder: &Path) -> Vec<Ace> {
    let folder_text = folder.display().to_string();
    let mut out = Vec::new();
    let mut first = true;
    for line in output.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() || line.starts_with("Successfully processed") {
            continue;
        }
        let Some(colon) = line.find(":(") else {
            continue;
        };
        let head = &line[..colon];
        let principal = if first {
            first = false;
            first_line_principal(head, &folder_text)
        } else {
            head.trim().to_string()
        };
        let flags = line[colon + 1..].trim().to_string();
        let deny = flags.contains("(DENY)");
        let inherited = flags.contains("(I)");
        let rights: Vec<&str> = flags
            .split(['(', ')', ','])
            .filter(|s| !s.is_empty())
            .collect();
        let can_write = rights
            .iter()
            .any(|r| matches!(*r, "F" | "M" | "W" | "WD" | "AD" | "GA" | "GW"));
        out.push(Ace {
            principal,
            flags,
            deny,
            inherited,
            can_write,
        });
    }
    out
}

fn first_line_principal(head: &str, folder: &str) -> String {
    // Exact folder echo (case-insensitive, as NTFS is).
    if head.len() >= folder.len()
        && head.is_char_boundary(folder.len())
        && head[..folder.len()].eq_ignore_ascii_case(folder)
    {
        return head[folder.len()..].trim().to_string();
    }
    // A well-known principal prefix.
    if let Some(i) = PRINCIPAL_PREFIXES.iter().filter_map(|p| head.find(p)).min() {
        return head[i..].trim().to_string();
    }
    match head.rfind(' ') {
        Some(i) => head[i..].trim().to_string(),
        None => head.trim().to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Granted via the listed ACE's principal.
    Writable {
        via: String,
    },
    /// An explicit deny blocks it.
    Denied {
        via: String,
    },
    NotWritable,
}

/// Whether `account` can write, directly or through the groups an IIS worker
/// process belongs to.
pub fn write_access(aces: &[Ace], account: &str) -> Verdict {
    let account_l = account.to_ascii_lowercase();
    let applies = |p: &str| {
        let p = p.to_ascii_lowercase();
        p == account_l
            || p.ends_with(&format!(
                "\\{}",
                account_l.rsplit('\\').next().unwrap_or("")
            )) && account_l.starts_with("iis apppool\\")
                && p.starts_with("iis apppool\\")
            || matches!(
                p.as_str(),
                "builtin\\iis_iusrs"
                    | "iis_iusrs"
                    | "builtin\\users"
                    | "users"
                    | "everyone"
                    | "nt authority\\authenticated users"
            )
    };
    if let Some(d) = aces
        .iter()
        .find(|a| a.deny && a.can_write && applies(&a.principal))
    {
        return Verdict::Denied {
            via: d.principal.clone(),
        };
    }
    match aces
        .iter()
        .find(|a| !a.deny && a.can_write && applies(&a.principal))
    {
        Some(a) => Verdict::Writable {
            via: a.principal.clone(),
        },
        None => Verdict::NotWritable,
    }
}

/// Commands to run in an elevated prompt on the server to create the folder
/// and grant Modify to `account`.
pub fn fix_commands(folder: &Path, account: &str) -> String {
    let f = folder.display();
    format!("if not exist \"{f}\" mkdir \"{f}\"\r\nicacls \"{f}\" /grant \"{account}:(OI)(CI)M\"")
}

/// Run `icacls` on a folder. Windows only.
pub fn run_icacls(folder: &Path) -> std::io::Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A windowed app starting a console program: no console window flashing.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("icacls")
            .arg(folder)
            .creation_flags(CREATE_NO_WINDOW)
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            return Err(std::io::Error::other(format!(
                "icacls failed: {}{}",
                text,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(text)
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "NTFS permissions can only be read on Windows; copy the fix commands to the server",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB_CONFIG: &str = r#"<configuration><system.webServer>
<aspNetCore processPath="dotnet" arguments=".\Api.dll" stdoutLogEnabled="true" stdoutLogFile=".\logs\stdout" />
</system.webServer></configuration>"#;

    const APPHOST: &str = r#"<configuration><system.applicationHost>
<applicationPools>
  <add name="DefaultAppPool" />
  <add name="ApiPool" managedRuntimeVersion="" />
  <add name="SvcPool"><processModel identityType="SpecificUser" userName="CORP\svc-api" /></add>
  <applicationPoolDefaults><processModel identityType="ApplicationPoolIdentity" /></applicationPoolDefaults>
</applicationPools>
<sites>
  <site name="Default Web Site" id="1">
    <application path="/"><virtualDirectory path="/" physicalPath="%SystemDrive%\inetpub\wwwroot" /></application>
    <application path="/api" applicationPool="ApiPool"><virtualDirectory path="/" physicalPath="C:\inetpub\api\" /></application>
  </site>
  <site name="Svc" id="2">
    <application path="/" applicationPool="SvcPool"><virtualDirectory path="/" physicalPath="D:\sites\svc" /></application>
  </site>
  <applicationDefaults applicationPool="DefaultAppPool" />
</sites>
</system.applicationHost></configuration>"#;

    #[test]
    fn finds_log_folders() {
        let root = Path::new("site");
        let appsettings =
            r#"{"Serilog":{"WriteTo":[{"Name":"File","Args":{"path":"logs/app-.log"}}]}}"#;
        let nlog = r#"<nlog><targets><target name="f" type="File" fileName="${basedir}/nlogs/${shortdate}.log"/></targets></nlog>"#;
        let t = log_targets(
            root,
            Some(WEB_CONFIG),
            &[("appsettings.json", appsettings)],
            Some(nlog),
        );
        assert_eq!(t.len(), 2, "{t:#?}"); // stdout and Serilog share ./logs
        assert_eq!(t[0].folder, root.join("logs"));
        assert!(t[0].enabled);
        assert_eq!(t[1].folder, root.join("nlogs"));
    }

    #[test]
    fn maps_site_folder_to_pool() {
        let pool = app_pool_for_site(APPHOST, Path::new(r"C:\inetpub\api")).unwrap();
        assert_eq!(pool.name, "ApiPool");
        assert_eq!(pool.account(), r"IIS AppPool\ApiPool");
        assert_eq!(pool.site, "Default Web Site/api");

        let root = app_pool_for_site(APPHOST, Path::new(r"c:\inetpub\wwwroot")).unwrap();
        assert_eq!(root.name, "DefaultAppPool");

        let svc = app_pool_for_site(APPHOST, Path::new(r"D:\sites\svc")).unwrap();
        assert_eq!(svc.account(), r"CORP\svc-api");
        assert!(app_pool_for_site(APPHOST, Path::new(r"E:\nope")).is_none());
    }

    const ICACLS: &str = "C:\\inetpub\\api\\logs BUILTIN\\Administrators:(I)(OI)(CI)(F)\r\n                    NT AUTHORITY\\SYSTEM:(I)(OI)(CI)(F)\r\n                    BUILTIN\\Users:(I)(OI)(CI)(RX)\r\n                    IIS AppPool\\ApiPool:(OI)(CI)(M)\r\n\r\nSuccessfully processed 1 files; Failed processing 0 files\r\n";

    #[test]
    fn icacls_parsing_and_verdicts() {
        let aces = parse_icacls(ICACLS, Path::new(r"C:\inetpub\api\logs"));
        assert_eq!(aces.len(), 4);
        assert_eq!(aces[0].principal, "BUILTIN\\Administrators");
        assert!(!aces[2].can_write);
        assert_eq!(
            write_access(&aces, r"IIS AppPool\ApiPool"),
            Verdict::Writable {
                via: r"IIS AppPool\ApiPool".into()
            }
        );
        assert_eq!(
            write_access(&aces, r"IIS AppPool\Other"),
            Verdict::NotWritable
        );

        let deny = parse_icacls(
            "C:\\x IIS_IUSRS:(DENY)(W)\r\n     IIS AppPool\\P:(M)\r\n",
            Path::new("C:\\x"),
        );
        assert!(matches!(
            write_access(&deny, r"IIS AppPool\P"),
            Verdict::Denied { .. }
        ));
    }

    #[test]
    fn icacls_first_line_with_spaces() {
        let out = "D:\\My Sites\\Api Logs IIS AppPool\\Api Pool:(OI)(CI)(M)\r\n          NT AUTHORITY\\SYSTEM:(F)\r\n";
        let aces = parse_icacls(out, Path::new("D:\\My Sites\\Api Logs"));
        assert_eq!(aces[0].principal, "IIS AppPool\\Api Pool");
        assert_eq!(
            write_access(&aces, "IIS AppPool\\Api Pool"),
            Verdict::Writable {
                via: "IIS AppPool\\Api Pool".into()
            }
        );
        // Folder echo not matching (e.g. 8.3 names): fall back to known prefixes.
        let aces = parse_icacls(
            "C:\\x y NT AUTHORITY\\SYSTEM:(F)\r\n",
            Path::new("C:\\other"),
        );
        assert_eq!(aces[0].principal, "NT AUTHORITY\\SYSTEM");
    }

    #[test]
    fn fix_command() {
        let cmd = fix_commands(Path::new(r"C:\inetpub\api\logs"), r"IIS AppPool\ApiPool");
        assert!(
            cmd.contains(r#"icacls "C:\inetpub\api\logs" /grant "IIS AppPool\ApiPool:(OI)(CI)M""#)
        );
    }
}
