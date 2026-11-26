//! Connection strings (`Server=sql01;Database=App;Password="a;b"`).
//!
//! Read exactly the way .NET reads them (`DbConnectionStringBuilder`, whose
//! parser SqlClient, Npgsql and the Azure SDKs share), change one setting
//! without touching the rest of the text, quote a value only when it has to
//! be, and explain mistakes in plain words.
//!
//! Two layers of escaping meet in a config file: the connection string's own
//! (`;` inside a value needs quotes, a quote inside quotes is doubled) and the
//! file's (JSON `\\` and `\"`, XML `&amp;` and `&quot;`). This module handles
//! the first; [`json_string`], [`xml_attr`] and the `decode_*` functions handle
//! the second, keeping a map from each decoded byte back to the file so
//! problems are underlined in the right place.

use std::ops::Range;

use crate::{Entry, Issue, LineIndex, Related, Severity};

/// One `key=value` setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The key as .NET reads it: trimmed, `==` read as `=`. Case is kept
    /// (keys are compared without case).
    pub key: String,
    /// The value as .NET reads it: quotes removed, `""` read as `"`.
    pub value: String,
    /// `Key=` with nothing after it: .NET leaves the setting out.
    pub empty: bool,
    /// Whether the value was written in quotes.
    pub quoted: bool,
    /// The whole `key=value` text (without the `;`).
    pub range: Range<usize>,
    pub key_range: Range<usize>,
    /// The value as written, quotes included. For `Key=`, an empty range
    /// right after the `=`.
    pub value_range: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Text with no `=` (often the rest of a password that has a `;`).
    NoEquals,
    /// `=value` with no key.
    EmptyKey,
    /// A quote that is never closed.
    Unclosed(char),
    /// Something after the closing quote of a value.
    AfterQuote,
    /// A value without quotes that ends with `'` or `"`.
    EndsWithQuote(char),
    /// An invisible control character.
    Control(char),
    /// A control character inside a setting name (.NET's builder refuses
    /// it after reading the whole string: "Invalid keyword").
    KeyControl(char),
}

/// A place where .NET stops reading the string ("Format of the
/// initialization string does not conform to specification starting at
/// index N").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub kind: ErrorKind,
    /// The index .NET reports (in bytes here, UTF-16 units there).
    pub at: usize,
    /// What to underline.
    pub range: Range<usize>,
    /// The setting the error is in, when there is one.
    pub key: Option<String>,
}

/// A parsed connection string. Parsing goes on after an error (from the
/// next `;`), so every problem can be shown at once; .NET stops at the
/// first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnStr {
    pub parts: Vec<Part>,
    pub errors: Vec<SyntaxError>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum St {
    NothingYet,
    Key,
    KeyEqual,
    KeyEnd,
    Unquoted,
    Quoted(char),
    QuotedQuote(char),
    QuotedEnd,
    NullTerm,
}

/// Parse `s` the way .NET's `DbConnectionOptions.GetKeyValuePair` does
/// (non-ODBC rules).
pub fn parse(s: &str) -> ConnStr {
    if is_redis(s) {
        return parse_redis(s);
    }
    let mut out = ConnStr::default();
    let mut pos = 0;
    while pos < s.len() {
        match pair(s, pos) {
            Ok((part, next)) => {
                if let Some(p) = part {
                    out.parts.push(p);
                }
                if next <= pos {
                    break;
                }
                pos = next;
            }
            Err((err, resume)) => {
                out.errors.push(err);
                if resume <= pos {
                    break;
                }
                pos = resume;
            }
        }
    }
    out
}

/// StackExchange.Redis style: endpoints first (`host:6379`), then
/// comma-separated options (`password=…,ssl=True`), no `;`.
pub fn is_redis(s: &str) -> bool {
    let first = s.split(',').next().unwrap_or("");
    !s.contains(';') && s.contains(',') && !first.contains('=') && !first.trim().is_empty()
}

/// A Redis-style string: each endpoint is an "Endpoint" row, each option a
/// `key=value` row; ranges are into `s`, as for the other kind.
fn parse_redis(s: &str) -> ConnStr {
    let mut parts = Vec::new();
    let mut at = 0;
    for seg in s.split(',') {
        let start = at;
        at += seg.len() + 1;
        let t = seg.trim();
        if t.is_empty() {
            continue;
        }
        let s0 = start + (seg.len() - seg.trim_start().len());
        let range = s0..s0 + t.len();
        match t.find('=') {
            Some(i) => {
                let (k, rest) = (&t[..i], &t[i + 1..]);
                let v = rest.trim();
                let v0 = s0 + i + 1 + (rest.len() - rest.trim_start().len());
                parts.push(Part {
                    key: k.trim().to_string(),
                    value: v.to_string(),
                    empty: v.is_empty(),
                    quoted: false,
                    range,
                    key_range: s0..s0 + k.trim_end().len(),
                    value_range: v0..v0 + v.len(),
                });
            }
            None => parts.push(Part {
                key: "Endpoint".into(),
                value: t.to_string(),
                empty: false,
                quoted: false,
                range: range.clone(),
                key_range: s0..s0,
                value_range: range,
            }),
        }
    }
    ConnStr { parts, errors: Vec::new() }
}

/// Where to go on after an error at `i`: past the next `;`.
fn resume_after(s: &str, i: usize) -> usize {
    s[i..].find(';').map_or(s.len(), |r| i + r + 1)
}

/// End of the text before the next `;` (or the end), trailing spaces cut.
fn segment_end(s: &str, from: usize) -> usize {
    let end = s[from..].find(';').map_or(s.len(), |r| from + r);
    from + s[from..end].trim_end().len()
}

type PairResult = Result<(Option<Part>, usize), (SyntaxError, usize)>;

fn pair(s: &str, pos: usize) -> PairResult {
    let mut st = St::NothingYet;
    let mut start = pos;
    let mut buf = String::new();
    let mut key: Option<String> = None;
    let mut key_range = 0..0;
    let mut key_last = pos;
    let mut value: Option<String> = None;
    let mut value_start = pos;
    let mut value_last = pos;
    let mut quoted = false;
    let mut eq_end = pos;
    let mut cur = '\0';
    let mut end = s.len();
    let err = |kind, at: usize, range: Range<usize>, key: &Option<String>, resume: usize| {
        Err((
            SyntaxError {
                kind,
                at,
                range,
                key: key.clone(),
            },
            resume,
        ))
    };

    let mut iter = s[pos..].char_indices().map(|(i, c)| (pos + i, c));
    'outer: for (i, c) in iter.by_ref() {
        cur = c;
        let mut redo = true;
        while redo {
            redo = false;
            match st {
                St::NothingYet => {
                    if c == ';' || c.is_whitespace() {
                        continue 'outer;
                    }
                    if c == '\0' {
                        st = St::NullTerm;
                        continue 'outer;
                    }
                    if c.is_control() {
                        return err(
                            ErrorKind::Control(c),
                            start,
                            i..i + c.len_utf8(),
                            &None,
                            resume_after(s, i),
                        );
                    }
                    start = i;
                    if c != '=' {
                        st = St::Key;
                        key_last = i + c.len_utf8();
                    } else {
                        st = St::KeyEqual;
                        continue 'outer;
                    }
                }
                St::Key => {
                    if c == '=' {
                        st = St::KeyEqual;
                        eq_end = i + 1;
                        continue 'outer;
                    }
                    if c.is_control() && !c.is_whitespace() {
                        return err(
                            ErrorKind::Control(c),
                            start,
                            i..i + c.len_utf8(),
                            &None,
                            resume_after(s, i),
                        );
                    }
                    if !c.is_whitespace() {
                        key_last = i + c.len_utf8();
                    }
                }
                St::KeyEqual => {
                    if c == '=' {
                        st = St::Key;
                        key_last = i + 1;
                    } else {
                        let name = buf.trim().to_string();
                        if name.is_empty() {
                            let e = segment_end(s, start).max(i);
                            return err(
                                ErrorKind::EmptyKey,
                                start,
                                start..e,
                                &None,
                                resume_after(s, i),
                            );
                        }
                        key = Some(name);
                        key_range = start..key_last;
                        buf.clear();
                        st = St::KeyEnd;
                        redo = true;
                        continue;
                    }
                }
                St::KeyEnd => {
                    if c.is_whitespace() {
                        continue 'outer;
                    }
                    if c == '\'' || c == '"' {
                        st = St::Quoted(c);
                        value_start = i;
                        quoted = true;
                        continue 'outer;
                    }
                    if c == ';' || c == '\0' {
                        end = i;
                        break 'outer;
                    }
                    if c.is_control() {
                        return err(
                            ErrorKind::Control(c),
                            start,
                            i..i + c.len_utf8(),
                            &key,
                            resume_after(s, i),
                        );
                    }
                    st = St::Unquoted;
                    value_start = i;
                    value_last = i + c.len_utf8();
                }
                St::Unquoted => {
                    if c.is_whitespace() {
                        // kept unless trailing
                    } else if c.is_control() || c == ';' {
                        end = i;
                        break 'outer;
                    } else {
                        value_last = i + c.len_utf8();
                    }
                }
                St::Quoted(q) => {
                    if c == q {
                        st = St::QuotedQuote(q);
                        continue 'outer;
                    }
                    if c == '\0' {
                        return err(
                            ErrorKind::Unclosed(q),
                            start,
                            value_start..s.len(),
                            &key,
                            s.len(),
                        );
                    }
                }
                St::QuotedQuote(q) => {
                    if c == q {
                        st = St::Quoted(q);
                    } else {
                        value = Some(std::mem::take(&mut buf));
                        value_last = i;
                        st = St::QuotedEnd;
                        redo = true;
                        continue;
                    }
                }
                St::QuotedEnd => {
                    if c.is_whitespace() {
                        continue 'outer;
                    }
                    if c == ';' {
                        end = i;
                        break 'outer;
                    }
                    if c == '\0' {
                        st = St::NullTerm;
                        continue 'outer;
                    }
                    let e = segment_end(s, i);
                    return err(
                        ErrorKind::AfterQuote,
                        start,
                        i..e.max(i + c.len_utf8()),
                        &key,
                        resume_after(s, i),
                    );
                }
                St::NullTerm => {
                    if c == '\0' || c.is_whitespace() {
                        continue 'outer;
                    }
                    return err(
                        ErrorKind::Control('\0'),
                        i,
                        i..i + c.len_utf8(),
                        &key,
                        resume_after(s, i),
                    );
                }
            }
        }
        buf.push(c);
    }

    // Parser exit (end of string, or a `;` at `end`).
    match st {
        St::Key => {
            let e = segment_end(s, start);
            return err(ErrorKind::NoEquals, start, start..e, &None, resume_after(s, start));
        }
        St::Quoted(q) => {
            return err(ErrorKind::Unclosed(q), start, value_start..s.len(), &key, s.len());
        }
        St::KeyEqual => {
            let name = buf.trim().to_string();
            if name.is_empty() {
                let e = segment_end(s, start);
                return err(ErrorKind::EmptyKey, start, start..e, &None, resume_after(s, start));
            }
            key = Some(name);
            key_range = start..key_last;
        }
        St::Unquoted => {
            let v = buf.trim_end().to_string();
            if let Some(q) = v.chars().last().filter(|c| *c == '\'' || *c == '"') {
                return err(
                    ErrorKind::EndsWithQuote(q),
                    start,
                    value_start..value_last,
                    &key,
                    if end < s.len() { end + 1 } else { s.len() },
                );
            }
            value = Some(v);
        }
        St::QuotedQuote(_) => {
            value = Some(std::mem::take(&mut buf));
            value_last = end.min(s.len());
            // The closing quote was the last char before `end`.
            value_last = s[..value_last]
                .trim_end()
                .len()
                .max(value_start + 1);
        }
        St::QuotedEnd | St::NothingYet | St::KeyEnd | St::NullTerm => {}
    }
    // Like .NET: past a `;`; at a control character the next setting
    // starts there (and fails on it).
    let next = match (end < s.len(), cur == ';') {
        (true, true) => end + 1,
        (true, false) => end,
        (false, _) => s.len(),
    };
    let Some(key) = key else {
        return Ok((None, next));
    };
    // .NET checks a key's name only when it gets a value.
    if value.is_some()
        && let Some(cc) = key.chars().find(|c| c.is_control())
    {
        let at = key_range.start + s[key_range.clone()].find(cc).unwrap_or(0);
        return err(ErrorKind::KeyControl(cc), key_range.start, at..at + cc.len_utf8(), &None, next);
    }
    let (value_range, empty) = match &value {
        Some(_) => (value_start..value_last, false),
        None => (eq_end..eq_end, true),
    };
    let range_end = if empty { eq_end } else { value_last };
    Ok((
        Some(Part {
            key,
            value: value.unwrap_or_default(),
            empty,
            quoted,
            range: key_range.start..range_end,
            key_range,
            value_range,
        }),
        next,
    ))
}

impl ConnStr {
    /// The settings .NET ends up with: keys lowercased, the last one wins,
    /// `Key=` removes it. In first-set order.
    pub fn effective(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for p in &self.parts {
            let k = p.key.to_lowercase();
            let at = out.iter().position(|(x, _)| *x == k);
            match (at, p.empty) {
                (Some(i), true) => {
                    out.remove(i);
                }
                (Some(i), false) => out[i].1 = p.value.clone(),
                (None, false) => out.push((k, p.value.clone())),
                (None, true) => {}
            }
        }
        out
    }

    /// The value .NET uses for `key` (any of its names), if set.
    pub fn get(&self, names: &[&str]) -> Option<&Part> {
        self.parts
            .iter()
            .rev()
            .find(|p| names.iter().any(|n| norm(&p.key) == norm(n)))
            .filter(|p| !p.empty)
    }
}

// ----- Writing ----------------------------------------------------------------------

/// `value` as it must be written after `Key=`: unchanged when it can be,
/// otherwise in quotes (`"…"`, or `'…'` when it has a `"`; a quote of the
/// same kind inside is doubled).
pub fn quote_value(v: &str) -> String {
    if !needs_quotes(v) {
        return v.to_string();
    }
    if !v.contains('"') {
        format!("\"{v}\"")
    } else if !v.contains('\'') {
        format!("'{v}'")
    } else {
        format!("\"{}\"", v.replace('"', "\"\""))
    }
}

fn needs_quotes(v: &str) -> bool {
    let (Some(first), Some(last)) = (v.chars().next(), v.chars().last()) else {
        return true; // empty: `Key=""` keeps the key; `Key=` drops it
    };
    first.is_whitespace()
        || last.is_whitespace()
        || matches!(first, '"' | '\'' | '=')
        || matches!(last, '"' | '\'')
        || v.contains(';')
        || v.chars().any(char::is_control)
}

/// `value` written where `old_raw` was: in the same quotes when they still
/// work (an edit then changes only the value), otherwise as [`quote_value`].
pub fn requote(old_raw: &str, value: &str) -> String {
    match old_raw.chars().next() {
        Some(q @ ('"' | '\'')) if !value.contains(q) => format!("{q}{value}{q}"),
        _ => quote_value(value),
    }
}

/// A key as it must be written (`=` doubled).
pub fn quote_key(k: &str) -> String {
    k.replace('=', "==")
}

/// Why `k` cannot be used as a key, if it cannot.
pub fn key_problem(k: &str) -> Option<&'static str> {
    if k.trim().is_empty() {
        Some("A setting needs a name")
    } else if k.trim() != k {
        Some("A setting name cannot start or end with spaces")
    } else if k.contains(';') {
        Some("A setting name cannot contain `;`")
    } else if k.chars().any(char::is_control) {
        Some("A setting name cannot contain control characters")
    } else {
        None
    }
}

/// Build a connection string from settings.
pub fn build(parts: &[(String, String)]) -> String {
    parts
        .iter()
        .map(|(k, v)| format!("{}={}", quote_key(k), quote_value(v)))
        .collect::<Vec<_>>()
        .join(";")
}

/// `s` with the value of part `index` set to `value`; everything else
/// stays byte for byte.
pub fn set_value(s: &str, index: usize, value: &str) -> Option<String> {
    let p = parse(s).parts.into_iter().nth(index)?;
    // Redis options are never quoted.
    let v = if is_redis(s) { value.to_string() } else { requote(&s[p.value_range.clone()], value) };
    Some(format!("{}{}{}", &s[..p.value_range.start], v, &s[p.value_range.end..]))
}

/// `s` without part `index` (and one `;` next to it).
pub fn remove(s: &str, index: usize) -> Option<String> {
    let p = parse(s).parts.into_iter().nth(index)?;
    let sep = if is_redis(s) { ',' } else { ';' };
    let after = &s[p.range.end..];
    let ws = after.len() - after.trim_start().len();
    if after[ws..].starts_with(sep) {
        // Take the `;` and the spaces after it.
        let rest = &after[ws + 1..];
        let ws2 = rest.len() - rest.trim_start().len();
        let end = p.range.end + ws + 1 + ws2;
        return Some(format!("{}{}", &s[..p.range.start], &s[end..]));
    }
    // Last part without a trailing `;`: take the `;` before it.
    let before = &s[..p.range.start];
    let cut = before.trim_end().strip_suffix(sep).map_or(p.range.start, |b| {
        b.trim_end().len()
    });
    Some(format!("{}{}", &s[..cut], &s[p.range.end..]))
}

/// `s` with `key=value` added at the end (keeping a trailing `;` style).
pub fn append(s: &str, key: &str, value: &str) -> String {
    if is_redis(s) {
        let body = s.trim_end();
        return format!("{},{key}={value}{}", body.trim_end_matches(','), &s[body.len()..]);
    }
    let item = format!("{}={}", quote_key(key), quote_value(value));
    let body = s.trim_end();
    let tail = &s[body.len()..];
    if body.is_empty() {
        format!("{item}{tail}")
    } else if body.ends_with(';') {
        format!("{body}{item};{tail}")
    } else {
        format!("{body};{item}{tail}")
    }
}

// ----- Kinds and keys -----------------------------------------------------------------

/// Key compared the way the providers' synonym tables do: no case, no
/// spaces or underscores.
pub fn norm(k: &str) -> String {
    k.chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// SQL Server (Microsoft.Data.SqlClient and System.Data.SqlClient) settings:
/// the name the docs use first, then the other names it accepts.
pub const SQL_SERVER_KEYS: &[(&str, &[&str])] = &[
    ("Server", &["Data Source", "Address", "Addr", "Network Address"]),
    ("Database", &["Initial Catalog"]),
    ("User ID", &["UID", "User"]),
    ("Password", &["PWD"]),
    ("Integrated Security", &["Trusted_Connection"]),
    ("Authentication", &[]),
    ("Encrypt", &[]),
    ("Trust Server Certificate", &["TrustServerCertificate"]),
    ("Host Name In Certificate", &["HostNameInCertificate"]),
    ("Server Certificate", &["ServerCertificate"]),
    ("Application Name", &["App"]),
    ("Application Intent", &["ApplicationIntent"]),
    ("Connect Timeout", &["Connection Timeout", "Timeout"]),
    ("Command Timeout", &[]),
    ("Connect Retry Count", &["ConnectRetryCount"]),
    ("Connect Retry Interval", &["ConnectRetryInterval"]),
    ("Multiple Active Result Sets", &["MultipleActiveResultSets"]),
    ("Multi Subnet Failover", &["MultiSubnetFailover"]),
    ("Failover Partner", &[]),
    ("Failover Partner SPN", &["FailoverPartnerSPN"]),
    ("Max Pool Size", &[]),
    ("Min Pool Size", &[]),
    ("Pooling", &[]),
    ("Pool Blocking Period", &["PoolBlockingPeriod"]),
    ("Load Balance Timeout", &["Connection Lifetime"]),
    ("Packet Size", &[]),
    ("Persist Security Info", &["PersistSecurityInfo"]),
    ("Current Language", &["Language"]),
    ("AttachDbFilename", &["Extended Properties", "Initial File Name"]),
    ("Column Encryption Setting", &[]),
    ("Enclave Attestation Url", &[]),
    ("Attestation Protocol", &[]),
    ("Enlist", &[]),
    ("IP Address Preference", &["IPAddressPreference"]),
    ("Replication", &[]),
    ("Server SPN", &["ServerSPN"]),
    ("Transaction Binding", &[]),
    ("Type System Version", &[]),
    ("User Instance", &[]),
    ("Workstation ID", &["WSID"]),
    ("Network Library", &["Net", "Network"]),
    ("Transparent Network IP Resolution", &["TransparentNetworkIPResolution"]),
    ("Asynchronous Processing", &["Async"]),
    ("Connection Reset", &[]),
    ("Context Connection", &[]),
];

/// The main name of a SQL Server setting, if `key` is one.
pub fn sql_server_key(key: &str) -> Option<&'static str> {
    let k = norm(key);
    SQL_SERVER_KEYS
        .iter()
        .find(|(main, others)| norm(main) == k || others.iter().any(|o| norm(o) == k))
        .map(|(main, _)| *main)
}

/// What kind of connection string this looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    SqlServer,
    /// Entity Framework 6 (`metadata=…;provider connection string="…"`).
    EntityFramework,
    AzureStorage,
    /// Azure Service Bus or Event Hubs (`Endpoint=sb://…`).
    ServiceBus,
    Postgres,
    MySql,
    Oracle,
    Sqlite,
    Odbc,
    /// Settings this module does not recognise.
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::SqlServer => "SQL Server",
            Kind::EntityFramework => "Entity Framework (SQL connection inside)",
            Kind::AzureStorage => "Azure Storage",
            Kind::ServiceBus => "Azure Service Bus / Event Hubs",
            Kind::Postgres => "PostgreSQL",
            Kind::MySql => "MySQL",
            Kind::Oracle => "Oracle",
            Kind::Sqlite => "SQLite",
            Kind::Odbc => "ODBC",
            Kind::Other => "Connection settings",
        }
    }
}

pub fn kind(c: &ConnStr) -> Kind {
    let has = |names: &[&str]| {
        c.parts
            .iter()
            .any(|p| names.iter().any(|n| norm(&p.key) == norm(n)))
    };
    let value = |names: &[&str]| c.get(names).map(|p| p.value.to_lowercase());
    if has(&["metadata"]) && has(&["provider connection string"]) {
        return Kind::EntityFramework;
    }
    if has(&["AccountName", "AccountKey", "DefaultEndpointsProtocol", "UseDevelopmentStorage", "BlobEndpoint", "SharedAccessSignature"]) {
        return Kind::AzureStorage;
    }
    if value(&["Endpoint"]).is_some_and(|v| v.starts_with("sb://")) {
        return Kind::ServiceBus;
    }
    if has(&["Driver", "DSN"]) {
        return Kind::Odbc;
    }
    if let Some(ds) = value(&["Data Source"]) {
        if ds.starts_with("(description") || ds.contains(":1521") {
            return Kind::Oracle;
        }
        if ds.ends_with(".db") || ds.ends_with(".sqlite") || ds.ends_with(".sqlite3") || ds == ":memory:" {
            return Kind::Sqlite;
        }
    }
    if has(&["Host"]) && !has(&["Data Source", "Server"]) {
        return Kind::Postgres;
    }
    if has(&["SslMode", "Port", "AllowUserVariables", "CharSet"]) {
        return if has(&["Uid", "Pwd", "AllowUserVariables", "CharSet"]) || !has(&["Username"]) {
            Kind::MySql
        } else {
            Kind::Postgres
        };
    }
    let sql = c.parts.iter().filter(|p| sql_server_key(&p.key).is_some()).count();
    if sql > 0
        && has(&["Server", "Data Source", "Initial Catalog", "Database", "Integrated Security", "Trusted_Connection"])
    {
        return Kind::SqlServer;
    }
    Kind::Other
}

/// Whether the value of `key` is a secret (masked in lists, never saved in
/// the library).
pub fn is_secret_key(key: &str) -> bool {
    let k = norm(key);
    // `SharedAccessKeyName`, `TokenName`: names of a key, not the key.
    if k.ends_with("name") {
        return false;
    }
    k == "pwd"
        || k.contains("password")
        || k.contains("accountkey")
        || k.contains("sharedaccesskey")
        || k == "sharedaccesssignature"
        || k.contains("secret")
        || k.contains("token")
        || k.contains("apikey")
}

/// `mongodb://…`, `redis://…`, `amqp://…`: not `key=value` settings.
pub fn is_url(s: &str) -> bool {
    let t = s.trim_start();
    t.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Whether `value` (at configuration key `path`) is a connection string
/// worth checking and editing.
pub fn looks_like(path: &str, value: &str) -> bool {
    if is_url(value) || !value.contains('=') {
        return false;
    }
    let p = path.to_ascii_lowercase();
    if p.contains("connectionstring") {
        return true;
    }
    // Elsewhere (appSettings, custom sections): only with a `;` and a
    // setting every database or Azure connection has.
    if !value.contains(';') {
        return false;
    }
    let c = parse(value);
    c.parts.len() >= 2
        && c.parts.iter().any(|p| {
            matches!(
                norm(&p.key).as_str(),
                "server" | "datasource" | "host" | "initialcatalog" | "database"
                    | "accountname" | "endpoint" | "userid" | "uid" | "password" | "pwd"
                    | "integratedsecurity" | "trustedconnection" | "defaultendpointsprotocol"
            )
        })
}

/// `s` with every secret value replaced by `••••`; `None` when `s` cannot
/// be read safely (mask all of it then).
pub fn mask(s: &str) -> Option<String> {
    replace_secrets(s, "••••")
}

/// `s` with every secret value emptied (`Password=""`), for the saved
/// library; `None` when `s` cannot be read safely.
pub fn strip_secrets(s: &str) -> Option<String> {
    replace_secrets(s, "\"\"")
}

fn replace_secrets(s: &str, with: &str) -> Option<String> {
    // StackExchange.Redis: `host:6379,password=…,ssl=True` (a host first,
    // then comma-separated options).
    if is_redis(s) {
        return Some(
            s.split(',')
                .map(|seg| match seg.split_once('=') {
                    Some((k, v)) if is_secret_key(k.trim()) && !v.trim().is_empty() => format!("{k}={with}"),
                    _ => seg.to_string(),
                })
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    let c = parse(s);
    if !c.errors.is_empty() || c.parts.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for p in &c.parts {
        let replacement = if is_secret_key(&p.key) && !p.empty && !p.value.is_empty() {
            Some(with.to_string())
        } else if norm(&p.key) == "providerconnectionstring" {
            Some(requote(&s[p.value_range.clone()], &replace_secrets(&p.value, with)?))
        } else {
            None
        };
        if let Some(r) = replacement {
            out.push_str(&s[at..p.value_range.start]);
            out.push_str(&r);
            at = p.value_range.end;
        }
    }
    out.push_str(&s[at..]);
    Some(out)
}

/// Whether two keys name the same setting (SQL Server synonyms included).
pub fn same_key(a: &str, b: &str) -> bool {
    norm(a) == norm(b) || sql_server_key(a).is_some_and(|x| sql_server_key(b) == Some(x))
}

/// `new` with each empty secret filled from `old` (same setting), so a
/// saved connection can be loaded without retyping the password the file
/// already had. Nested Entity Framework strings too.
pub fn fill_secrets(new: &str, old: &str) -> String {
    let (n, o) = (parse(new), parse(old));
    let mut out = new.to_string();
    for (i, p) in n.parts.iter().enumerate().rev() {
        let from = o.parts.iter().rev().find(|q| same_key(&q.key, &p.key) && !q.empty);
        let Some(from) = from else { continue };
        let value = if norm(&p.key) == "providerconnectionstring" {
            fill_secrets(&p.value, &from.value)
        } else if is_secret_key(&p.key) && p.value.is_empty() {
            from.value.clone()
        } else {
            continue;
        };
        if let Some(t) = set_value(&out, i, &value) {
            out = t;
        }
    }
    out
}

/// The fix for a `;` meant to be part of a value (`Password=ab;cd`): the
/// text with that value in quotes (`Password="ab;cd"`), and its key.
pub fn join_stray(s: &str) -> Option<(String, String)> {
    let c = parse(s);
    let fix = |prev: &Part, stray_end: usize| {
        let joined = format!("{}{}", prev.value, &s[prev.value_range.end..stray_end]);
        (
            format!(
                "{}{}{}",
                &s[..prev.value_range.start],
                quote_value(&joined),
                &s[stray_end..]
            ),
            prev.key.clone(),
        )
    };
    let mut candidates: Vec<(usize, (String, String))> = Vec::new();
    for (i, p) in c.parts.iter().enumerate() {
        let written = &s[p.key_range.clone()];
        if let (Some(semi), Some(prev)) = (written.find(';'), i.checked_sub(1).map(|j| &c.parts[j]))
            && !prev.empty
        {
            let stray_end = p.key_range.start + written[..semi].trim_end().len();
            candidates.push((p.key_range.start, fix(prev, stray_end)));
        }
    }
    for e in c.errors.iter().filter(|e| e.kind == ErrorKind::NoEquals) {
        if let Some(prev) = c.parts.iter().rev().find(|p| p.range.end <= e.range.start && !p.empty) {
            candidates.push((e.range.start, fix(prev, e.range.end)));
        }
    }
    candidates.into_iter().min_by_key(|(at, _)| *at).map(|(_, f)| f)
}

/// `src` (a web.config) with a new `<add name=… connectionString=… />` in
/// `<connectionStrings>`, which is created when missing. Everything else
/// is left as it is.
pub fn xml_add(src: &str, name: &str, value: &str) -> Result<String, String> {
    let provider = if kind(&parse(value)) == Kind::EntityFramework {
        " providerName=\"System.Data.EntityClient\""
    } else {
        ""
    };
    let element = format!(
        "<add name=\"{}\" connectionString=\"{}\"{provider} />",
        xml_attr(name),
        xml_attr(value)
    );
    if let Ok(entries) = crate::xml::flatten(src) {
        let wanted = format!("connectionstrings/add[@name={}]/", name.to_ascii_lowercase());
        let taken = entries
            .iter()
            .any(|e| e.path.to_ascii_lowercase().contains(&wanted));
        if taken {
            return Err(format!("A connection string named \"{name}\" is already here; edit that one instead"));
        }
    }
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let indent_of = |at: usize| -> String {
        let line_start = src[..at].rfind('\n').map_or(0, |i| i + 1);
        src[line_start..at].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
    };
    let unit = |base: &str| if base.contains('\t') { "\t".to_string() } else { "  ".to_string() };
    if let Some(close) = src.find("</connectionStrings>") {
        let line_start = src[..close].rfind('\n').map_or(0, |i| i + 1);
        let base = indent_of(close);
        if src[line_start..close].trim().is_empty() {
            // Same indentation as the last <add>, else one level in.
            let inner = src[..close]
                .rfind("<add")
                .filter(|a| *a > src[..close].rfind("<connectionStrings").unwrap_or(0))
                .map(&indent_of)
                .unwrap_or_else(|| format!("{base}{}", unit(&base)));
            return Ok(format!("{}{inner}{element}{nl}{}", &src[..line_start], &src[line_start..]));
        }
        return Ok(format!("{}{element}{}", &src[..close], &src[close..]));
    }
    for empty in ["<connectionStrings />", "<connectionStrings/>"] {
        if let Some(at) = src.find(empty) {
            let base = indent_of(at);
            let inner = format!("{base}{}", unit(&base));
            return Ok(format!(
                "{}<connectionStrings>{nl}{inner}{element}{nl}{base}</connectionStrings>{}",
                &src[..at],
                &src[at + empty.len()..]
            ));
        }
    }
    let Some(open) = src.find("<configuration") else {
        return Err("There is no <configuration> element to add it to".into());
    };
    let Some(end) = src[open..].find('>').map(|i| open + i + 1) else {
        return Err("The <configuration> tag is not closed".into());
    };
    if src[..end].ends_with("/>") {
        return Err("<configuration /> is empty; add the section by hand".into());
    }
    let base = indent_of(open);
    let child = src[end..]
        .find('<')
        .map(|i| indent_of(end + i))
        .filter(|c| c.len() > base.len())
        .unwrap_or_else(|| format!("{base}{}", unit(&base)));
    let inner = format!("{child}{}", unit(&child));
    Ok(format!(
        "{}{nl}{child}<connectionStrings>{nl}{inner}{element}{nl}{child}</connectionStrings>{}",
        &src[..end],
        &src[end..]
    ))
}

/// `src` (appsettings.json) with `ConnectionStrings:<name>` added.
pub fn json_add(src: &str, name: &str, value: &str) -> Result<String, String> {
    let path = format!("ConnectionStrings:{name}");
    if crate::json::section_span(src, &path).is_some() {
        return Err(format!("\"{name}\" is already in ConnectionStrings; edit that one instead"));
    }
    if crate::json::section_span(src, "ConnectionStrings").is_some() {
        return crate::json::set_value(src, &path, &json_string(value));
    }
    // A new section, laid out like the file's other top-level keys.
    let unit: String = src
        .lines()
        .find(|l| l.trim_start().starts_with('"'))
        .map(|l| l.chars().take_while(|c| c.is_whitespace()).collect())
        .filter(|u: &String| !u.is_empty())
        .unwrap_or_else(|| "  ".into());
    let nl = if src.contains("\r\n") { "\r\n" } else { "\n" };
    let section = format!(
        "{{{nl}{unit}{unit}{}: {}{nl}{unit}}}",
        json_string(name),
        json_string(value)
    );
    crate::json::set_value(src, "ConnectionStrings", &section)
}

// ----- Checks -----------------------------------------------------------------------

/// A problem in a connection string. Ranges are in the plain (decoded)
/// string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub range: Range<usize>,
    pub message: String,
    pub related: Option<(Range<usize>, String)>,
}

const FAILS: &str = "the app fails when it opens the connection (“Format of the initialization string does not conform to specification”)";

/// Check a connection string: anything .NET cannot read, settings given
/// twice, misspelt SQL Server settings, a password next to Windows sign-in.
pub fn lint(s: &str) -> Vec<Finding> {
    if is_url(s) {
        return Vec::new();
    }
    let c = parse(s);
    let mut out = Vec::new();
    for e in &c.errors {
        out.push(explain_error(s, &c, e));
    }
    // `Password=ab;cd;Database=App`: .NET reads `cd;Database` as one key
    // (a `;` only ends a setting after its `=`), so the password is `ab`
    // and Database is never set. Providers then refuse the odd key.
    for (i, p) in c.parts.iter().enumerate() {
        let written = &s[p.key_range.clone()];
        let Some(semi) = written.find(';') else {
            continue;
        };
        let stray = written[..semi].trim_end();
        let start = p.key_range.start;
        let fix = match i.checked_sub(1).map(|j| &c.parts[j]) {
            Some(prev) if !prev.empty => format!(
                " If the `;` belongs to the {} value, put the value in quotes: {}={}",
                prev.key,
                prev.key,
                quote_value(&format!("{};{stray}", prev.value))
            ),
            _ => String::new(),
        };
        let rest = written[semi + 1..].trim();
        out.push(Finding {
            severity: Severity::Error,
            range: start..start + stray.len().max(1),
            message: format!(
                "`{stray}` has no `=`, so .NET reads `{written}` as one setting name: {} The provider stops with “Keyword not supported: '{}'”.{fix}",
                match i.checked_sub(1).map(|j| &c.parts[j]) {
                    Some(prev) if !prev.empty => format!(
                        "{} ends at `{}` and `{rest}` is never set.",
                        prev.key, prev.value
                    ),
                    _ => format!("`{rest}` is never set."),
                },
                written.to_lowercase()
            ),
            related: None,
        });
    }
    let k = kind(&c);
    let sql = matches!(k, Kind::SqlServer);
    // Same setting twice: the last one wins.
    for (i, p) in c.parts.iter().enumerate() {
        let same = |q: &Part| {
            norm(&q.key) == norm(&p.key)
                || (sql && sql_server_key(&q.key).is_some()
                    && sql_server_key(&q.key) == sql_server_key(&p.key))
        };
        if let Some(later) = c.parts[i + 1..].iter().find(|q| same(q)) {
            let names = if norm(&later.key) == norm(&p.key) {
                format!("`{}` is set again later", p.key)
            } else {
                format!("`{}` is set again later as `{}` (another name for the same setting)", p.key, later.key)
            };
            out.push(Finding {
                severity: Severity::Warning,
                range: p.range.clone(),
                message: format!("{names}; the last one wins, so this one is ignored"),
                related: Some((later.range.clone(), "this one is used".into())),
            });
        }
    }
    if sql {
        // Misspelt settings: SqlClient refuses unknown keys.
        for p in &c.parts {
            if sql_server_key(&p.key).is_some() {
                continue;
            }
            if let Some(near) = nearest_sql_key(&p.key) {
                out.push(Finding {
                    severity: Severity::Warning,
                    range: p.key_range.clone(),
                    message: format!(
                        "`{}` is not a SQL Server setting; did you mean `{near}`? SqlClient stops with “Keyword not supported: '{}'”",
                        p.key,
                        p.key.to_lowercase()
                    ),
                    related: None,
                });
            }
        }
        // Windows sign-in with a user name or password next to it.
        if let Some(is) = c.get(&["Integrated Security", "Trusted_Connection"])
            && matches!(is.value.to_ascii_lowercase().as_str(), "true" | "yes" | "sspi")
        {
            for p in c.parts.iter().filter(|p| {
                !p.empty
                    && matches!(sql_server_key(&p.key), Some("User ID" | "Password"))
            }) {
                out.push(Finding {
                    severity: Severity::Warning,
                    range: p.range.clone(),
                    message: format!(
                        "Not used: with `{}={}` SQL Server signs in as the app pool's Windows account, so `{}` is ignored",
                        is.key, is.value, p.key
                    ),
                    related: Some((is.range.clone(), "Windows sign-in is on here".into())),
                });
            }
        }
    }
    // Entity Framework: check the connection inside too.
    if let Some(inner) = c
        .parts
        .iter()
        .find(|p| norm(&p.key) == "providerconnectionstring" && !p.empty)
    {
        let (plain, map) = unquote_map(&s[inner.value_range.clone()]);
        let base = inner.value_range.start;
        for f in lint(&plain) {
            let m = |r: &Range<usize>| base + map[r.start]..base + map[r.end.min(plain.len())];
            out.push(Finding {
                range: m(&f.range),
                related: f.related.as_ref().map(|(r, t)| (m(r), t.clone())),
                ..f
            });
        }
    }
    out.sort_by_key(|f| f.range.start);
    out
}

fn explain_error(s: &str, c: &ConnStr, e: &SyntaxError) -> Finding {
    let text = &s[e.range.clone()];
    let prev = c.parts.iter().rev().find(|p| p.range.end <= e.range.start);
    let message = match e.kind {
        ErrorKind::NoEquals => match prev {
            Some(p) => {
                let joined = format!("{};{}", p.value, text);
                format!(
                    "`{text}` is not a setting (no `=`), so {FAILS}. If the `;` before it belongs to the {} value, put the value in quotes: {}={}",
                    p.key,
                    p.key,
                    quote_value(&joined)
                )
            }
            None => format!("`{text}` is not a setting (no `=`), so {FAILS}"),
        },
        ErrorKind::EmptyKey => format!("`{text}` has no setting name before the `=`, so {FAILS}"),
        ErrorKind::Unclosed(q) => format!(
            "The {} that starts this value is never closed, so {FAILS}. Add the closing {q}; a {q} inside the value is written twice ({q}{q})",
            quote_name(q)
        ),
        ErrorKind::AfterQuote => {
            let key = e.key.clone().unwrap_or_default();
            let p_start = s[..e.range.start]
                .rfind('=')
                .map_or(e.range.start, |i| i + 1);
            let written = s[p_start..e.range.end].trim();
            format!(
                "`{text}` comes after the closing quote of {key}, so {FAILS}. If the quotes are part of the value, write {key}={}",
                quote_value(written)
            )
        }
        ErrorKind::EndsWithQuote(q) => {
            let key = e.key.clone().unwrap_or_default();
            format!(
                "A value without quotes cannot end with a {}, so {FAILS}. If it is part of the value, write {key}={}",
                quote_name(q),
                quote_value(text)
            )
        }
        ErrorKind::KeyControl(ch) => format!(
            "Invisible control character (U+{:04X}) in this setting name, so .NET refuses it (“Invalid keyword”)",
            ch as u32
        ),
        ErrorKind::Control(ch) => format!(
            "Invisible control character (U+{:04X}) here, so {FAILS}",
            ch as u32
        ),
    };
    Finding {
        severity: Severity::Error,
        range: e.range.clone(),
        message,
        related: None,
    }
}

fn quote_name(q: char) -> &'static str {
    if q == '"' {
        "double quote (\")"
    } else {
        "single quote (')"
    }
}

fn nearest_sql_key(key: &str) -> Option<&'static str> {
    let k = norm(key);
    if k.len() < 3 {
        return None;
    }
    let mut best: Option<(usize, &'static str)> = None;
    for (main, others) in SQL_SERVER_KEYS {
        for name in std::iter::once(main).chain(others.iter()) {
            let d = distance(&k, &norm(name));
            let limit = if k.len() < 6 { 1 } else { 2 };
            if d <= limit && best.is_none_or(|(b, _)| d < b) {
                best = Some((d, name));
            }
        }
    }
    best.map(|(_, n)| n)
}

/// Edit distance where swapping two neighbouring letters counts as one.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

// ----- The file's own escaping ------------------------------------------------------

/// A quoted connection-string value (`"a""b"`) without its quotes, and the
/// map from each byte of the result (and its end) to the written text.
pub fn unquote_map(raw: &str) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut map = Vec::new();
    let Some(q) = raw.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        map.extend(0..=raw.len());
        return (raw.to_string(), map);
    };
    let body = &raw[1..];
    let mut it = body.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c == q {
            if it.peek().map(|(_, n)| *n) == Some(q) {
                it.next();
            } else {
                map.push(1 + i);
                return (out, map);
            }
        }
        for _ in 0..c.len_utf8() {
            map.push(1 + i);
        }
        out.push(c);
    }
    map.push(raw.len());
    (out, map)
}

/// A JSON string literal (with its quotes) decoded, with the map from each
/// decoded byte (and its end) to the literal. Also the escapes .NET's JSON
/// reader rejects (`\S` in `.\SQLEXPRESS`), as ranges in the literal.
pub fn decode_json(raw: &str) -> (String, Vec<usize>, Vec<Range<usize>>) {
    let mut out = String::new();
    let mut map = Vec::new();
    let mut bad = Vec::new();
    let inner_end = if raw.len() >= 2 && raw.ends_with('"') {
        raw.len() - 1
    } else {
        raw.len()
    };
    let mut i = usize::from(raw.starts_with('"'));
    let push = |out: &mut String, map: &mut Vec<usize>, c: char, at: usize| {
        for _ in 0..c.len_utf8() {
            map.push(at);
        }
        out.push(c);
    };
    while i < inner_end {
        let c = raw[i..].chars().next().unwrap_or('\0');
        if c != '\\' {
            push(&mut out, &mut map, c, i);
            i += c.len_utf8();
            continue;
        }
        let Some(e) = raw[i + 1..].chars().next() else {
            break;
        };
        let decoded = match e {
            'n' => Some('\n'),
            't' => Some('\t'),
            'r' => Some('\r'),
            'b' => Some('\u{8}'),
            'f' => Some('\u{c}'),
            '"' | '\\' | '/' => Some(e),
            'u' => raw
                .get(i + 2..i + 6)
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(d) => {
                push(&mut out, &mut map, d, i);
                i += if e == 'u' { 6 } else { 2 };
            }
            None => {
                bad.push(i..i + 1 + e.len_utf8());
                push(&mut out, &mut map, e, i);
                i += 1 + e.len_utf8();
            }
        }
    }
    map.push(i.min(raw.len()));
    (out, map, bad)
}

/// An XML attribute value (as written between its quotes) decoded, with
/// the byte map.
pub fn decode_xml(raw: &str) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut map = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let c = raw[i..].chars().next().unwrap_or('\0');
        if c == '&'
            && let Some(semi) = raw[i..].find(';').filter(|n| *n <= 10)
        {
            let name = &raw[i + 1..i + semi];
            let d = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                n if n.starts_with("#x") || n.starts_with("#X") => {
                    u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32)
                }
                n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(d) = d {
                for _ in 0..d.len_utf8() {
                    map.push(i);
                }
                out.push(d);
                i += semi + 1;
                continue;
            }
        }
        // Attribute-value normalisation: a literal tab or line break is a space.
        let d = if matches!(c, '\t' | '\n' | '\r') { ' ' } else { c };
        for _ in 0..d.len_utf8() {
            map.push(i);
        }
        out.push(d);
        i += c.len_utf8();
    }
    map.push(raw.len());
    (out, map)
}

/// `s` as a JSON string literal (also valid as a YAML double-quoted scalar).
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `s` escaped for an XML attribute in double quotes (without the quotes).
pub fn xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            c => out.push(c),
        }
    }
    out
}

/// Which file a connection string sits in, for its escaping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    /// A JSON string literal; `Entry.raw` includes the quotes.
    Json,
    /// An XML attribute value; `Entry.raw` is between the quotes.
    Xml,
}

/// Check every connection string among `entries` (flattened from `text`)
/// and return the problems as document issues.
pub fn lint_entries(container: Container, text: &str, entries: &[Entry]) -> Vec<Issue> {
    let index = LineIndex::new(text);
    let mut out = Vec::new();
    for e in entries {
        if e.span.end <= e.span.start
            || e.span.end > text.len()
            || !looks_like(&e.path, &e.value)
        {
            continue;
        }
        // A bad JSON escape (`\\S`) is already an error of the whole file.
        let (plain, map) = match container {
            Container::Json => {
                let (p, m, _) = decode_json(&e.raw);
                (p, m)
            }
            Container::Xml => decode_xml(&e.raw),
        };
        let base = e.span.start;
        let at = |r: &Range<usize>| {
            let s = base + map[r.start.min(plain.len())];
            let end = base + map[r.end.min(plain.len())];
            s..end.max(s + 1).min(text.len().max(s + 1))
        };
        let issue = |severity, range: Range<usize>, message: String, related: Option<Box<Related>>| {
            let (line, column) = index.position(range.start);
            Issue {
                severity,
                line,
                column,
                range,
                message,
                path: Some(e.path.clone()),
                related,
                fix: None,
            }
        };
        // `\t`, `\n`… in a server or folder name: valid JSON, wrong text.
        if container == Container::Json {
            let mut i = 0;
            while let Some(r) = e.raw[i..].find('\\') {
                let at_b = i + r;
                let next = e.raw[at_b + 1..].chars().next();
                if matches!(next, Some('t' | 'n' | 'r' | 'b' | 'f')) {
                    let esc = &e.raw[at_b..at_b + 2];
                    out.push(issue(
                        Severity::Warning,
                        base + at_b..base + at_b + 2,
                        format!(
                            "`{esc}` in JSON is an invisible control character, not a backslash and a letter. For a backslash (as in a server\\instance name) write `\\{esc}`"
                        ),
                        None,
                    ));
                }
                i = at_b + 1 + next.map_or(0, char::len_utf8);
            }
        }
        for f in lint(&plain) {
            // Errors of the file's own escaping were reported above.
            let range = at(&f.range);
            let related = f.related.as_ref().map(|(r, t)| {
                let range = at(r);
                let (line, column) = index.position(range.start);
                Box::new(Related {
                    line,
                    column,
                    range,
                    message: t.clone(),
                })
            });
            out.push(issue(f.severity, range, f.message, related));
        }
    }
    out
}

#[cfg(test)]
mod tests;
