//! What kind of program a service exe is, and whether it can be a service
//! at all: Windows starts it and waits for it to report "running" through
//! the service API. A plain console program never does, and Windows gives
//! up after 30 s with error 1053 ("did not respond in a timely fashion").

use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExeKind {
    /// .NET (Core / 5+): `hosting` = uses Microsoft.Extensions.Hosting
    /// .WindowsServices (`UseWindowsService()`).
    DotNet {
        hosting: bool,
        runtime: Option<String>,
    },
    /// .NET Framework: `service_base` = references System.ServiceProcess.
    DotNetFramework { service_base: bool },
    /// Go: `svc` = built with golang.org/x/sys/windows/svc.
    Go { svc: bool },
    /// Anything else (C++, Rust, a wrapper…): cannot tell.
    Other,
}

impl ExeKind {
    /// Does it speak to the service manager? `None`: cannot tell.
    pub fn is_service(&self) -> Option<bool> {
        match self {
            ExeKind::DotNet { hosting, .. } => Some(*hosting),
            ExeKind::DotNetFramework { service_base } => Some(*service_base),
            ExeKind::Go { svc } => Some(*svc),
            ExeKind::Other => None,
        }
    }

    pub fn label(&self) -> String {
        match self {
            ExeKind::DotNet {
                runtime: Some(r), ..
            } => format!(".NET ({r})"),
            ExeKind::DotNet { .. } => ".NET".into(),
            ExeKind::DotNetFramework { .. } => ".NET Framework".into(),
            ExeKind::Go { .. } => "Go".into(),
            ExeKind::Other => "program".into(),
        }
    }

    /// What to do when it is not a service program.
    pub fn advice(&self) -> Option<&'static str> {
        match self.is_service() {
            Some(true) => None,
            Some(false) => Some(match self {
                ExeKind::DotNet { .. } => {
                    "It does not call UseWindowsService(): add the Microsoft.Extensions.Hosting.WindowsServices package and `builder.Services.AddWindowsService()` (or `.UseWindowsService()`), else Windows stops it after 30 s with error 1053."
                }
                ExeKind::DotNetFramework { .. } => {
                    "It has no ServiceBase class: as a service Windows would stop it after 30 s with error 1053."
                }
                ExeKind::Go { .. } => {
                    "It is not built with golang.org/x/sys/windows/svc: as a service Windows would stop it after 30 s with error 1053. Call svc.Run when svc.IsWindowsService() is true."
                }
                ExeKind::Other => unreachable!(),
            }),
            None => Some(
                "Cannot tell whether it is written as a Windows service. If it is a plain console program, Windows stops it after 30 s with error 1053.",
            ),
        }
    }
}

/// Do these byte strings occur in the file? Streamed (a self-contained
/// .NET exe is 70 MB+), at most 512 MB read.
fn contains_any(path: &Path, needles: &[&[u8]]) -> Vec<bool> {
    let mut found = vec![false; needles.len()];
    let Ok(mut f) = std::fs::File::open(path) else {
        return found;
    };
    let keep = needles.iter().map(|n| n.len()).max().unwrap_or(1);
    let mut buf = vec![0u8; 1 << 20];
    let mut carry: Vec<u8> = Vec::new();
    let mut total = 0usize;
    while let Ok(n) = f.read(&mut buf) {
        if n == 0 || total > 512 << 20 {
            break;
        }
        total += n;
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&buf[..n]);
        for (i, needle) in needles.iter().enumerate() {
            if !found[i] && window.windows(needle.len()).any(|w| w == *needle) {
                found[i] = true;
            }
        }
        if found.iter().all(|f| *f) {
            break;
        }
        carry = window[window.len().saturating_sub(keep)..].to_vec();
    }
    found
}

/// Look at `exe` (and the files beside it).
pub fn inspect_exe(exe: &Path) -> ExeKind {
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = exe.parent().unwrap_or(Path::new("."));
    let deps = dir.join(format!("{stem}.deps.json"));
    let runtimeconfig = dir.join(format!("{stem}.runtimeconfig.json"));
    // .NET (framework-dependent): the app's files say it all.
    if deps.is_file() || runtimeconfig.is_file() {
        let deps_text = std::fs::read_to_string(&deps).unwrap_or_default();
        let runtime = std::fs::read_to_string(&runtimeconfig).ok().and_then(|t| {
            let v: serde_json::Value = serde_json::from_str(&t).ok()?;
            let o = &v["runtimeOptions"];
            let fw = o["framework"]
                .as_object()
                .cloned()
                .or_else(|| o["frameworks"].as_array()?.first()?.as_object().cloned())?;
            Some(format!(
                "{} {}",
                fw.get("name")?.as_str()?,
                fw.get("version")?.as_str()?
            ))
        });
        return ExeKind::DotNet {
            hosting: deps_text.contains("Microsoft.Extensions.Hosting.WindowsServices"),
            runtime,
        };
    }
    let found = contains_any(
        exe,
        &[
            b"Microsoft.Extensions.Hosting.WindowsServices",
            b"golang.org/x/sys/windows/svc",
            b"Go build ID",
            b"System.ServiceProcess",
            b"mscoree.dll",
            b"DOTNET_BUNDLE_EXTRACT_BASE_DIR",
        ],
    );
    let [hosting, go_svc, go, service_base, mscoree, bundle] = found[..] else {
        return ExeKind::Other;
    };
    if go {
        return ExeKind::Go { svc: go_svc };
    }
    // Self-contained / single-file .NET.
    if bundle || hosting {
        return ExeKind::DotNet {
            hosting,
            runtime: None,
        };
    }
    if mscoree {
        return ExeKind::DotNetFramework { service_base };
    }
    ExeKind::Other
}
