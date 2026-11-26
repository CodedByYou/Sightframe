//! Where a connection string connects: host names and TCP ports, for a
//! reachability test (DNS, then a TCP connection, which works where ping is
//! blocked). Nothing here touches the network.

use crate::connstr::{self, ConnStr, Kind};

/// One place to try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    /// `None`: only the name is checked (a SQL Server named instance, whose
    /// port SQL Browser gives out when connecting).
    pub port: Option<u16>,
    /// `SQL Server`, `failover partner`, `AMQP`.
    pub what: String,
    pub note: Option<String>,
    /// TLS straight away on connecting (HTTPS, AMQPS, Redis with ssl): its
    /// certificate can be checked too.
    pub tls: bool,
}

/// What can be tested for a connection string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    Network(Vec<Endpoint>),
    /// On this machine (`.`, `(localdb)\…`, a named pipe, a file).
    Local(String),
    /// Nothing to test, and why.
    Unknown(String),
}

/// Where `s` connects.
pub fn reach(s: &str) -> Reach {
    let s = s.trim();
    if connstr::is_url(s) {
        return url(s, "URL").map_or_else(|| Reach::Unknown("Not a URL with a host".into()), |e| Reach::Network(vec![e]));
    }
    if let Some(r) = redis(s) {
        return r;
    }
    let c = connstr::parse(s);
    let value = |c: &ConnStr, names: &[&str]| c.get(names).map(|p| p.value.trim().to_string()).filter(|v| !v.is_empty());
    match connstr::kind(&c) {
        Kind::EntityFramework => match value(&c, &["provider connection string"]) {
            Some(inner) => reach(&inner),
            None => Reach::Unknown("No provider connection string inside".into()),
        },
        Kind::SqlServer => {
            let Some(server) = value(&c, &["Server", "Data Source", "Address", "Addr", "Network Address"]) else {
                return Reach::Unknown("No Server in it".into());
            };
            let mut list = Vec::new();
            match sql_server(&server, "SQL Server") {
                Ok(e) => list.push(e),
                Err(local) => return Reach::Local(local),
            }
            if let Some(partner) = value(&c, &["Failover Partner"])
                && let Ok(e) = sql_server(&partner, "failover partner")
            {
                list.push(e);
            }
            Reach::Network(list)
        }
        Kind::Postgres => {
            let Some(hosts) = value(&c, &["Host", "Server"]) else { return Reach::Unknown("No Host in it".into()) };
            let port = value(&c, &["Port"]).and_then(|p| p.parse().ok()).unwrap_or(5432);
            Reach::Network(hosts.split(',').filter_map(|h| host_port(h.trim(), port, "PostgreSQL")).collect())
        }
        Kind::MySql => {
            let Some(hosts) = value(&c, &["Server", "Host", "Data Source", "Address"]) else { return Reach::Unknown("No Server in it".into()) };
            let port = value(&c, &["Port"]).and_then(|p| p.parse().ok()).unwrap_or(3306);
            Reach::Network(hosts.split(',').filter_map(|h| host_port(h.trim(), port, "MySQL")).collect())
        }
        Kind::Oracle => {
            let ds = value(&c, &["Data Source"]).unwrap_or_default();
            let lower = ds.to_ascii_lowercase();
            if lower.contains("(host") {
                // `(ADDRESS=(PROTOCOL=TCP)(HOST=db)(PORT=1521))`, one or more.
                let mut list = Vec::new();
                let mut rest = lower.as_str();
                while let Some(i) = rest.find("(host") {
                    let after = &rest[i..];
                    let host = paren_value(after, "host");
                    let port = after.find("(port").and_then(|j| paren_value(&after[j..], "port")).and_then(|p| p.parse().ok()).unwrap_or(1521);
                    if let Some(h) = host {
                        // The original spelling (host names are not case-sensitive, but keep them as written).
                        let at = ds.to_ascii_lowercase().find(&h).map_or(h.clone(), |k| ds[k..k + h.len()].to_string());
                        list.push(Endpoint { host: at, port: Some(port), what: "Oracle".into(), note: None, tls: false });
                    }
                    rest = &after[5..];
                }
                Reach::Network(list)
            } else {
                // EZConnect: `host:1521/service`.
                let hp = ds.split('/').next().unwrap_or("");
                host_port(hp, 1521, "Oracle").map_or_else(
                    || Reach::Unknown("A TNS name: its address is in tnsnames.ora on the server".into()),
                    |e| Reach::Network(vec![e]),
                )
            }
        }
        Kind::ServiceBus => {
            let ep = value(&c, &["Endpoint"]).unwrap_or_default();
            let host = ep.trim_start_matches("sb://").split('/').next().unwrap_or("").to_string();
            if host.is_empty() {
                return Reach::Unknown("No Endpoint in it".into());
            }
            Reach::Network(vec![
                Endpoint { host: host.clone(), port: Some(5671), what: "AMQP".into(), note: None, tls: true },
                Endpoint { host, port: Some(443), what: "AMQP over WebSockets / HTTPS".into(), note: None, tls: true },
            ])
        }
        Kind::AzureStorage => {
            if value(&c, &["UseDevelopmentStorage"]).is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                return Reach::Local("The storage emulator on this machine".into());
            }
            if let Some(e) = value(&c, &["BlobEndpoint"]).and_then(|u| url(&u, "Blob storage")) {
                return Reach::Network(vec![e]);
            }
            match value(&c, &["AccountName"]) {
                Some(acct) => {
                    let suffix = value(&c, &["EndpointSuffix"]).unwrap_or_else(|| "core.windows.net".into());
                    Reach::Network(vec![Endpoint { host: format!("{acct}.blob.{suffix}"), port: Some(443), what: "Blob storage".into(), note: None, tls: true }])
                }
                None => Reach::Unknown("No AccountName in it".into()),
            }
        }
        Kind::Sqlite => Reach::Local("A file on this machine".into()),
        Kind::Odbc => match value(&c, &["Server", "Host"]) {
            Some(s) => host_port(&s, 0, "ODBC").map_or(Reach::Unknown("No server in it".into()), |mut e| {
                if e.port == Some(0) {
                    e.port = None;
                    e.note = Some("The port depends on the driver: only the name is checked".into());
                }
                Reach::Network(vec![e])
            }),
            None => Reach::Unknown("A DSN: its server is in the ODBC settings on the server".into()),
        },
        Kind::Other => match value(&c, &["Server", "Host", "Data Source", "Endpoint"]) {
            Some(v) if connstr::is_url(&v) => url(&v, "endpoint").map_or(Reach::Unknown("No host in it".into()), |e| Reach::Network(vec![e])),
            Some(v) => host_port(&v, 0, "server").map_or(Reach::Unknown("No host in it".into()), |mut e| {
                if e.port == Some(0) {
                    e.port = None;
                    e.note = Some("No port in it: only the name is checked".into());
                }
                Reach::Network(vec![e])
            }),
            None => Reach::Unknown("No server or host in it".into()),
        },
    }
}

/// A SQL Server `Server=` value: `tcp:db,1433`, `db\SQLEXPRESS`, `db`, or a
/// local one (`Err`, with why).
fn sql_server(v: &str, what: &str) -> Result<Endpoint, String> {
    let mut v = v.trim();
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("np:") || lower.starts_with("lpc:") {
        return Err("Named pipes or shared memory: on this machine".into());
    }
    if lower.starts_with("(localdb)") {
        return Err("LocalDB: on this machine".into());
    }
    if let Some(rest) = v.strip_prefix("tcp:").or_else(|| v.strip_prefix("TCP:")) {
        v = rest;
    }
    let (host_inst, port) = match v.rsplit_once(',') {
        Some((h, p)) => (h.trim(), p.trim().parse::<u16>().ok()),
        None => (v, None),
    };
    let (host, instance) = match host_inst.split_once('\\') {
        Some((h, i)) => (h.trim(), Some(i.trim())),
        None => (host_inst, None),
    };
    // This machine: shared memory unless a port is given (then TCP to
    // it, which is worth testing: is SQL Server listening on TCP?).
    let local = matches!(host.to_ascii_lowercase().as_str(), "." | "(local)" | "localhost" | "127.0.0.1" | "::1");
    if local && port.is_none() {
        return Err(format!("This machine ({host}, shared memory)"));
    }
    let host = if host == "." || host.eq_ignore_ascii_case("(local)") { "localhost" } else { host };
    match (port, instance) {
        (Some(p), _) => Ok(Endpoint { host: host.into(), port: Some(p), what: what.into(), note: None, tls: false }),
        (None, Some(i)) => Ok(Endpoint {
            host: host.into(),
            port: None,
            what: what.into(),
            note: Some(format!(
                "Named instance {i}: SQL Browser (UDP 1434) gives its port when connecting, so only the name is checked. Put the port in (Server={host},<port>) to test it."
            )),
            tls: false,
        }),
        (None, None) => Ok(Endpoint { host: host.into(), port: Some(1433), what: what.into(), note: None, tls: false }),
    }
}

/// `host`, `host:port` or `[::1]:port`, with a default port.
fn host_port(v: &str, default: u16, what: &str) -> Option<Endpoint> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let (host, port) = if let Some(rest) = v.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        (h.to_string(), after.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default))
    } else {
        match v.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') && p.parse::<u16>().is_ok() => (h.to_string(), p.parse().unwrap_or(default)),
            _ => (v.to_string(), default),
        }
    };
    Some(Endpoint { host, port: Some(port), what: what.into(), note: None, tls: false })
}

/// A URL's host and port (80 / 443 by scheme).
fn url(u: &str, what: &str) -> Option<Endpoint> {
    let (scheme, rest) = u.split_once("://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "https" | "wss" => 443,
        "http" | "ws" => 80,
        "amqps" => 5671,
        "amqp" => 5672,
        _ => 443,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let mut e = host_port(authority, default, what)?;
    e.tls = matches!(scheme.to_ascii_lowercase().as_str(), "https" | "wss" | "amqps");
    Some(e)
}

/// StackExchange.Redis: `host:6379,password=…,ssl=True`.
fn redis(s: &str) -> Option<Reach> {
    if s.contains(';') || !s.contains(',') && !s.contains(':') {
        return None;
    }
    let first = s.split(',').next()?.trim();
    let options_like = s.split(',').skip(1).any(|p| {
        let k = p.split('=').next().unwrap_or("").trim().to_ascii_lowercase();
        matches!(k.as_str(), "password" | "ssl" | "abortconnect" | "connecttimeout" | "defaultdatabase" | "allowadmin" | "user")
    });
    if first.contains('=') || !(options_like || first.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok())) {
        return None;
    }
    let ssl = s.to_ascii_lowercase().contains("ssl=true");
    let hosts: Vec<Endpoint> = s
        .split(',')
        .map(str::trim)
        .filter(|p| !p.contains('=') && !p.is_empty())
        .filter_map(|h| host_port(h, if ssl { 6380 } else { 6379 }, "Redis"))
        .map(|mut e| {
            e.tls = ssl;
            e
        })
        .collect();
    (!hosts.is_empty()).then_some(Reach::Network(hosts))
}

/// `(host=db)` → `db`.
fn paren_value(s: &str, key: &str) -> Option<String> {
    let after = s.strip_prefix(&format!("({key}"))?;
    let after = after.trim_start().strip_prefix('=')?;
    let end = after.find(')')?;
    Some(after[..end].trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eps(s: &str) -> Vec<(String, Option<u16>)> {
        match reach(s) {
            Reach::Network(list) => list.into_iter().map(|e| (e.host, e.port)).collect(),
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn sql_server_forms() {
        assert_eq!(eps("Server=db01.contoso.local;Database=Shop;User Id=fake;Password=FAKE"), [("db01.contoso.local".into(), Some(1433))]);
        assert_eq!(eps("Data Source=tcp:db01,14330;Initial Catalog=Shop;Integrated Security=true"), [("db01".into(), Some(14330))]);
        assert_eq!(eps("Server=db01\\SQLEXPRESS;Database=Shop;Trusted_Connection=True"), [("db01".into(), None)]);
        assert_eq!(
            eps("Server=db01;Failover Partner=db02;Database=Shop;Integrated Security=SSPI"),
            [("db01".into(), Some(1433)), ("db02".into(), Some(1433))]
        );
        assert!(matches!(reach("Server=.;Database=Shop;Integrated Security=true"), Reach::Local(_)));
        assert_eq!(eps("Server=tcp:.,1433;Database=Shop;Integrated Security=true"), [("localhost".into(), Some(1433))]);
        assert!(matches!(reach("Server=(localdb)\\MSSQLLocalDB;Database=Shop;Integrated Security=true"), Reach::Local(_)));
        // Entity Framework: the SQL connection inside.
        assert_eq!(
            eps("metadata=res://*/M.csdl;provider=System.Data.SqlClient;provider connection string=\"data source=db03;initial catalog=Shop;integrated security=True\""),
            [("db03".into(), Some(1433))]
        );
    }

    #[test]
    fn other_databases_and_services() {
        assert_eq!(eps("Host=pg1,pg2;Port=6432;Database=shop;Username=fake;Password=FAKE"), [("pg1".into(), Some(6432)), ("pg2".into(), Some(6432))]);
        assert_eq!(eps("Server=mysql01;Port=3307;Uid=fake;Pwd=FAKE;Database=shop"), [("mysql01".into(), Some(3307))]);
        assert_eq!(
            eps("Data Source=(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=ora01.local)(PORT=1522))(CONNECT_DATA=(SERVICE_NAME=X)));User Id=fake;Password=FAKE"),
            [("ora01.local".into(), Some(1522))]
        );
        assert_eq!(eps("Data Source=ora02:1521/SHOP;User Id=fake;Password=FAKE"), [("ora02".into(), Some(1521))]);
        assert_eq!(
            eps("Endpoint=sb://contoso.servicebus.windows.net/;SharedAccessKeyName=x;SharedAccessKey=FAKE"),
            [("contoso.servicebus.windows.net".into(), Some(5671)), ("contoso.servicebus.windows.net".into(), Some(443))]
        );
        assert_eq!(
            eps("DefaultEndpointsProtocol=https;AccountName=contosodata;AccountKey=FAKE;EndpointSuffix=core.windows.net"),
            [("contosodata.blob.core.windows.net".into(), Some(443))]
        );
        assert_eq!(eps("redis01:6379,password=FAKE,ssl=False,abortConnect=False"), [("redis01".into(), Some(6379))]);
        assert_eq!(eps("redis02,ssl=True,password=FAKE"), [("redis02".into(), Some(6380))]);
        assert_eq!(eps("https://api.contoso.com/v1"), [("api.contoso.com".into(), Some(443))]);
        assert_eq!(eps("http://10.0.0.5:8080/health"), [("10.0.0.5".into(), Some(8080))]);
        assert!(matches!(reach("Data Source=app.db"), Reach::Local(_)));
        assert!(matches!(reach("Dsn=Shop;Uid=fake"), Reach::Unknown(_)));
    }
}
