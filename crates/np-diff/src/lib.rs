//! Comparing two versions of a file.
//!
//! * [`line_diff`]: classic line diff, with per-row marks for painting two
//!   editors side by side and a list of hunks to jump between.
//! * [`structural_diff`]: compares configuration *keys*, ignoring order,
//!   whitespace and formatting, so "the whole appsettings changed" turns into
//!   the three settings that actually differ.

use std::{collections::HashMap, ops::Range};

use np_formats::{Entry, Issue, json, xml};
use similar::{DiffTag, TextDiff};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowMark {
    Same,
    /// Only on the left: removed.
    Removed,
    /// Only on the right: added.
    Added,
    /// Present on both sides but different.
    Modified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub left: Range<usize>,
    pub right: Range<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct LineDiff {
    pub left_marks: Vec<RowMark>,
    pub right_marks: Vec<RowMark>,
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
}

impl LineDiff {
    pub fn is_identical(&self) -> bool {
        self.hunks.is_empty()
    }
}

fn line_count(text: &str) -> usize {
    // An editor shows one more row than there are newlines.
    text.matches('\n').count() + 1
}

pub fn line_diff(left: &str, right: &str) -> LineDiff {
    let diff = TextDiff::configure()
        .algorithm(similar::Algorithm::Patience)
        .timeout(std::time::Duration::from_secs(2))
        .diff_lines(left, right);
    let mut out = LineDiff {
        left_marks: vec![RowMark::Same; line_count(left)],
        right_marks: vec![RowMark::Same; line_count(right)],
        ..Default::default()
    };
    for op in diff.ops() {
        let (tag, l, r) = op.as_tag_tuple();
        let (lmark, rmark) = match tag {
            DiffTag::Equal => continue,
            DiffTag::Delete => (RowMark::Removed, RowMark::Same),
            DiffTag::Insert => (RowMark::Same, RowMark::Added),
            DiffTag::Replace => (RowMark::Modified, RowMark::Modified),
        };
        for row in l.clone() {
            if let Some(m) = out.left_marks.get_mut(row) {
                *m = lmark;
            }
        }
        for row in r.clone() {
            if let Some(m) = out.right_marks.get_mut(row) {
                *m = rmark;
            }
        }
        out.removed += l.len();
        out.added += r.len();
        // Merge hunks that touch.
        if let Some(last) = out.hunks.last_mut()
            && last.left.end >= l.start
            && last.right.end >= r.start
        {
            last.left.end = l.end.max(last.left.end);
            last.right.end = r.end.max(last.right.end);
            continue;
        }
        out.hunks.push(Hunk { left: l, right: r });
    }
    out
}

/// A unified diff, for copying into a ticket or chat.
pub fn unified(left: &str, right: &str, left_name: &str, right_name: &str) -> String {
    TextDiff::from_lines(left, right)
        .unified_diff()
        .context_radius(3)
        .header(left_name, right_name)
        .to_string()
}

/// A unified patch with the whole file as context, so a patch viewer can show
/// (and fold) every line. Returns `None` when the texts are identical.
pub fn full_context_patch(left: &str, right: &str, file_name: &str) -> Option<String> {
    if left == right {
        return None;
    }
    full_context_patch_and_words(left, right, file_name).map(|(patch, _)| patch)
}

/// The words that differ inside one edited line, as byte ranges on each side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordChange {
    /// 0-based line numbers.
    pub left_line: usize,
    pub right_line: usize,
    pub left: Vec<Range<usize>>,
    pub right: Vec<Range<usize>>,
}

/// Lines sharing less than this much are shown as whole-line changes: marking
/// nearly every word says nothing.
const MIN_WORD_SIMILARITY: f32 = 0.25;

/// Lines longer than this are not compared word by word.
const MAX_WORD_LINE: usize = 4000;

/// The changed words of each edited line: every removed line paired with the
/// added line that replaces it, in order, as [`full_context_patch`] (and a
/// patch viewer) pairs them. `false` → `true` marks the two words; `db-a` →
/// `db-b` marks only `a` and `b`.
pub fn changed_words(left: &str, right: &str) -> Vec<WordChange> {
    words_of(&TextDiff::from_lines(left, right), left, right)
}

/// [`full_context_patch`] and [`changed_words`] from one line diff.
pub fn full_context_patch_and_words(left: &str, right: &str, file_name: &str) -> Option<(String, Vec<WordChange>)> {
    if left == right {
        return None;
    }
    let name: String = file_name
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .collect();
    let radius = left.lines().count().max(right.lines().count()) + 1;
    let diff = TextDiff::from_lines(left, right);
    let patch = diff
        .unified_diff()
        .context_radius(radius)
        .header(&format!("a/{name}"), &format!("b/{name}"))
        .to_string();
    let words = words_of(&diff, left, right);
    Some((patch, words))
}

fn words_of(diff: &TextDiff<'_, '_, '_, str>, left: &str, right: &str) -> Vec<WordChange> {
    let (old, new): (Vec<&str>, Vec<&str>) = (
        left.split_inclusive('\n').collect(),
        right.split_inclusive('\n').collect(),
    );
    let mut out = Vec::new();
    for op in diff.ops() {
        if op.tag() != DiffTag::Replace {
            continue;
        }
        let (o, n) = (op.old_range(), op.new_range());
        for (l, r) in o.zip(n) {
            let (Some(a), Some(b)) = (old.get(l), new.get(r)) else {
                continue;
            };
            let (a, b) = (a.trim_end_matches(['\n', '\r']), b.trim_end_matches(['\n', '\r']));
            if a.len() > MAX_WORD_LINE || b.len() > MAX_WORD_LINE {
                continue;
            }
            let (lr, rr) = changed_runs(a, b);
            if !lr.is_empty() || !rr.is_empty() {
                out.push(WordChange { left_line: l, right_line: r, left: lr, right: rr });
            }
        }
    }
    out
}

/// Byte ranges that differ between two one-line texts, on each side, at word
/// granularity. Runs separated only by whitespace merge into one; whitespace
/// alone never counts as a change. Empty when the texts have too little in
/// common for word marks to help.
pub fn changed_runs(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old.len() > MAX_WORD_LINE || new.len() > MAX_WORD_LINE {
        return (Vec::new(), Vec::new());
    }
    let diff = TextDiff::from_unicode_words(old, new);
    if diff.ratio() < MIN_WORD_SIMILARITY {
        return (Vec::new(), Vec::new());
    }
    fn push(runs: &mut Vec<Range<usize>>, range: Range<usize>, text: &str) {
        if text[range.clone()].trim().is_empty() {
            return;
        }
        if let Some(last) = runs.last_mut()
            && text[last.end..range.start].trim().is_empty()
        {
            last.end = range.end;
            return;
        }
        runs.push(range);
    }
    let (mut l, mut r) = (Vec::new(), Vec::new());
    let (mut lo, mut ro) = (0usize, 0usize);
    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            similar::ChangeTag::Equal => {
                lo += len;
                ro += len;
            }
            similar::ChangeTag::Delete => {
                push(&mut l, lo..lo + len, old);
                lo += len;
            }
            similar::ChangeTag::Insert => {
                push(&mut r, ro..ro + len, new);
                ro += len;
            }
        }
    }
    // Every word changed on both sides: the line colour already says so.
    let covers = |runs: &[Range<usize>], text: &str| {
        let t = text.trim();
        runs.len() == 1 && text[runs[0].clone()].trim() == t
    };
    if covers(&l, old) && covers(&r, new) {
        return (Vec::new(), Vec::new());
    }
    (l, r)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Structure {
    Json,
    Xml,
    Yaml,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Added {
        path: String,
        new: String,
        new_line: usize,
    },
    Removed {
        path: String,
        old: String,
        old_line: usize,
    },
    Changed {
        path: String,
        old: String,
        new: String,
        old_line: usize,
        new_line: usize,
    },
}

impl Change {
    pub fn path(&self) -> &str {
        match self {
            Change::Added { path, .. }
            | Change::Removed { path, .. }
            | Change::Changed { path, .. } => path,
        }
    }
}

/// Which side failed to parse.
#[derive(Clone, Debug)]
pub enum StructuralError {
    Left(Issue),
    Right(Issue),
}

/// Compare configuration keys. JSON keys compare case-insensitively, as .NET
/// configuration does; XML paths compare exactly.
pub fn structural_diff(
    kind: Structure,
    left: &str,
    right: &str,
) -> Result<Vec<Change>, StructuralError> {
    let flatten = |s: &str| match kind {
        Structure::Json => json::flatten(s),
        Structure::Xml => xml::flatten(s),
        Structure::Yaml => np_formats::yaml::flatten(s),
    };
    let old = flatten(left).map_err(StructuralError::Left)?;
    let new = flatten(right).map_err(StructuralError::Right)?;
    Ok(compare_entries(&old, &new, kind == Structure::Json))
}

pub fn compare_entries(old: &[Entry], new: &[Entry], case_insensitive: bool) -> Vec<Change> {
    let key = |p: &str| {
        if case_insensitive {
            p.to_lowercase()
        } else {
            p.to_string()
        }
    };
    // Last one wins for duplicate keys, matching how .NET binds them.
    let old_map: HashMap<String, &Entry> = old.iter().map(|e| (key(&e.path), e)).collect();
    let new_map: HashMap<String, &Entry> = new.iter().map(|e| (key(&e.path), e)).collect();

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for e in new {
        let k = key(&e.path);
        if !seen.insert(k.clone()) {
            continue;
        }
        let e = new_map[&k];
        match old_map.get(&k) {
            None => out.push(Change::Added {
                path: e.path.clone(),
                new: e.value.clone(),
                new_line: e.line,
            }),
            Some(o) if o.value != e.value => out.push(Change::Changed {
                path: e.path.clone(),
                old: o.value.clone(),
                new: e.value.clone(),
                old_line: o.line,
                new_line: e.line,
            }),
            Some(_) => {}
        }
    }
    let mut seen_old = std::collections::HashSet::new();
    for e in old {
        let k = key(&e.path);
        if new_map.contains_key(&k) || !seen_old.insert(k.clone()) {
            continue;
        }
        let e = old_map[&k];
        out.push(Change::Removed {
            path: e.path.clone(),
            old: e.value.clone(),
            old_line: e.line,
        });
    }
    out
}

/// Case-insensitive wildcard match for ignore rules: `*` matches any run of
/// characters, everything else is literal. `ConnectionStrings:*`,
/// `*:Password`, `Logging:LogLevel:Default`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_lowercase().chars().collect();
    let s: Vec<char> = path.to_lowercase().chars().collect();
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while si < s.len() {
        if pi < p.len() && p[pi] != '*' && p[pi] == s[si] {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Whether a key path or value probably holds a secret, so the UI can mask it
/// when the screen is shared.
pub fn looks_secret(path: &str, value: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    const KEYS: [&str; 9] = [
        "password",
        "pwd",
        "secret",
        "token",
        "apikey",
        "api_key",
        "clientsecret",
        "privatekey",
        "connectionstring",
    ];
    KEYS.iter().any(|k| p.contains(k))
        || p.starts_with("connectionstrings")
        || p.contains("/connectionstrings/")
        || v.contains("password=")
        || v.contains("pwd=")
        || v.contains("accountkey=")
        || v.contains("sharedaccesskey=")
}

/// `value` (at `path`) with its secrets hidden. A connection string keeps
/// everything but its secrets (`Server=sql01;Password=••••`), so two
/// environments can still be told apart; anything else is hidden whole.
pub fn mask_value(path: &str, value: &str) -> String {
    let p = path.to_ascii_lowercase();
    // `<add name=… connectionString=… providerName=…>`: only the string
    // itself can hold a secret.
    if p.contains("connectionstrings/") && p.ends_with("/@providername") {
        return value.to_string();
    }
    let named_secret = ["password", "pwd", "secret", "token", "apikey", "api_key", "privatekey"]
        .iter()
        .any(|k| p.contains(k));
    if !named_secret
        && np_formats::connstr::looks_like(path, value)
        && let Some(m) = np_formats::connstr::mask(value)
    {
        return m;
    }
    mask(value)
}

pub fn mask(value: &str) -> String {
    if value.is_empty() {
        String::new()
    } else {
        "••••••".to_string()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn changed_words_mark_only_what_differs() {
        let a = "<aspNetCore stdoutLogEnabled=\"false\" hostingModel=\"inprocess\" />\n<same />\n";
        let b = "<aspNetCore stdoutLogEnabled=\"true\" hostingModel=\"outofprocess\" />\n<same />\n";
        let w = super::changed_words(a, b);
        assert_eq!(w.len(), 1);
        let (l, r) = (&w[0].left, &w[0].right);
        let at = |t: &str, rs: &[std::ops::Range<usize>]| rs.iter().map(|x| t[x.clone()].to_string()).collect::<Vec<_>>();
        assert_eq!(at(a, l), ["false", "inprocess"]);
        assert_eq!(at(b, r), ["true", "outofprocess"]);
        let (l, r) = super::changed_runs("Server=db-a;Database=Shop", "Server=db-b;Database=Shop");
        assert_eq!((&"Server=db-a;Database=Shop"[l[0].clone()], &"Server=db-b;Database=Shop"[r[0].clone()]), ("a", "b"));
        // Nothing in common: no word marks, the line colour says it all.
        assert_eq!(super::changed_runs("alpha beta", "gamma delta"), (vec![], vec![]));
        // Added or removed lines are not paired.
        assert!(super::changed_words("x\n", "x\ny\n").is_empty());
    }

    use super::*;

    #[test]
    fn line_marks() {
        let d = line_diff("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(d.left_marks[1], RowMark::Modified);
        assert_eq!(d.right_marks[1], RowMark::Modified);
        assert_eq!(d.right_marks[3], RowMark::Added);
        assert_eq!(d.left_marks[0], RowMark::Same);
        assert_eq!(d.hunks.len(), 2);
        assert!(line_diff("x", "x").is_identical());
    }

    #[test]
    fn structural_json_ignores_order_and_formatting() {
        let old = r#"{"Logging":{"LogLevel":{"Default":"Warning"}},"AllowedHosts":"*","Old":1}"#;
        let new = "{\n  // reordered and reformatted\n  \"allowedHosts\": \"*\",\n  \"Logging\": { \"LogLevel\": { \"Default\": \"Information\" } },\n  \"New\": true,\n}";
        let changes = structural_diff(Structure::Json, old, new).unwrap();
        assert_eq!(changes.len(), 3, "{changes:#?}");
        assert!(matches!(&changes[0], Change::Changed { path, old, new, .. }
            if path == "Logging:LogLevel:Default" && old == "Warning" && new == "Information"));
        assert!(matches!(&changes[1], Change::Added { path, .. } if path == "New"));
        assert!(matches!(&changes[2], Change::Removed { path, .. } if path == "Old"));
    }

    #[test]
    fn structural_xml() {
        let old = "<configuration><appSettings><add key=\"Env\" value=\"Staging\"/><add key=\"X\" value=\"1\"/></appSettings></configuration>";
        let new = "<configuration>\n  <appSettings>\n    <add key=\"X\" value=\"1\"/>\n    <add key=\"Env\" value=\"Prod\"/>\n  </appSettings>\n</configuration>";
        let changes = structural_diff(Structure::Xml, old, new).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].path(),
            "configuration/appSettings/add[@key=Env]/@value"
        );
    }

    #[test]
    fn globs() {
        assert!(glob_match(
            "ConnectionStrings:*",
            "connectionstrings:Default"
        ));
        assert!(glob_match("*:Password", "Db:Password"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match(
            "Logging:LogLevel:Default",
            "logging:loglevel:default"
        ));
        assert!(!glob_match(
            "Logging:*:Default",
            "Logging:LogLevel:Microsoft"
        ));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b", "ac"));
    }

    #[test]
    fn secrets() {
        assert!(looks_secret("ConnectionStrings:Default", "Server=x"));
        assert!(looks_secret("Jwt:Secret", "abc"));
        assert!(looks_secret("x", "Server=.;User Id=sa;Password=p"));
        assert_eq!(
            mask_value("ConnectionStrings:Main", "Server=.;User Id=sa;Password=\"p;q\""),
            "Server=.;User Id=sa;Password=••••"
        );
        assert_eq!(mask_value("ConnectionStrings:Main", "Server=.;Password=p;q"), "••••••");
        assert_eq!(mask_value("Auth:ApiKey", "a=b;c=d"), "••••••");
        assert_eq!(
            mask_value("configuration/connectionStrings/add[@name=M]/@providerName", "System.Data.SqlClient"),
            "System.Data.SqlClient"
        );
        assert!(!looks_secret("Logging:LogLevel:Default", "Warning"));
    }
}
