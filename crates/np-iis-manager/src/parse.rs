//! appcmd `/xml` output → model. appcmd writes one element per object with its
//! properties as attributes; `/config` adds the object's configuration as
//! child elements:
//!
//! ```xml
//! <appcmd>
//!   <APPPOOL APPPOOL.NAME="ApiPool" PipelineMode="Integrated" RuntimeVersion="" state="Started">
//!     <add name="ApiPool" startMode="AlwaysRunning">
//!       <processModel identityType="ApplicationPoolIdentity" />
//!     </add>
//!   </APPPOOL>
//! </appcmd>
//! ```

use std::collections::HashMap;

use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};

use crate::{App, Binding, Pool, Site, State, VirtualDir};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "could not read appcmd output: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

/// One top-level object: its attributes, and the attributes of its child
/// elements as `child.attribute` (first occurrence wins).
type Record = HashMap<String, String>;

fn add_attrs(e: &BytesStart, prefix: &str, rec: &mut Record) -> Result<(), ParseError> {
    for a in e.attributes() {
        let a = a.map_err(|e| ParseError(e.to_string()))?;
        let key = String::from_utf8_lossy(a.key.as_ref()).into_owned();
        // `/config:*` prints the passwords of pools and virtual directories
        // that run as a named account, in clear text: never keep them.
        if key.eq_ignore_ascii_case("password") {
            continue;
        }
        let value = a.unescape_value().map_err(|e| ParseError(e.to_string()))?.into_owned();
        rec.entry(format!("{prefix}{key}")).or_insert(value);
    }
    Ok(())
}

fn records(xml: &str, tag: &str) -> Result<Vec<Record>, ParseError> {
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    // The object being read and how deep inside it we are.
    let mut current: Option<(Record, usize)> = None;
    loop {
        let event = reader.read_event().map_err(|e| ParseError(e.to_string()))?;
        match (&mut current, event) {
            (None, Event::Empty(e)) if e.name().as_ref() == tag.as_bytes() => {
                let mut rec = Record::new();
                add_attrs(&e, "", &mut rec)?;
                out.push(rec);
            }
            (None, Event::Start(e)) if e.name().as_ref() == tag.as_bytes() => {
                let mut rec = Record::new();
                add_attrs(&e, "", &mut rec)?;
                current = Some((rec, 1));
            }
            (Some((rec, depth)), Event::Start(e)) => {
                *depth += 1;
                let prefix = format!("{}.", String::from_utf8_lossy(e.local_name().as_ref()));
                add_attrs(&e, &prefix, rec)?;
            }
            (Some((rec, _)), Event::Empty(e)) => {
                let prefix = format!("{}.", String::from_utf8_lossy(e.local_name().as_ref()));
                add_attrs(&e, &prefix, rec)?;
            }
            (Some((_, depth)), Event::End(_)) => {
                *depth -= 1;
                if *depth == 0 {
                    out.push(current.take().unwrap().0);
                }
            }
            (_, Event::Eof) => break,
            _ => {}
        }
    }
    Ok(out)
}

fn get(r: &Record, keys: &[&str]) -> String {
    keys.iter().find_map(|k| r.get(*k)).cloned().unwrap_or_default()
}

fn opt(r: &Record, key: &str) -> Option<String> {
    r.get(key).cloned()
}

fn flag(r: &Record, key: &str) -> Option<bool> {
    r.get(key).and_then(|v| match v.to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

pub(crate) fn pools(xml: &str) -> Result<Vec<Pool>, ParseError> {
    Ok(records(xml, "APPPOOL")?
        .into_iter()
        .map(|r| Pool {
            name: get(&r, &["APPPOOL.NAME", "add.name"]),
            state: State::parse(&get(&r, &["state"])),
            runtime: get(&r, &["RuntimeVersion", "add.managedRuntimeVersion"]),
            pipeline: get(&r, &["PipelineMode", "add.managedPipelineMode"]),
            identity_type: match get(&r, &["processModel.identityType"]) {
                s if s.is_empty() => "ApplicationPoolIdentity".into(),
                s => s,
            },
            user_name: get(&r, &["processModel.userName"]),
            start_mode: match get(&r, &["add.startMode"]) {
                s if s.is_empty() => "OnDemand".into(),
                s => s,
            },
            idle_timeout: opt(&r, "processModel.idleTimeout"),
            recycle_time: opt(&r, "periodicRestart.time"),
            enable_32bit: flag(&r, "add.enable32BitAppOnWin64"),
            auto_start: flag(&r, "add.autoStart"),
            pids: Vec::new(),
        })
        .filter(|p| !p.name.is_empty())
        .collect())
}

pub(crate) fn pool_states(xml: &str) -> Result<Vec<(String, State)>, ParseError> {
    Ok(records(xml, "APPPOOL")?
        .into_iter()
        .map(|r| (get(&r, &["APPPOOL.NAME"]), State::parse(&get(&r, &["state"]))))
        .collect())
}

pub(crate) fn sites(xml: &str) -> Result<Vec<Site>, ParseError> {
    Ok(records(xml, "SITE")?
        .into_iter()
        .map(|r| Site {
            name: get(&r, &["SITE.NAME"]),
            id: get(&r, &["SITE.ID"]).parse().unwrap_or(0),
            state: State::parse(&get(&r, &["state"])),
            bindings: get(&r, &["bindings"]).split(',').filter_map(Binding::parse).collect(),
        })
        .filter(|s| !s.name.is_empty())
        .collect())
}

pub(crate) fn site_states(xml: &str) -> Result<Vec<(String, State)>, ParseError> {
    Ok(records(xml, "SITE")?
        .into_iter()
        .map(|r| (get(&r, &["SITE.NAME"]), State::parse(&get(&r, &["state"]))))
        .collect())
}

/// Applications, each with the physical path of its root virtual directory.
pub(crate) fn apps(apps_xml: &str, vdirs_xml: &str) -> Result<Vec<App>, ParseError> {
    let vdirs = records(vdirs_xml, "VDIR")?;
    Ok(records(apps_xml, "APP")?
        .into_iter()
        .filter_map(|r| {
            let full = get(&r, &["APP.NAME"]); // "Api/v1" or "Default Web Site/"
            let site = match get(&r, &["SITE.NAME"]) {
                s if s.is_empty() => full.split('/').next()?.to_string(),
                s => s,
            };
            let path = match get(&r, &["path"]) {
                p if !p.is_empty() => p,
                _ => {
                    let rest = full.strip_prefix(&site).unwrap_or("/");
                    if rest.is_empty() { "/".into() } else { rest.to_string() }
                }
            };
            // The app's root vdir: same APP.NAME, path "/".
            let physical_path = vdirs
                .iter()
                .find(|v| get(v, &["APP.NAME"]) == full && matches!(get(v, &["path"]).as_str(), "/" | ""))
                .map(|v| get(v, &["physicalPath"]))
                .unwrap_or_default();
            Some(App {
                site,
                path,
                pool: get(&r, &["APPPOOL.NAME"]),
                physical_path,
                preload: flag(&r, "application.preloadEnabled"),
            })
        })
        .collect())
}

/// Virtual directories other than an application's root (`path` not `/`).
pub(crate) fn virtual_dirs(xml: &str) -> Result<Vec<VirtualDir>, ParseError> {
    Ok(records(xml, "VDIR")?
        .into_iter()
        .filter_map(|r| {
            let path = get(&r, &["path"]);
            (!matches!(path.as_str(), "" | "/")).then(|| VirtualDir {
                app: get(&r, &["APP.NAME"]),
                path,
                physical_path: get(&r, &["physicalPath"]),
            })
        })
        .collect())
}

pub(crate) fn worker_processes(xml: &str) -> Result<Vec<(u32, String)>, ParseError> {
    Ok(records(xml, "WP")?
        .into_iter()
        .filter_map(|r| Some((get(&r, &["WP.NAME"]).parse().ok()?, get(&r, &["APPPOOL.NAME"]))))
        .collect())
}
