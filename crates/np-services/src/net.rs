//! Can this machine reach a server: does its name resolve, does a TCP
//! connection to its port open (what works where ping is blocked), and, for
//! TLS ports, is its certificate one this machine's .NET apps accept.

use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// How a TCP connection attempt went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tcp {
    Open { addr: SocketAddr, ms: u128 },
    /// The machine answered that nothing listens on the port.
    Refused { addr: SocketAddr },
    /// No answer at all: usually a firewall dropping it, or the machine is off.
    TimedOut { addr: SocketAddr, after: Duration },
    /// The network has no way there.
    Unreachable { addr: SocketAddr, error: String },
    Failed { addr: SocketAddr, error: String },
}

impl Tcp {
    pub fn is_open(&self) -> bool {
        matches!(self, Tcp::Open { .. })
    }

    /// One sentence for the user.
    pub fn describe(&self, port: u16) -> String {
        match self {
            Tcp::Open { addr, ms } => format!("TCP {port} open on {} ({ms} ms)", addr.ip()),
            Tcp::Refused { addr } => format!(
                "TCP {port} refused by {}: the machine is reachable but nothing listens on that port (wrong port, or the service is stopped or not listening on TCP)",
                addr.ip()
            ),
            Tcp::TimedOut { addr, after } => format!(
                "TCP {port} to {} got no answer in {} s: a firewall on the way (or on that machine) is dropping it, or the machine is off",
                addr.ip(),
                after.as_secs()
            ),
            Tcp::Unreachable { addr, error } => format!("{} is unreachable from here: {error}", addr.ip()),
            Tcp::Failed { addr, error } => format!("TCP {port} to {} failed: {error}", addr.ip()),
        }
    }
}

/// One host checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub host: String,
    pub port: Option<u16>,
    /// What the name resolved to, or why it did not.
    pub addresses: Result<Vec<IpAddr>, String>,
    /// The connection to the first address that answered (or the last
    /// failure); `None` without a port or an address.
    pub tcp: Option<Tcp>,
}

/// Resolve `host`, then try `port` on up to three of its addresses.
pub fn check(host: &str, port: Option<u16>, timeout: Duration) -> Check {
    let addrs: Result<Vec<SocketAddr>, String> = (host, port.unwrap_or(0))
        .to_socket_addrs()
        .map(|a| a.collect())
        .map_err(|e| format!("does not resolve ({e})"));
    let addresses = addrs.clone().map(|a| {
        let mut ips: Vec<IpAddr> = Vec::new();
        for s in a {
            if !ips.contains(&s.ip()) {
                ips.push(s.ip());
            }
        }
        ips
    });
    let tcp = match (port, &addrs) {
        (Some(_), Ok(list)) if !list.is_empty() => {
            // IPv4 first: what most servers here listen on.
            let mut list = list.clone();
            list.sort_by_key(|a| !a.is_ipv4());
            let mut last = None;
            for addr in list.into_iter().take(3) {
                let r = connect(addr, timeout);
                let open = r.is_open();
                last = Some(r);
                if open {
                    break;
                }
            }
            last
        }
        _ => None,
    };
    Check { host: host.into(), port, addresses, tcp }
}

fn connect(addr: SocketAddr, timeout: Duration) -> Tcp {
    let started = Instant::now();
    match TcpStream::connect_timeout(&addr, timeout) {
        Ok(_) => Tcp::Open { addr, ms: started.elapsed().as_millis() },
        Err(e) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => Tcp::Refused { addr },
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => Tcp::TimedOut { addr, after: timeout },
            std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::NetworkUnreachable => {
                Tcp::Unreachable { addr, error: e.to_string() }
            }
            _ => Tcp::Failed { addr, error: e.to_string() },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_refused_and_unresolved() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let c = check("127.0.0.1", Some(port), Duration::from_secs(2));
        assert!(c.tcp.as_ref().unwrap().is_open(), "{c:?}");
        drop(listener);
        // Windows retries after the reset and reports refused after ~2 s.
        let c = check("127.0.0.1", Some(port), Duration::from_secs(6));
        assert!(matches!(c.tcp, Some(Tcp::Refused { .. })), "{c:?}");
        assert!(c.tcp.unwrap().describe(port).contains("nothing listens"));
        let c = check("no-such-host.invalid", Some(1433), Duration::from_secs(2));
        assert!(c.addresses.is_err());
        assert!(c.tcp.is_none());
        // No port: the name only.
        let c = check("localhost", None, Duration::from_secs(2));
        assert!(c.addresses.is_ok() && c.tcp.is_none());
    }
}

/// A TLS handshake as this machine's .NET does it, and the certificate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tls {
    /// `Tls12`, `Tls13`.
    pub protocol: String,
    /// .NET's `SslPolicyErrors`: `RemoteCertificateNameMismatch`,
    /// `RemoteCertificateChainErrors`; empty when it would be accepted.
    pub errors: Vec<String>,
    pub subject: String,
    pub issuer: String,
    /// UTC, `2026-01-31 12:00`.
    pub not_before: String,
    pub not_after: String,
    pub thumbprint: String,
    /// The names it is for.
    pub names: Vec<String>,
    /// The chain's problems (`UntrustedRoot`, `PartialChain`,
    /// `RevocationStatusUnknown`, `OfflineRevocation`, `NotTimeValid`).
    pub chain: Vec<String>,
    /// The chain, from the certificate up.
    pub issuers: Vec<String>,
    /// The handshake itself failed (no common protocol, reset, timeout).
    pub error: Option<String>,
}

/// How bad a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warning,
    Error,
}

/// The PowerShell that does the handshake: .NET's SslStream accepting any
/// certificate (so the details can be read), then the chain built with
/// online revocation as Windows would. Host and port are checked first.
fn tls_script(host: &str, port: u16) -> Option<String> {
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')) {
        return None;
    }
    Some(format!(
        r#"$ErrorActionPreference='Stop'; $h='{host}'; $p={port}; $r=[ordered]@{{}}
try {{
  $c=New-Object Net.Sockets.TcpClient; $a=$c.BeginConnect($h,$p,$null,$null)
  if(-not $a.AsyncWaitHandle.WaitOne(5000)){{ throw 'TCP connection timed out' }}; $c.EndConnect($a)
  $script:pe=$null; $script:ce=$null
  # A copy: Windows PowerShell 5.1 releases the callback's certificate once
  # the handshake returns (its Subject is empty by then).
  $cb=[Net.Security.RemoteCertificateValidationCallback]{{ param($s,$x,$ch,$e) $script:pe=$e; $script:ce=New-Object Security.Cryptography.X509Certificates.X509Certificate2($x); $true }}
  $ssl=New-Object Net.Security.SslStream($c.GetStream(),$false,$cb); $ssl.ReadTimeout=8000; $ssl.WriteTimeout=8000
  $ssl.AuthenticateAsClient($h.Trim('[',']'))
  $x=$script:ce
  if(-not $x -or -not $x.Subject){{ $x=New-Object Security.Cryptography.X509Certificates.X509Certificate2($ssl.RemoteCertificate) }}
  $r.protocol=[string]$ssl.SslProtocol; $r.errors=[string]$script:pe
  $r.subject=$x.Subject; $r.issuer=$x.Issuer; $r.thumbprint=$x.Thumbprint
  $r.notBefore=$x.NotBefore.ToUniversalTime().ToString('yyyy-MM-dd HH:mm'); $r.notAfter=$x.NotAfter.ToUniversalTime().ToString('yyyy-MM-dd HH:mm')
  $san=$x.Extensions | Where-Object {{ $_.Oid.Value -eq '2.5.29.17' }}; $r.san= if($san){{ $san.Format($false) }} else {{ '' }}
  $chain=New-Object Security.Cryptography.X509Certificates.X509Chain
  $chain.ChainPolicy.RevocationMode='Online'; $chain.ChainPolicy.UrlRetrievalTimeout=[TimeSpan]::FromSeconds(5)
  [void]$chain.Build($x)
  $r.chain=@($chain.ChainStatus | ForEach-Object {{ [string]$_.Status }})
  $r.issuers=@($chain.ChainElements | ForEach-Object {{ $_.Certificate.Subject }})
  $ssl.Dispose(); $c.Close()
}} catch {{ $r.error=$_.Exception.GetBaseException().Message }}
$r | ConvertTo-Json -Compress"#
    ))
}

/// Do the handshake (Windows; `None` elsewhere, or for a host that is not a
/// plain name or address).
pub fn tls(host: &str, port: u16) -> Option<Tls> {
    if !cfg!(windows) {
        return None;
    }
    let script = tls_script(host, port)?;
    let out = crate::command("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).output().ok()?;
    parse_tls(&String::from_utf8_lossy(&out.stdout))
}

/// What the script prints.
pub fn parse_tls(json: &str) -> Option<Tls> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let list = |k: &str| match &v[k] {
        serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        serde_json::Value::String(x) if !x.is_empty() => vec![x.clone()],
        _ => Vec::new(),
    };
    let errors = s("errors").split(',').map(str::trim).filter(|e| !e.is_empty() && *e != "None").map(str::to_string).collect();
    // `DNS Name=api.contoso.com, DNS Name=www.contoso.com` (or one per line).
    let names = s("san")
        .split([',', '\n', '\r'])
        .filter_map(|p| p.trim().split_once('=').map(|(_, n)| n.trim().to_string()))
        .filter(|n| !n.is_empty())
        .collect();
    Some(Tls {
        protocol: s("protocol"),
        errors,
        subject: s("subject"),
        issuer: s("issuer"),
        not_before: s("notBefore"),
        not_after: s("notAfter"),
        thumbprint: s("thumbprint"),
        names,
        chain: list("chain"),
        issuers: list("issuers"),
        error: v["error"].as_str().map(str::to_string),
    })
}

/// `CN=api.contoso.com, O=Contoso` → `api.contoso.com`.
fn common_name(dn: &str) -> &str {
    dn.split(',').map(str::trim).find_map(|p| p.strip_prefix("CN=")).unwrap_or(dn)
}

/// What the handshake says, in plain words: why a .NET app here would
/// refuse the connection, and what to do.
pub fn explain(t: &Tls, host: &str) -> Vec<(Level, String)> {
    let mut out = Vec::new();
    if let Some(e) = &t.error {
        let lower = e.to_ascii_lowercase();
        let why = if lower.contains("common algorithm") || lower.contains("protocol") {
            "no TLS version or cipher both sides accept: the server may only allow TLS 1.0/1.1 (or only 1.3), or this server has TLS 1.2 turned off"
        } else if lower.contains("timed out") {
            "it did not answer the TLS handshake in time (is this port really TLS?)"
        } else if lower.contains("forcibly closed") || lower.contains("reset") {
            "the other side closed the connection during the handshake: often a firewall or proxy that inspects TLS, or a TLS-version mismatch"
        } else if lower.contains("null-valued") || lower.contains("cannot call a method") || lower.contains("property") {
            // The script itself, not the server: no PowerShell text for the user.
            out.push((Level::Warning, "The handshake ran, but the certificate's details could not be read on this server.".into()));
            return out;
        } else {
            "the handshake failed"
        };
        out.push((Level::Error, format!("TLS failed: {why}. ({e})")));
        return out;
    }
    let cn = common_name(&t.subject);
    out.push((
        if t.errors.is_empty() { Level::Ok } else { Level::Error },
        format!(
            "{}: certificate for {cn}, issued by {}, valid until {} UTC ({}).",
            if t.errors.is_empty() { "TLS OK" } else { "TLS refused" },
            common_name(&t.issuer),
            t.not_after,
            t.protocol
        ),
    ));
    if t.errors.iter().any(|e| e == "RemoteCertificateNameMismatch") {
        let names = if t.names.is_empty() { cn.to_string() } else { t.names.join(", ") };
        out.push((
            Level::Error,
            format!("The certificate is not for {host}: it covers {names}. Connect with one of those names, or have the certificate reissued with {host} in it."),
        ));
    }
    let has = |s: &str| t.chain.iter().any(|c| c == s);
    if has("NotTimeValid") {
        out.push((Level::Error, format!("The certificate is out of date: valid {} to {} UTC.", t.not_before, t.not_after)));
    }
    if has("UntrustedRoot") || has("PartialChain") {
        let top = t.issuers.last().map_or(t.issuer.as_str(), String::as_str);
        out.push((
            Level::Error,
            format!(
                "This server does not trust who issued it ({}): {}. Install that CA's certificate on this server (Local Computer > Trusted Root Certification Authorities, and its intermediates under Intermediate Certification Authorities), as your PKI team provides it.",
                common_name(top),
                if has("PartialChain") { "an intermediate certificate is missing" } else { "its root is not in this server's trusted roots" }
            ),
        ));
    }
    if has("RevocationStatusUnknown") || has("OfflineRevocation") {
        out.push((
            Level::Warning,
            "Revocation could not be checked: this server cannot reach the certificate's CRL or OCSP address (often blocked outbound). Apps that check revocation fail or wait here; most .NET clients do not check by default.".into(),
        ));
    }
    if has("Revoked") {
        out.push((Level::Error, "The certificate has been revoked by its issuer.".into()));
    }
    out
}

#[cfg(test)]
mod tls_tests {
    use super::*;

    #[test]
    fn handshake_results_read_plainly() {
        let ok = r#"{"protocol":"Tls12","errors":"None","subject":"CN=api.contoso.com, O=Contoso","issuer":"CN=Contoso Issuing CA 01, DC=contoso, DC=local","thumbprint":"AB12","notBefore":"2026-01-01 00:00","notAfter":"2027-01-01 00:00","san":"DNS Name=api.contoso.com, DNS Name=www.contoso.com","chain":[],"issuers":["CN=api.contoso.com","CN=Contoso Issuing CA 01","CN=Contoso Root CA"]}"#;
        let t = parse_tls(ok).unwrap();
        assert!(t.errors.is_empty());
        assert_eq!(t.names, ["api.contoso.com", "www.contoso.com"]);
        let e = explain(&t, "api.contoso.com");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].0, Level::Ok);
        assert!(e[0].1.contains("Contoso Issuing CA 01"));

        let bad = r#"{"protocol":"Tls12","errors":"RemoteCertificateNameMismatch, RemoteCertificateChainErrors","subject":"CN=old.contoso.com","issuer":"CN=Contoso Issuing CA 01","notBefore":"2024-01-01 00:00","notAfter":"2025-01-01 00:00","san":"DNS Name=old.contoso.com","chain":["UntrustedRoot","NotTimeValid","RevocationStatusUnknown"],"issuers":["CN=old.contoso.com","CN=Contoso Root CA"]}"#;
        let t = parse_tls(bad).unwrap();
        let e = explain(&t, "api.contoso.com");
        let text: Vec<&str> = e.iter().map(|(_, s)| s.as_str()).collect();
        assert!(text.iter().any(|s| s.contains("not for api.contoso.com") && s.contains("old.contoso.com")), "{text:?}");
        assert!(text.iter().any(|s| s.contains("out of date")));
        assert!(text.iter().any(|s| s.contains("does not trust") && s.contains("Contoso Root CA")));
        assert!(e.iter().any(|(l, s)| *l == Level::Warning && s.contains("Revocation")));

        let failed = parse_tls(r#"{"error":"The client and server cannot communicate, because they do not possess a common algorithm"}"#).unwrap();
        assert!(explain(&failed, "x")[0].1.contains("TLS version"));
        assert!(tls_script("bad host; rm", 443).is_none(), "only plain names go into the script");
        assert!(tls_script("api.contoso.com", 443).unwrap().contains("$h='api.contoso.com'; $p=443"));
    }
}
