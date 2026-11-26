//! Which .NET a program needs, whether this server has it, and how to get
//! it: the product to install, where to download it, the file to fetch on
//! another machine for a server without internet, and the install command.
//! Nothing here downloads or installs anything.

use serde_json::Value;

/// A shared framework a program runs on (`Microsoft.AspNetCore.App 8.0.0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Framework {
    pub name: String,
    pub version: String,
}

/// How far a program accepts a newer runtime than it was built for
/// (`runtimeconfig.json` `rollForward`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RollForward {
    /// Only this major.minor (any patch at least as new).
    LatestPatch,
    /// The same major, at least this minor (the default).
    Minor,
    /// Any version at least as new.
    Major,
    /// Exactly this version.
    Disable,
}

/// What a .NET (Core / 5+) program needs, from its `*.runtimeconfig.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Need {
    /// Self-contained: the runtime ships with it.
    SelfContained,
    Frameworks {
        frameworks: Vec<Framework>,
        roll: RollForward,
    },
}

pub fn parse_runtimeconfig(text: &str) -> Option<Need> {
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let o = v.get("runtimeOptions")?;
    if o.get("includedFrameworks").is_some() {
        return Some(Need::SelfContained);
    }
    let mut frameworks = Vec::new();
    let mut add = |f: &Value| {
        if let (Some(n), Some(ver)) = (f["name"].as_str(), f["version"].as_str()) {
            frameworks.push(Framework {
                name: n.to_string(),
                version: ver.to_string(),
            });
        }
    };
    if let Some(f) = o.get("framework") {
        add(f);
    }
    for f in o
        .get("frameworks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        add(f);
    }
    if frameworks.is_empty() {
        return None;
    }
    let roll = match o
        .get("rollForward")
        .and_then(Value::as_str)
        .unwrap_or("Minor")
        .to_ascii_lowercase()
        .as_str()
    {
        "latestpatch" => RollForward::LatestPatch,
        "major" | "latestmajor" => RollForward::Major,
        "disable" => RollForward::Disable,
        _ => RollForward::Minor,
    };
    Some(Need::Frameworks { frameworks, roll })
}

fn parts(v: &str) -> (u32, u32, u32) {
    // `8.0.11`, `9.0.0-rc.2.24473.5`
    let core = v.split(['-', '+']).next().unwrap_or(v);
    let mut it = core.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

/// Does `have` satisfy `want` under `roll`?
pub fn satisfies(want: &str, have: &str, roll: RollForward) -> bool {
    let (w, h) = (parts(want), parts(have));
    match roll {
        RollForward::Disable => w == h,
        RollForward::LatestPatch => h.0 == w.0 && h.1 == w.1 && h.2 >= w.2,
        RollForward::Minor => h.0 == w.0 && (h.1 > w.1 || (h.1 == w.1 && h.2 >= w.2)),
        RollForward::Major => h >= w,
    }
}

/// `Microsoft.AspNetCore.App 8.0.0` → `ASP.NET Core 8.0`.
pub fn friendly(f: &Framework) -> String {
    let (major, minor, _) = parts(&f.version);
    let name = match f.name.as_str() {
        "Microsoft.NETCore.App" => ".NET",
        "Microsoft.AspNetCore.App" => "ASP.NET Core",
        "Microsoft.WindowsDesktop.App" => ".NET Desktop",
        other => other,
    };
    format!("{name} {major}.{minor}")
}

/// A framework the program needs that this server lacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub framework: Framework,
    /// The versions of that framework this server has.
    pub have: Vec<String>,
}

/// The frameworks of `need` not satisfied by `installed` (name, version).
pub fn missing(need: &Need, installed: &[(String, String)]) -> Vec<Missing> {
    let Need::Frameworks { frameworks, roll } = need else {
        return Vec::new();
    };
    frameworks
        .iter()
        .filter_map(|f| {
            let have: Vec<String> = installed
                .iter()
                .filter(|(n, _)| n.eq_ignore_ascii_case(&f.name))
                .map(|(_, v)| v.clone())
                .collect();
            (!have.iter().any(|h| satisfies(&f.version, h, *roll))).then(|| Missing {
                framework: f.clone(),
                have,
            })
        })
        .collect()
}

/// Where the program runs: under IIS (needs the ASP.NET Core Module too) or
/// on its own (a service, a console program).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Iis,
    OnItsOwn,
}

/// What to install, and how: shown, copied, never run by this app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallHelp {
    /// `ASP.NET Core 8.0 Hosting Bundle`.
    pub product: String,
    /// Why this one ("it brings both runtimes and the IIS module").
    pub why: String,
    /// Microsoft's download page for that version.
    pub page: String,
    /// The installer to fetch on another machine (`dotnet-hosting-8.0.x-win.exe`).
    pub file: String,
    /// Run on the server, as administrator, from the installer's folder.
    pub command: String,
    /// `winget install …` (when winget is on this server).
    pub winget: String,
    /// What else to do afterwards (restart IIS).
    pub after: Option<String>,
}

/// The one product that installs what `missing` lacks.
pub fn install_help(missing: &[Missing], host: Host) -> Option<InstallHelp> {
    let first = missing.first()?;
    let (major, minor, _) = parts(&first.framework.version);
    let channel = format!("{major}.{minor}");
    let page = format!("https://dotnet.microsoft.com/download/dotnet/{channel}");
    let needs = |n: &str| {
        missing
            .iter()
            .any(|m| m.framework.name.eq_ignore_ascii_case(n))
    };
    let (product, why, file, winget) = if host == Host::Iis || needs("Microsoft.AspNetCore.App") {
        (
            format!("ASP.NET Core {channel} Hosting Bundle"),
            if host == Host::Iis {
                "It brings the .NET and ASP.NET Core runtimes and the IIS module (ASP.NET Core Module V2) that runs the app.".to_string()
            } else {
                "It brings both the .NET and the ASP.NET Core runtimes.".to_string()
            },
            format!("dotnet-hosting-{channel}.x-win.exe"),
            format!("Microsoft.DotNet.HostingBundle.{major}"),
        )
    } else if needs("Microsoft.WindowsDesktop.App") {
        (
            format!(".NET Desktop Runtime {channel} (x64)"),
            "It brings the .NET runtime and the Windows desktop libraries the program uses."
                .to_string(),
            format!("windowsdesktop-runtime-{channel}.x-win-x64.exe"),
            format!("Microsoft.DotNet.DesktopRuntime.{major}"),
        )
    } else {
        (
            format!(".NET Runtime {channel} (x64)"),
            "The runtime the program was built for (the newest patch of it is fine).".to_string(),
            format!("dotnet-runtime-{channel}.x-win-x64.exe"),
            format!("Microsoft.DotNet.Runtime.{major}"),
        )
    };
    Some(InstallHelp {
        command: format!(
            "{} /install /quiet /norestart",
            file.replace(".x-", ".<patch>-")
        ),
        winget: format!("winget install --id {winget} --exact --source winget"),
        after: (host == Host::Iis).then(|| {
            "Restart IIS so it loads the module: net stop was /y && net start w3svc".to_string()
        }),
        product,
        why,
        page,
        file,
    })
}

/// .NET Framework 4.x versions by the registry `Release` they need at least.
const NETFX: [(&str, u32); 11] = [
    ("4.8.1", 533_320),
    ("4.8", 528_040),
    ("4.7.2", 461_808),
    ("4.7.1", 461_308),
    ("4.7", 460_798),
    ("4.6.2", 394_802),
    ("4.6.1", 394_254),
    ("4.6", 393_295),
    ("4.5.2", 379_893),
    ("4.5.1", 378_675),
    ("4.5", 378_389),
];

/// The .NET Framework version a registry `Release` number means.
pub fn netfx_version(release: u32) -> Option<&'static str> {
    NETFX.iter().find(|(_, r)| release >= *r).map(|(v, _)| *v)
}

/// The .NET Framework version a program asks for: `<supportedRuntime
/// sku=".NETFramework,Version=v4.8"/>` in its `.exe.config`, or
/// `targetFramework="4.8"` in a web.config.
pub fn netfx_wanted(config: &str) -> Option<String> {
    let find = |key: &str| {
        let at = config.find(key)? + key.len();
        let rest = &config[at..];
        let end = rest.find(['"', '\'', ',', ' ', '/'])?;
        Some(rest[..end].trim_start_matches('v').to_string())
    };
    find(".NETFramework,Version=v")
        .or_else(|| find("targetFramework=\""))
        .filter(|v| v.starts_with('4'))
}

/// Install help for .NET Framework `wanted` when `release` is older.
pub fn netfx_help(wanted: &str, release: Option<u32>) -> Option<InstallHelp> {
    let need = NETFX.iter().find(|(v, _)| *v == wanted)?.1;
    if release.is_some_and(|r| r >= need) {
        return None;
    }
    // 4.8 / 4.8.1 cover everything 4.x: offer the newest.
    Some(InstallHelp {
        product: ".NET Framework 4.8.1".into(),
        why: format!("The program asks for {wanted}; 4.8.1 runs every 4.x program."),
        page: "https://dotnet.microsoft.com/download/dotnet-framework/net481".into(),
        file: "ndp481-x86-x64-allos-enu.exe".into(),
        command: "ndp481-x86-x64-allos-enu.exe /q /norestart".into(),
        // (winget has no .NET Framework runtime package.)
        winget: String::new(),
        after: Some("Restart Windows when the installer asks (it replaces files in use).".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn needs_are_read() {
        let one = r#"{"runtimeOptions":{"tfm":"net8.0","framework":{"name":"Microsoft.NETCore.App","version":"8.0.0"}}}"#;
        let Some(Need::Frameworks { frameworks, roll }) = parse_runtimeconfig(one) else {
            panic!()
        };
        assert_eq!(frameworks[0].name, "Microsoft.NETCore.App");
        assert_eq!(roll, RollForward::Minor);
        let web = r#"{"runtimeOptions":{"frameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.0"},{"name":"Microsoft.AspNetCore.App","version":"8.0.0"}],"rollForward":"LatestMajor"}}"#;
        let Some(Need::Frameworks { frameworks, roll }) = parse_runtimeconfig(web) else {
            panic!()
        };
        assert_eq!(frameworks.len(), 2);
        assert_eq!(roll, RollForward::Major);
        let sc = r#"{"runtimeOptions":{"tfm":"net8.0","includedFrameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.11"}]}}"#;
        assert_eq!(parse_runtimeconfig(sc), Some(Need::SelfContained));
    }

    #[test]
    fn roll_forward_rules() {
        assert!(satisfies("8.0.0", "8.0.11", RollForward::Minor));
        assert!(!satisfies("8.0.0", "9.0.0", RollForward::Minor));
        assert!(satisfies("8.0.0", "9.0.1", RollForward::Major));
        assert!(!satisfies("8.0.5", "8.0.4", RollForward::LatestPatch));
        assert!(!satisfies("8.0.0", "8.0.11", RollForward::Disable));
    }

    #[test]
    fn what_to_install() {
        let web = parse_runtimeconfig(r#"{"runtimeOptions":{"frameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.0"},{"name":"Microsoft.AspNetCore.App","version":"8.0.0"}]}}"#).unwrap();
        // Only .NET 6 here: both are missing.
        let m = missing(&web, &installed(&[("Microsoft.NETCore.App", "6.0.36")]));
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].have, vec!["6.0.36"]);
        let iis = install_help(&m, Host::Iis).unwrap();
        assert_eq!(iis.product, "ASP.NET Core 8.0 Hosting Bundle");
        assert_eq!(iis.page, "https://dotnet.microsoft.com/download/dotnet/8.0");
        assert_eq!(iis.file, "dotnet-hosting-8.0.x-win.exe");
        assert!(iis.after.unwrap().contains("w3svc"));
        assert!(iis.winget.contains("Microsoft.DotNet.HostingBundle.8"));
        // A plain worker on its own: the .NET Runtime.
        let worker = parse_runtimeconfig(r#"{"runtimeOptions":{"framework":{"name":"Microsoft.NETCore.App","version":"9.0.0"}}}"#).unwrap();
        let m = missing(&worker, &installed(&[]));
        let svc = install_help(&m, Host::OnItsOwn).unwrap();
        assert_eq!(svc.product, ".NET Runtime 9.0 (x64)");
        assert_eq!(svc.file, "dotnet-runtime-9.0.x-win-x64.exe");
        assert!(
            svc.command
                .starts_with("dotnet-runtime-9.0.<patch>-win-x64.exe /install /quiet")
        );
        assert!(svc.after.is_none());
        // Installed (a newer patch): nothing missing.
        assert!(missing(&worker, &installed(&[("Microsoft.NETCore.App", "9.0.4")])).is_empty());
    }

    #[test]
    fn dotnet_framework() {
        assert_eq!(netfx_version(533_320), Some("4.8.1"));
        assert_eq!(netfx_version(528_449), Some("4.8"));
        assert_eq!(netfx_wanted(r#"<startup><supportedRuntime version="v4.0" sku=".NETFramework,Version=v4.7.2" /></startup>"#).as_deref(), Some("4.7.2"));
        assert_eq!(
            netfx_wanted(r#"<httpRuntime targetFramework="4.8" />"#).as_deref(),
            Some("4.8")
        );
        assert!(netfx_help("4.8", Some(533_320)).is_none());
        assert_eq!(
            netfx_help("4.8", Some(461_808)).unwrap().product,
            ".NET Framework 4.8.1"
        );
    }
}
