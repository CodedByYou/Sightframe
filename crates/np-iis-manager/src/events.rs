//! An application pool's history from the System event log: recycles and
//! why, worker processes that crashed or stopped answering, and rapid-fail
//! protection stopping the pool. Read with the pool's name in the query
//! (the Windows Process Activation Service names it in `AppPoolID`), without
//! Windows rendering the messages (the slow part on a busy server): each
//! entry is described here from its ID and values.

use np_services::diagnose::Event;
use np_services::eventlog::{Query, data_named, run, within};

use crate::run::Source;

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Recycle,
    /// The worker process ended unexpectedly (5009) or lost its connection
    /// to WAS (5011): a crash, or something killed it.
    Crash,
    /// It stopped answering WAS's health pings (5010).
    Hung,
    /// Rapid-fail protection stopped the pool after repeated failures (5002).
    Stopped,
    /// It did not shut down in time (5013).
    SlowShutdown,
    /// Shut down after being idle (5186): normal.
    Idle,
    /// The pool could not start a worker process at all (5021, 5059).
    CannotStart,
    Other,
}

/// One entry, described.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolEvent {
    /// `2026-11-26 18:15:37 UTC`.
    pub date: String,
    pub id: u32,
    pub kind: Kind,
    /// One sentence.
    pub text: String,
    pub pid: Option<u32>,
    pub exit_code: Option<u32>,
}

/// The source the events come from.
pub const PROVIDER: &str = "Microsoft-Windows-WAS";

/// Describe a WAS entry.
pub fn describe(e: &Event) -> PoolEvent {
    let pid = e.get("ProcessID").and_then(|p| p.trim().parse().ok());
    let exit_code = e.get("ExitCode").and_then(|c| u32::from_str_radix(c.trim().trim_start_matches("0x"), 16).ok());
    let recycle = |why: &str| (Kind::Recycle, format!("Recycled: {why}"));
    let (kind, text) = match e.id {
        5074 => recycle("its regular time interval came up"),
        5075 => recycle("it served its request limit"),
        5076 => recycle("a scheduled recycle time"),
        5077 => recycle("its virtual memory limit"),
        5078 => recycle("an ISAPI extension reported itself unhealthy"),
        5079 => recycle("requested by an administrator (or a tool)"),
        5080 => recycle("its configuration changed (or a web.config / bin change restarted it)"),
        5117 => recycle("its private memory limit"),
        5009 => (
            Kind::Crash,
            match exit_code {
                Some(c) => format!("The worker process ended unexpectedly (exit code 0x{c:08X})"),
                None => "The worker process ended unexpectedly".to_string(),
            },
        ),
        5011 => (Kind::Crash, "The worker process lost its connection to IIS (it crashed or was killed)".to_string()),
        5010 => (Kind::Hung, "The worker process stopped answering IIS's health check and was replaced".to_string()),
        5002 => (Kind::Stopped, "Rapid-fail protection stopped the pool after repeated failures: the site answers 503 until it is started again".to_string()),
        5013 => (Kind::SlowShutdown, "The worker process did not shut down in time and was ended".to_string()),
        5186 => (Kind::Idle, "Shut down after being idle (the pool's idle time-out)".to_string()),
        5021 => (Kind::CannotStart, "The pool's identity is invalid (user name or password) and it cannot start".to_string()),
        5059 => (Kind::CannotStart, "The pool was disabled: IIS could not start a worker process for it".to_string()),
        id => (Kind::Other, format!("IIS event {id} (see the System log in Event Viewer)")),
    };
    PoolEvent { date: e.date.clone(), id: e.id, kind, text, pid, exit_code }
}

/// The WAS entries for `pool`, newest first.
pub fn events_from(entries: &[Event], pool: &str) -> Vec<PoolEvent> {
    let mut out: Vec<PoolEvent> = entries
        .iter()
        .filter(|e| e.source == PROVIDER && e.get("AppPoolID").is_some_and(|p| p.eq_ignore_ascii_case(pool)))
        .map(describe)
        .collect();
    out.sort_by(|a, b| b.date.cmp(&a.date));
    out
}

/// The pool's entries over the last `days` days (the demo: its `events.xml`,
/// any age).
pub fn pool_events(source: &Source, pool: &str, days: u32) -> Vec<PoolEvent> {
    match source {
        Source::Fixtures(dir) => {
            let xml = std::fs::read_to_string(dir.join("events.xml")).unwrap_or_default();
            events_from(&np_services::diagnose::parse_events(&xml), pool)
        }
        Source::Appcmd => {
            let Some(about) = data_named("AppPoolID", pool) else { return Vec::new() };
            let q = Query::raw(
                "System",
                format!("*[System[Provider[@Name='{PROVIDER}'] and {}] and {about}]", within(u64::from(days) * 86_400_000)),
                100,
            );
            let entries = run(vec![q]).into_iter().next().unwrap_or_default();
            events_from(&entries, pool)
        }
    }
}

/// One line on what the events add up to.
pub fn summary(events: &[PoolEvent]) -> String {
    if events.is_empty() {
        return "Nothing logged: no recycles, crashes or stops.".into();
    }
    let count = |k: Kind| events.iter().filter(|e| e.kind == k).count();
    let mut parts = Vec::new();
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    if count(Kind::Crash) > 0 {
        parts.push(plural(count(Kind::Crash), "crash", "crashes"));
    }
    if count(Kind::Hung) > 0 {
        parts.push(plural(count(Kind::Hung), "hang", "hangs"));
    }
    if count(Kind::Recycle) > 0 {
        parts.push(plural(count(Kind::Recycle), "recycle", "recycles"));
    }
    if count(Kind::CannotStart) > 0 {
        parts.push(plural(count(Kind::CannotStart), "failure to start", "failures to start"));
    }
    let mut s = if parts.is_empty() { "Only routine entries".to_string() } else { parts.join(", ") };
    if let Some(stop) = events.iter().find(|e| e.kind == Kind::Stopped) {
        s.push_str(&format!("; rapid-fail protection stopped the pool at {}", stop.date));
    }
    s.push('.');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAS: &str = include_str!("../tests/fixtures/demo/events.xml");

    #[test]
    fn a_pools_story_from_the_captured_events() {
        let all = np_services::diagnose::parse_events(WAS);
        let ev = events_from(&all, "ApiPool");
        assert!(!ev.is_empty());
        assert!(ev.windows(2).all(|w| w[0].date >= w[1].date), "newest first");
        let crash = ev.iter().find(|e| e.id == 5009).unwrap();
        assert_eq!(crash.kind, Kind::Crash);
        assert!(crash.exit_code.is_some());
        assert!(crash.pid.is_some());
        assert!(ev.iter().any(|e| e.id == 5079 && e.text.contains("administrator")));
        let s = summary(&ev);
        assert!(s.contains("crashes") && s.contains("rapid-fail"), "{s}");
        // Another pool's entries stay out.
        assert!(events_from(&all, "ReportsPool").iter().all(|e| e.id != 5002));
        assert_eq!(summary(&[]), "Nothing logged: no recycles, crashes or stops.");
    }
}
