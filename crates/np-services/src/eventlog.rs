//! Reading the Windows event log (`wevtutil qe`), fast on a busy server:
//! the filters (provider, event IDs, time, and the values an entry must
//! carry) go into the query itself, so Windows reads and renders only the
//! matching entries, newest first, and stops at a count; several queries run
//! at once.

use crate::diagnose::{Event, parse_events};

/// One query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// `System`, `Application`.
    pub log: &'static str,
    /// An XPath event filter.
    pub xpath: String,
    /// At most this many, newest first.
    pub count: u32,
    /// With each entry's message as Windows renders it. Slower (the message
    /// files of every provider are loaded); without it, `text` is empty and
    /// the caller describes the entry itself.
    pub rendered: bool,
}

impl Query {
    pub fn rendered(log: &'static str, xpath: String, count: u32) -> Self {
        Self { log, xpath, count, rendered: true }
    }
    pub fn raw(log: &'static str, xpath: String, count: u32) -> Self {
        Self { log, xpath, count, rendered: false }
    }

    /// The `wevtutil` arguments.
    pub fn args(&self) -> Vec<String> {
        vec![
            "qe".into(),
            self.log.into(),
            format!("/q:{}", self.xpath),
            format!("/c:{}", self.count),
            "/rd:true".into(),
            format!("/f:{}", if self.rendered { "RenderedXml" } else { "xml" }),
        ]
    }
}

/// Run the queries at the same time; the results in the same order. Empty
/// on other systems.
pub fn run(queries: Vec<Query>) -> Vec<Vec<Event>> {
    if !cfg!(windows) {
        return queries.iter().map(|_| Vec::new()).collect();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = queries
            .iter()
            .map(|q| {
                scope.spawn(move || {
                    crate::command("wevtutil")
                        .args(q.args())
                        .output()
                        .map(|o| parse_events(&String::from_utf8_lossy(&o.stdout)))
                        .unwrap_or_default()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    })
}

/// `TimeCreated[timediff(@SystemTime) <= ms]`: the last `ms` milliseconds.
pub fn within(ms: u64) -> String {
    format!("TimeCreated[timediff(@SystemTime) <= {ms}]")
}

/// A value quoted for XPath, or `None` when it holds both quote kinds.
pub fn quote(value: &str) -> Option<String> {
    if !value.contains('\'') {
        Some(format!("'{value}'"))
    } else if !value.contains('"') {
        Some(format!("\"{value}\""))
    } else {
        None
    }
}

/// `EventData[Data='a' or Data='b']`: an entry carrying any of `values` as
/// one of its values (exactly). `None` when none can be quoted.
pub fn about_any(values: &[&str]) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for v in values.iter().filter(|v| !v.is_empty()) {
        if let Some(q) = quote(v)
            && !seen.contains(&q)
        {
            seen.push(q);
        }
    }
    if seen.is_empty() {
        return None;
    }
    Some(format!("EventData[{}]", seen.iter().map(|q| format!("Data={q}")).collect::<Vec<_>>().join(" or ")))
}

/// `EventData[Data[@Name='AppPoolID']='Api']`: a named value equal to `value`.
pub fn data_named(name: &str, value: &str) -> Option<String> {
    Some(format!("EventData[Data[@Name='{name}']={}]", quote(value)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_go_into_the_query() {
        assert_eq!(about_any(&["My Svc", "mysvc", ""]).unwrap(), "EventData[Data='My Svc' or Data='mysvc']");
        assert_eq!(about_any(&["it's"]).unwrap(), "EventData[Data=\"it's\"]");
        assert_eq!(about_any(&["a'b\"c"]), None);
        assert_eq!(data_named("AppPoolID", "ApiPool").unwrap(), "EventData[Data[@Name='AppPoolID']='ApiPool']");
        let q = Query::raw("System", "*[System[EventID=5002]]".into(), 50);
        assert_eq!(q.args(), ["qe", "System", "/q:*[System[EventID=5002]]", "/c:50", "/rd:true", "/f:xml"]);
    }

    #[test]
    fn named_values_are_kept() {
        let xml = "<Event xmlns='x'><System><Provider Name='Microsoft-Windows-WAS'/><EventID Qualifiers='32768'>5009</EventID><Level>3</Level><TimeCreated SystemTime='2026-11-26T18:15:45.5067621Z'/></System><EventData><Data Name='AppPoolID'>NpCapPool</Data><Data Name='ProcessID'>9212</Data><Data Name='ExitCode'>fffffffe</Data></EventData></Event>";
        let e = &parse_events(xml)[0];
        assert_eq!(e.id, 5009);
        assert_eq!(e.get("apppoolid"), Some("NpCapPool"));
        assert_eq!(e.get("ExitCode"), Some("fffffffe"));
        assert_eq!(e.date, "2026-11-26 18:15:45 UTC");
    }
}
