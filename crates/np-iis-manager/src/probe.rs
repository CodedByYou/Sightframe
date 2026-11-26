//! Looking at a running site from the server itself: an HTTP request to
//! this machine (127.0.0.1, with the site's host name, so the right binding
//! answers), and the certificates bound to HTTPS ports. Both use tools that
//! come with Windows (curl.exe since Windows 10 / Server 2019, netsh,
//! PowerShell); nothing is downloaded.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::Binding;

/// What an HTTP request to the application got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Health {
    /// Status code and milliseconds to the full response.
    Answered { status: u16, ms: u32 },
    /// No HTTP answer: why.
    NoAnswer(String),
}

impl Health {
    /// A short label: "200 · 24 ms", "503 · 12 ms", "no answer".
    pub fn label(&self) -> String {
        match self {
            Health::Answered { status, ms } => format!("{status} · {ms} ms"),
            Health::NoAnswer(_) => "no answer".into(),
        }
    }

    /// Up: any answer below 500 (401/403 mean it runs and wants a login).
    pub fn is_up(&self) -> bool {
        matches!(self, Health::Answered { status, .. } if *status < 500)
    }
}

fn curl() -> Option<PathBuf> {
    #[cfg(windows)]
    let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join("curl.exe");
    #[cfg(not(windows))]
    let exe = PathBuf::from("/usr/bin/curl");
    exe.is_file().then_some(exe)
}

fn command(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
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

/// GET `url` (the binding's) on this machine: sent to 127.0.0.1 whatever
/// the host name resolves to, without proxies, accepting any certificate
/// (the point is whether the application answers). At most 10 s.
pub fn http_check(url: &str, binding: &Binding) -> Health {
    let Some(exe) = curl() else {
        return Health::NoAnswer("curl is not on this machine (Windows 10 / Server 2019 and later have it)".into());
    };
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = command(exe);
    cmd.args(["-s", "-o", null, "-w", "%{http_code} %{time_total}", "--max-time", "10", "-k", "--noproxy", "*"]);
    let host = &binding.host;
    if !host.is_empty() && host != "localhost" && host.parse::<std::net::IpAddr>().is_err() {
        cmd.arg("--resolve").arg(format!("{host}:{}:127.0.0.1", binding.port));
    }
    cmd.arg(url);
    match cmd.output() {
        Ok(out) => parse_curl(&String::from_utf8_lossy(&out.stdout), out.status.code()),
        Err(e) => Health::NoAnswer(format!("could not run curl: {e}")),
    }
}

/// curl's `-w "%{http_code} %{time_total}"` and exit code.
pub fn parse_curl(out: &str, exit: Option<i32>) -> Health {
    let mut it = out.split_whitespace();
    let status: u16 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let secs: f64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0.);
    if status != 0 {
        return Health::Answered { status, ms: (secs * 1000.).round() as u32 };
    }
    Health::NoAnswer(
        match exit {
            Some(6) => "the host name does not resolve",
            Some(7) => "nothing listens there (connection refused): is the site started, the binding right?",
            Some(28) => "no answer within 10 s",
            Some(35) | Some(60) => "the TLS handshake failed (certificate binding?)",
            Some(52) => "the server closed the connection without answering",
            Some(56) => "the connection was reset",
            _ => "no answer",
        }
        .into(),
    )
}

/// A certificate bound to an HTTPS port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertInfo {
    pub subject: String,
    pub thumbprint: String,
    /// As Windows prints it (local format).
    pub not_after: String,
    /// Days until it expires (negative: expired).
    pub days_left: i64,
}

/// The certificates bound with `netsh http`, by endpoint (`0.0.0.0:443`,
/// `api.contoso.com:443`). Windows only (else empty). Slow-ish (netsh and
/// one PowerShell): call off the UI thread.
pub fn ssl_certs() -> HashMap<String, CertInfo> {
    if !cfg!(windows) {
        return HashMap::new();
    }
    let Ok(out) = command("netsh").args(["http", "show", "sslcert"]).output() else { return HashMap::new() };
    let bound = parse_netsh(&String::from_utf8_lossy(&out.stdout));
    if bound.is_empty() {
        return HashMap::new();
    }
    let script = "Get-ChildItem Cert:\\LocalMachine\\My,Cert:\\LocalMachine\\WebHosting -ErrorAction SilentlyContinue | \
        ForEach-Object { '{0}|{1}|{2}|{3}' -f $_.Thumbprint, [int]($_.NotAfter - (Get-Date)).TotalDays, $_.NotAfter.ToString('yyyy-MM-dd'), $_.Subject }";
    let Ok(out) = command("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script]).output() else {
        return HashMap::new();
    };
    let certs = parse_certs(&String::from_utf8_lossy(&out.stdout));
    bound
        .into_iter()
        .filter_map(|(endpoint, hash)| Some((endpoint, certs.get(&hash)?.clone())))
        .collect()
}

/// `netsh http show sslcert`: (endpoint, thumbprint upper case).
pub fn parse_netsh(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut endpoint: Option<String> = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(" : ") else { continue };
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("IP:port") || k.eq_ignore_ascii_case("Hostname:port") {
            endpoint = Some(v.to_lowercase());
        } else if k.eq_ignore_ascii_case("Certificate Hash")
            && let Some(e) = endpoint.take()
        {
            out.push((e, v.to_uppercase()));
        }
    }
    out
}

/// Our PowerShell lines: `thumbprint|days|yyyy-mm-dd|subject`.
pub fn parse_certs(text: &str) -> HashMap<String, CertInfo> {
    text.lines()
        .filter_map(|l| {
            let mut p = l.trim().splitn(4, '|');
            let thumb = p.next()?.trim().to_uppercase();
            let days = p.next()?.trim().parse().ok()?;
            let not_after = p.next()?.trim().to_string();
            let subject = p.next()?.trim().to_string();
            Some((thumb.clone(), CertInfo { subject, thumbprint: thumb, not_after, days_left: days }))
        })
        .collect()
}

/// The certificate serving `b`: by host name (SNI) first, then by address.
pub fn cert_for<'a>(certs: &'a HashMap<String, CertInfo>, b: &Binding) -> Option<&'a CertInfo> {
    let ip = match b.ip.as_str() {
        "" | "*" => "0.0.0.0",
        ip => ip,
    };
    certs
        .get(&format!("{}:{}", b.host.to_lowercase(), b.port))
        .or_else(|| certs.get(&format!("{ip}:{}", b.port)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_output() {
        assert_eq!(parse_curl("200 0.024512", Some(0)), Health::Answered { status: 200, ms: 25 });
        assert!(parse_curl("401 0.010", Some(0)).is_up());
        assert!(!parse_curl("503 0.010", Some(0)).is_up());
        match parse_curl("000 0.001", Some(7)) {
            Health::NoAnswer(why) => assert!(why.contains("refused")),
            h => panic!("{h:?}"),
        }
    }

    #[test]
    fn netsh_and_certificates() {
        let netsh = "
SSL Certificate bindings:
-------------------------

    IP:port                      : 0.0.0.0:443
    Certificate Hash             : 1a2b3c
    Application ID               : {4dc3e181-e14b-4a21-b022-59fc669b0914}

    Hostname:port                : Api.Contoso.com:443
    Certificate Hash             : ffee00
";
        let bound = parse_netsh(netsh);
        assert_eq!(bound, vec![("0.0.0.0:443".into(), "1A2B3C".into()), ("api.contoso.com:443".into(), "FFEE00".into())]);
        let certs = parse_certs("1A2B3C|42|2027-01-06|CN=*.contoso.com\r\nFFEE00|-3|2026-11-22|CN=api.contoso.com, O=Contoso\r\n");
        let all: HashMap<String, CertInfo> = bound.into_iter().filter_map(|(e, h)| Some((e, certs.get(&h)?.clone()))).collect();
        let b = |host: &str| Binding { protocol: "https".into(), ip: "*".into(), port: "443".into(), host: host.into() };
        assert_eq!(cert_for(&all, &b("api.contoso.com")).unwrap().days_left, -3);
        assert_eq!(cert_for(&all, &b("shop.contoso.com")).unwrap().subject, "CN=*.contoso.com");
    }
}
