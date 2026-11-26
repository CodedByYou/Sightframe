//! What on the server can stop a program the operating system would run:
//! endpoint security (Carbon Black, Defender, CrowdStrike, …) and Windows
//! Firewall; and the evidence a security team needs to tell whether their
//! product blocked something (paths, SHA-256, times, exit codes, events),
//! as a report to send them.

use std::path::{Path, PathBuf};

use crate::Service;

/// What a product does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Endpoint detection and response: watches and can kill or block
    /// processes, often reporting to its own console.
    Edr,
    Antivirus,
    /// Only listed programs (hashes, signers, paths) may run.
    AppControl,
}

/// An endpoint security product found by its Windows service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Product {
    pub vendor: &'static str,
    pub product: &'static str,
    pub kind: Kind,
    /// The service that gave it away.
    pub service: String,
    pub running: bool,
    /// Where its blocks are recorded, for whoever investigates.
    pub where_logged: &'static str,
}

/// (service name, vendor, product, kind, where blocks are recorded).
const KNOWN: &[(&str, &str, &str, Kind, &str)] = &[
    ("CbDefense", "Carbon Black", "Carbon Black Cloud Sensor", Kind::Edr, "the Carbon Black Cloud console (Alerts and Investigate); not always the Windows event log"),
    ("RepMgr", "Carbon Black", "Carbon Black Cloud Sensor", Kind::Edr, "the Carbon Black Cloud console (Alerts and Investigate); not always the Windows event log"),
    ("CarbonBlack", "Carbon Black", "Carbon Black EDR sensor", Kind::Edr, "the Carbon Black EDR server console"),
    ("Parity", "Carbon Black", "Carbon Black App Control agent", Kind::AppControl, "the App Control console (Events: blocked files); the agent's local log"),
    ("WinDefend", "Microsoft", "Microsoft Defender Antivirus", Kind::Antivirus, "Event Viewer: Applications and Services Logs > Microsoft > Windows > Windows Defender > Operational (1116, 1117)"),
    ("WdNisSvc", "Microsoft", "Microsoft Defender Antivirus", Kind::Antivirus, "Event Viewer: Applications and Services Logs > Microsoft > Windows > Windows Defender > Operational (1116, 1117)"),
    ("MDCoreSvc", "Microsoft", "Microsoft Defender Antivirus", Kind::Antivirus, "Event Viewer: Applications and Services Logs > Microsoft > Windows > Windows Defender > Operational (1116, 1117)"),
    ("Sense", "Microsoft", "Microsoft Defender for Endpoint", Kind::Edr, "the Microsoft Defender portal (Incidents, Timeline)"),
    ("CSFalconService", "CrowdStrike", "CrowdStrike Falcon", Kind::Edr, "the Falcon console (Detections)"),
    ("SentinelAgent", "SentinelOne", "SentinelOne agent", Kind::Edr, "the SentinelOne console (Threats)"),
    ("SepMasterService", "Broadcom", "Symantec Endpoint Protection", Kind::Antivirus, "the SEP manager; Event Viewer: Symantec Endpoint Protection Client"),
    ("Sophos Endpoint Defense Service", "Sophos", "Sophos Endpoint", Kind::Edr, "Sophos Central (Events)"),
    ("mfemms", "Trellix", "Trellix (McAfee) Endpoint Security", Kind::Antivirus, "the ePO console; the local Endpoint Security logs"),
    ("CylanceSvc", "BlackBerry", "Cylance PROTECT", Kind::Edr, "the Cylance console (Threats)"),
    ("ElasticEndpoint", "Elastic", "Elastic Defend", Kind::Edr, "Kibana (Security > Alerts)"),
    ("CiscoAMP", "Cisco", "Cisco Secure Endpoint", Kind::Edr, "the Secure Endpoint console (Events)"),
];

/// Part of endpoint security software (by its service name, or a program in
/// a security product's folder): never started, stopped or removed from
/// Sightframe, whatever rights it has. That is for whoever runs the product.
pub fn is_security_service(svc: &Service) -> bool {
    let exe = svc.command_line.to_ascii_lowercase();
    KNOWN.iter().any(|(name, ..)| svc.name.eq_ignore_ascii_case(name))
        || ["\\windows defender", "\\windows defender advanced threat protection", "\\confer\\", "\\carbonblack\\", "\\crowdstrike\\", "\\sentinelone\\"]
            .iter()
            .any(|p| exe.contains(p))
}

/// The endpoint security products installed, from the service list.
pub fn detect(services: &[Service]) -> Vec<Product> {
    let mut out: Vec<Product> = Vec::new();
    for (name, vendor, product, kind, where_logged) in KNOWN {
        if let Some(s) = services.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            let running = s.state == crate::State::Running;
            // One entry per product (Carbon Black Cloud has two services).
            match out.iter_mut().find(|p| p.product == *product) {
                Some(p) => p.running |= running,
                None => out.push(Product { vendor, product, kind: *kind, service: s.name.clone(), running, where_logged }),
            }
        }
    }
    out
}

/// Windows Firewall: which profiles are on, and the enabled inbound rules
/// that allow TCP ports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Firewall {
    /// (Domain / Private / Public, on).
    pub profiles: Vec<(String, bool)>,
    pub allow_rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub name: String,
    /// `80`, `80,443`, `8000-8100`, `Any`.
    pub ports: String,
    /// `Any`, `System`, or a program path.
    pub program: String,
}

/// Read the firewall (PowerShell, a second or two: on demand, off the UI
/// thread). `None` when it cannot be read.
pub fn firewall() -> Option<Firewall> {
    if !cfg!(windows) {
        return None;
    }
    let script = "$p = Get-NetFirewallProfile | Select-Object Name,Enabled; \
        $rules = Get-NetFirewallRule -Direction Inbound -Enabled True -Action Allow; \
        $ports = $rules | Get-NetFirewallPortFilter | Group-Object InstanceID -AsHashTable -AsString; \
        $apps = $rules | Get-NetFirewallApplicationFilter | Group-Object InstanceID -AsHashTable -AsString; \
        $r = foreach ($x in $rules) { $f = $ports[$x.InstanceID]; if ($f -and ($f.Protocol -eq 'TCP' -or $f.Protocol -eq 'Any')) { \
          [pscustomobject]@{ Name = $x.DisplayName; Ports = ($f.LocalPort -join ','); Program = ($apps[$x.InstanceID].Program -join ',') } } }; \
        [pscustomobject]@{ Profiles = $p; Rules = @($r) } | ConvertTo-Json -Depth 4 -Compress";
    let out = crate::command("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script]).output().ok()?;
    parse_firewall(&String::from_utf8_lossy(&out.stdout))
}

/// The JSON `firewall` prints.
pub fn parse_firewall(json: &str) -> Option<Firewall> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let list = |v: &serde_json::Value| match v {
        serde_json::Value::Array(a) => a.clone(),
        serde_json::Value::Null => Vec::new(),
        other => vec![other.clone()],
    };
    let text = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "Any".into(),
        other => other.to_string(),
    };
    let profiles = list(&v["Profiles"])
        .iter()
        .map(|p| {
            // `Enabled` is True/False, or 1/0 from older PowerShell.
            let on = match &p["Enabled"] {
                serde_json::Value::Bool(b) => *b,
                serde_json::Value::Number(n) => n.as_i64() == Some(1),
                serde_json::Value::String(s) => s.eq_ignore_ascii_case("true"),
                _ => false,
            };
            (text(&p["Name"]), on)
        })
        .collect();
    let allow_rules = list(&v["Rules"])
        .iter()
        .map(|r| {
            let program = text(&r["Program"]);
            Rule {
                name: text(&r["Name"]),
                ports: text(&r["Ports"]),
                program: if program.is_empty() { "Any".into() } else { program },
            }
        })
        .collect();
    Some(Firewall { profiles, allow_rules })
}

impl Firewall {
    /// Is the firewall on in any profile?
    pub fn on(&self) -> bool {
        self.profiles.iter().any(|(_, on)| *on)
    }

    /// The first enabled inbound rule allowing TCP `port` to IIS (any
    /// program, or System: IIS listens in the kernel, http.sys).
    /// A rule letting TCP `port` in: one naming the port before one for any
    /// port (a reader recognises "HTTP Traffic-In" for 80, not a driver
    /// rule that happens to allow everything).
    pub fn allows(&self, port: u16) -> Option<&Rule> {
        let mut all = self.allowing(port);
        let first = all.next()?;
        if !first.ports.split(',').any(|p| p.trim().eq_ignore_ascii_case("Any")) {
            return Some(first);
        }
        all.find(|r| !r.ports.split(',').any(|p| p.trim().eq_ignore_ascii_case("Any"))).or(Some(first))
    }

    /// Every enabled rule letting TCP `port` in.
    pub fn allowing(&self, port: u16) -> impl Iterator<Item = &Rule> {
        self.allow_rules.iter().filter(move |r| {
            let program_ok = r.program.eq_ignore_ascii_case("Any") || r.program.eq_ignore_ascii_case("System");
            program_ok && port_listed(&r.ports, port)
        })
    }
}

/// `80`, `80,443`, `8000-8100`, `Any`, `RPC`: whether `port` is in it.
pub fn port_listed(list: &str, port: u16) -> bool {
    list.split(',').map(str::trim).any(|p| {
        if p.eq_ignore_ascii_case("Any") {
            return true;
        }
        match p.split_once('-') {
            Some((a, b)) => match (a.trim().parse::<u16>(), b.trim().parse::<u16>()) {
                (Ok(a), Ok(b)) => a <= port && port <= b,
                _ => false,
            },
            None => p.parse::<u16>().is_ok_and(|n| n == port),
        }
    })
}

/// A file for the report: where it is, and what identifies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEvidence {
    pub path: PathBuf,
    /// Lowercase hex; `None` when it could not be read (not there, or no
    /// access: itself worth reporting).
    pub sha256: Option<String>,
    pub size: Option<u64>,
    pub problem: Option<String>,
}

/// Hash a file for the report (streamed: a large .exe is fine).
pub fn file_evidence(path: &Path) -> FileEvidence {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut ev = FileEvidence { path: path.to_path_buf(), sha256: None, size: None, problem: None };
    match std::fs::File::open(path) {
        Ok(mut f) => {
            ev.size = f.metadata().ok().map(|m| m.len());
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 1 << 16];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => hasher.update(&buf[..n]),
                    Err(e) => {
                        ev.problem = Some(format!("could not be read: {e}"));
                        return ev;
                    }
                }
            }
            ev.sha256 = Some(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect());
        }
        Err(e) => ev.problem = Some(format!("could not be opened: {e}")),
    }
    ev
}

/// What an exit code says, for a report: Windows' own meanings of the codes
/// a blocked or crashing program ends with.
pub fn exit_code_meaning(code: u32) -> Option<&'static str> {
    Some(match code {
        0xC000_0022 => "STATUS_ACCESS_DENIED: something refused the process access; security software blocking it ends this way",
        0xC000_0005 => "access violation: the program crashed (or an injected module crashed it)",
        0xC000_0135 => "a DLL it needs was not found",
        0xC000_007B => "a DLL is the wrong kind (32/64-bit mismatch, or damaged)",
        0xC000_0409 => "fail-fast / stack buffer overrun: the program stopped itself on a fatal error",
        0xC000_00FD => "stack overflow",
        0xC000_0142 => "a DLL failed to start (often a desktop or session restriction)",
        0xE043_4352 => ".NET: an unhandled exception ended it",
        0x8000_8083 => ".NET: the framework version it needs is not installed",
        0xFFFF_FFFE => "ended from outside (stopped or killed, as when a pool is stopped or deleted)",
        1 => "the program exited with an error (or was killed)",
        5 => "access denied",
        _ => return None,
    })
}

/// Everything a security team needs to look one thing up, as Markdown text.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// `IIS application pool 'ApiPool' (site Api)`, `Windows service 'Contoso Worker'`.
    pub subject: String,
    pub server: String,
    /// When it was written (UTC).
    pub written: String,
    /// What was seen, in a sentence (`3 crashes and rapid-fail protection in the last day`).
    pub summary: String,
    pub account: Option<String>,
    /// How the process is started (`w3wp.exe -ap "ApiPool"`, by the Windows
    /// Process Activation Service): what a security console searches on.
    pub process: Option<String>,
    pub files: Vec<FileEvidence>,
    /// Lines like `2026-11-26 18:15:37 UTC  WAS 5002  Rapid-fail…`.
    pub events: Vec<String>,
    /// Exit codes seen, with their meanings.
    pub exit_codes: Vec<(u32, Option<&'static str>)>,
    pub products: Vec<Product>,
    /// One line per bound port (`TCP 443: allowed by "World Wide Web Services (HTTPS Traffic-In)"`).
    pub firewall: Vec<String>,
}

impl Report {
    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!("# Possible block on {}\n\n", self.server));
        s.push_str(&format!("- **What:** {}\n", self.subject));
        s.push_str(&format!("- **Seen:** {}\n", self.summary));
        if let Some(a) = &self.account {
            s.push_str(&format!("- **Runs as:** {a}\n"));
        }
        if let Some(p) = &self.process {
            s.push_str(&format!("- **Process:** {p}\n"));
        }
        s.push_str(&format!("- **Report written:** {} by Sightframe\n\n", self.written));
        if !self.files.is_empty() {
            s.push_str("## Files (to look up or allow)\n\n| Path | SHA-256 | Size |\n|---|---|---|\n");
            for f in &self.files {
                let hash = f.sha256.clone().unwrap_or_else(|| f.problem.clone().unwrap_or_else(|| "?".into()));
                let size = f.size.map_or("?".to_string(), |n| format!("{n} bytes"));
                s.push_str(&format!("| `{}` | `{hash}` | {size} |\n", f.path.display()));
            }
            s.push('\n');
        }
        if !self.exit_codes.is_empty() {
            s.push_str("## Exit codes\n\n");
            for (code, meaning) in &self.exit_codes {
                s.push_str(&format!("- `0x{code:08X}` ({code}): {}\n", meaning.unwrap_or("no known meaning")));
            }
            s.push('\n');
        }
        if !self.events.is_empty() {
            s.push_str("## Event log (newest first, times in UTC)\n\n```\n");
            for e in &self.events {
                s.push_str(e);
                s.push('\n');
            }
            s.push_str("```\n\n");
        }
        s.push_str("## Security software on this server\n\n");
        if self.products.is_empty() {
            s.push_str("None found by service name.\n\n");
        } else {
            for p in &self.products {
                s.push_str(&format!(
                    "- {} ({}): service `{}`, {}. Blocks are recorded in {}.\n",
                    p.product,
                    p.vendor,
                    p.service,
                    if p.running { "running" } else { "not running" },
                    p.where_logged
                ));
            }
            s.push('\n');
        }
        if !self.firewall.is_empty() {
            s.push_str("## Windows Firewall\n\n");
            for l in &self.firewall {
                s.push_str(&format!("- {l}\n"));
            }
            s.push('\n');
        }
        s.push_str("Please check whether your product blocked, killed or quarantined any of the files above at these times, and if so, what rule did it.\n");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StartType, State};

    fn svc(name: &str, state: State) -> Service {
        Service {
            name: name.into(),
            display_name: name.into(),
            description: String::new(),
            state,
            start_type: StartType::Automatic,
            account: "LocalSystem".into(),
            command_line: String::new(),
            pid: None,
            exit_code: 0,
            service_exit_code: 0,
        }
    }

    #[test]
    fn products_are_found_by_their_services() {
        let list = [svc("RepMgr", State::Running), svc("CbDefense", State::Stopped), svc("WinDefend", State::Running), svc("W3SVC", State::Running)];
        let found = detect(&list);
        assert_eq!(found.len(), 2, "Carbon Black's two services are one product");
        assert_eq!(found[0].product, "Carbon Black Cloud Sensor");
        assert!(found[0].running);
        assert_eq!(found[1].vendor, "Microsoft");
    }

    #[test]
    fn security_services_are_recognised() {
        let mut nis = svc("WdNisSvc", State::Running);
        assert!(is_security_service(&nis));
        nis.name = "Something".into();
        nis.command_line = r#""C:\ProgramData\Microsoft\Windows Defender\Platform\4.18\NisSrv.exe""#.into();
        assert!(is_security_service(&nis), "by its folder");
        let mut mine = svc("Contoso.Worker", State::Running);
        mine.command_line = r"C:\svc\worker.exe".into();
        assert!(!is_security_service(&mine));
        assert_eq!(detect(&[svc("WinDefend", State::Running), svc("WdNisSvc", State::Running)]).len(), 1, "one Defender");
    }

    #[test]
    fn a_rule_naming_the_port_is_cited_first() {
        let json = r#"{"Profiles":[],"Rules":[{"Name":"WFD Driver-only (TCP-In)","Ports":"Any","Program":"System"},{"Name":"World Wide Web Services (HTTP Traffic-In)","Ports":"80","Program":"System"}]}"#;
        let fw = parse_firewall(json).unwrap();
        assert_eq!(fw.allows(80).unwrap().name, "World Wide Web Services (HTTP Traffic-In)");
        assert_eq!(fw.allowing(80).count(), 2);
        assert_eq!(fw.allows(8150).unwrap().name, "WFD Driver-only (TCP-In)", "only the any-port rule covers it");
    }

    #[test]
    fn firewall_rules_cover_ports() {
        let json = r#"{"Profiles":[{"Name":"Domain","Enabled":true},{"Name":"Public","Enabled":1}],"Rules":[{"Name":"World Wide Web Services (HTTP Traffic-In)","Ports":"80","Program":"System"},{"Name":"App range","Ports":"8000-8100","Program":""},{"Name":"Tool","Ports":"9000","Program":"C:\\tool.exe"}]}"#;
        let fw = parse_firewall(json).unwrap();
        assert!(fw.on());
        assert_eq!(fw.allows(80).unwrap().name, "World Wide Web Services (HTTP Traffic-In)");
        assert_eq!(fw.allows(8080).unwrap().name, "App range");
        assert!(fw.allows(443).is_none());
        assert!(fw.allows(9000).is_none(), "a rule for another program does not open the port to IIS");
        // One rule comes back as an object, not an array.
        let one = parse_firewall(r#"{"Profiles":{"Name":"Domain","Enabled":false},"Rules":{"Name":"x","Ports":"Any","Program":null}}"#).unwrap();
        assert!(!one.on());
        assert!(one.allows(1234).is_some());
        assert!(port_listed("80, 443", 443));
    }

    #[test]
    fn the_report_carries_what_a_security_team_asks_for() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Contoso.Api.dll");
        std::fs::write(&exe, b"abc").unwrap();
        let r = Report {
            subject: "IIS application pool 'ApiPool'".into(),
            server: "FAKE-HOST".into(),
            written: "2026-11-26 19:00:00 UTC".into(),
            summary: "the worker process ended 4 times in a minute".into(),
            account: Some("IIS AppPool\\ApiPool".into()),
            process: None,
            files: vec![file_evidence(&exe), file_evidence(&dir.path().join("missing.exe"))],
            events: vec!["2026-11-26 18:15:37 UTC  WAS 5002  rapid-fail protection stopped the pool".into()],
            exit_codes: vec![(0xC000_0022, exit_code_meaning(0xC000_0022))],
            products: detect(&[svc("RepMgr", State::Running)]),
            firewall: vec!["TCP 443: no enabled inbound rule allows it".into()],
        };
        let md = r.to_markdown();
        // SHA-256 of "abc".
        assert!(md.contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"), "{md}");
        assert!(md.contains("could not be opened"));
        assert!(md.contains("`0xC0000022`"));
        assert!(md.contains("STATUS_ACCESS_DENIED"));
        assert!(md.contains("Carbon Black Cloud Sensor (Carbon Black)"));
        assert!(md.contains("TCP 443"));
    }
}
