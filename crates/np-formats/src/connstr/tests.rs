use super::*;

/// Every line: a connection string and what .NET's `DbConnectionStringBuilder`
/// made of it (generated on .NET 10, see docs/connection-strings.md).
const DOTNET: &str = include_str!("../../tests/fixtures/connstr_dotnet.tsv");

#[test]
fn reads_like_dotnet() {
    let mut checked = 0;
    for (n, line) in DOTNET.lines().enumerate() {
        let (input, output) = line.split_once('\t').unwrap();
        let s: String = serde_json::from_str(input).unwrap();
        let o: serde_json::Value = serde_json::from_str(output).unwrap();
        let c = parse(&s);
        let ok = o["ok"].as_bool().unwrap();
        assert_eq!(
            c.errors.is_empty(),
            ok,
            "line {}: {s:?}: .NET {output}, ours {:?}",
            n + 1,
            c.errors
        );
        if ok {
            let mut theirs: Vec<(String, String)> = o["pairs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p[0].as_str().unwrap().to_string(),
                        p[1].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            let mut ours = c.effective();
            theirs.sort();
            ours.sort();
            assert_eq!(ours, theirs, "line {}: {s:?}", n + 1);
        } else {
            // .NET reports the first problem at the start of its setting.
            let msg = o["err"].as_str().unwrap();
            let first = c
                .errors
                .iter()
                .find(|e| !matches!(e.kind, ErrorKind::KeyControl(_)));
            let Some(first) = first else {
                // Only bad key names: the builder's "Invalid keyword".
                assert!(msg.starts_with("Invalid keyword"), "line {}: {s:?}: {msg}", n + 1);
                checked += 1;
                continue;
            };
            let at = msg
                .rsplit(' ')
                .next()
                .unwrap()
                .trim_end_matches('.')
                .parse::<usize>()
                .unwrap_or_else(|_| panic!("line {}: {s:?}: {msg} vs {first:?}", n + 1));
            if s.is_ascii() {
                assert_eq!(first.at, at, "line {}: {s:?}", n + 1);
            }
        }
        checked += 1;
    }
    assert!(checked >= 6000);
}

/// Small deterministic random source for the round-trip tests.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, xs: &'a [&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }
}

const BITS: &[&str] = &[
    "a", "b", "Z", "1", ";", "=", "==", "\"", "'", " ", "\\", "&", "<", ">", "é", "{", "}", "#{", "}#", "\t",
    "%", "$(", ")", "/", "@",
];

fn value(r: &mut Rng) -> String {
    let n = r.next() % 7;
    (0..n).map(|_| r.pick(BITS)).collect()
}

#[test]
fn any_value_survives_quoting() {
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..20_000 {
        let v = value(&mut r);
        let s = format!("Server=sql01;Password={};Database=App", quote_value(&v));
        let c = parse(&s);
        assert!(c.errors.is_empty(), "{v:?} -> {s:?}: {:?}", c.errors);
        assert_eq!(c.parts.len(), 3, "{s:?}");
        assert_eq!(c.parts[1].value, v, "{s:?}");
    }
}

#[test]
fn editing_one_setting_leaves_the_rest_byte_for_byte() {
    let mut r = Rng(42);
    let base = "  Data Source = .\\SQLEXPRESS ;Initial Catalog=App;  User ID='svc';Password=\"x;y\";App=My App;";
    for _ in 0..5_000 {
        let i = (r.next() % 5) as usize;
        let v = value(&mut r);
        let out = set_value(base, i, &v).unwrap();
        let before = parse(base);
        let after = parse(&out);
        assert!(after.errors.is_empty(), "{out:?}");
        assert_eq!(after.parts[i].value, v);
        let old = &before.parts[i].value_range;
        let new = &after.parts[i].value_range;
        assert_eq!(&out[..new.start], &base[..old.start]);
        assert_eq!(&out[new.end..], &base[old.end..]);
    }
}

#[test]
fn quotes_only_when_needed_like_dotnet_would_read_them() {
    assert_eq!(quote_value("sql01"), "sql01");
    assert_eq!(quote_value(".\\SQLEXPRESS"), ".\\SQLEXPRESS");
    assert_eq!(quote_value("My App"), "My App");
    assert_eq!(quote_value("abc=="), "abc==");
    assert_eq!(quote_value("a;b"), "\"a;b\"");
    assert_eq!(quote_value("say \"hi\""), "'say \"hi\"'");
    assert_eq!(quote_value("it's"), "it's");
    assert_eq!(quote_value("it's;"), "\"it's;\"");
    assert_eq!(quote_value("'x\""), "\"'x\"\"\"");
    assert_eq!(quote_value(" lead"), "\" lead\"");
    assert_eq!(quote_value(""), "\"\"");
    assert_eq!(quote_key("a=b"), "a==b");
}

#[test]
fn remove_and_append_keep_the_style() {
    let s = "Server=a;Database=b;Password=c";
    assert_eq!(remove(s, 0).unwrap(), "Database=b;Password=c");
    assert_eq!(remove(s, 1).unwrap(), "Server=a;Password=c");
    assert_eq!(remove(s, 2).unwrap(), "Server=a;Database=b");
    assert_eq!(remove("Server=a; Database=b;", 1).unwrap(), "Server=a; ");
    assert_eq!(append(s, "Encrypt", "True"), "Server=a;Database=b;Password=c;Encrypt=True");
    assert_eq!(append("Server=a;", "Encrypt", "True"), "Server=a;Encrypt=True;");
    assert_eq!(append("", "Server", "a;b"), "Server=\"a;b\"");
}

#[test]
fn unquoted_semicolon_in_password_explains_the_fix() {
    let s = "Server=sql01;Password=ab;cd;Database=App";
    let f = lint(s);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].severity, Severity::Error);
    assert_eq!(&s[f[0].range.clone()], "cd");
    assert!(f[0].message.contains("Password=\"ab;cd\""), "{}", f[0].message);
}

#[test]
fn quote_problems() {
    let s = "Password=\"abc;Database=App";
    let f = lint(s);
    assert!(f[0].message.contains("never closed"), "{}", f[0].message);
    assert_eq!(&s[f[0].range.clone()], "\"abc;Database=App");

    let s = "Password=ab\";Database=App";
    let f = lint(s);
    assert!(f[0].message.contains("Password='ab\"'"), "{}", f[0].message);

    let s = "Password=\"ab\"cd;Database=App";
    let f = lint(s);
    assert_eq!(&s[f[0].range.clone()], "cd");
    assert!(f[0].message.contains("Password='\"ab\"cd'"), "{}", f[0].message);
}

#[test]
fn sql_server_checks() {
    let s = "Server=a;Databse=b;Integrated Security=SSPI;User ID=u;Password=p;Data Source=c";
    let f = lint(s);
    let msgs: Vec<&str> = f.iter().map(|f| f.message.as_str()).collect();
    assert!(msgs.iter().any(|m| m.contains("did you mean `Database`")), "{msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("`Server` is set again later as `Data Source`")), "{msgs:?}");
    assert_eq!(msgs.iter().filter(|m| m.starts_with("Not used")).count(), 2, "{msgs:?}");
    // Other providers' settings are left alone.
    assert!(lint("Host=h;Database=d;Username=u;Password=p;SslMode=Require").is_empty());
    assert!(lint("Server=h;Database=d;Uid=u;Pwd=p;SslMode=Required;Port=3306").is_empty());
    assert!(lint("mongodb://u:p@h/db?retryWrites=true&w=majority").is_empty());
}

#[test]
fn entity_framework_inner_string_is_checked_in_place() {
    let s = "metadata=res://*/M.csdl;provider=System.Data.SqlClient;provider connection string=\"data source=.;initial catalog=A;Pasword=x\"";
    assert_eq!(kind(&parse(s)), Kind::EntityFramework);
    let f = lint(s);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(&s[f[0].range.clone()], "Pasword");
}

#[test]
fn kinds() {
    let k = |s| kind(&parse(s));
    assert_eq!(k("Server=.;Database=A;Trusted_Connection=True"), Kind::SqlServer);
    assert_eq!(k("Host=h;Database=d;Username=u"), Kind::Postgres);
    assert_eq!(k("DefaultEndpointsProtocol=https;AccountName=a;AccountKey=k=="), Kind::AzureStorage);
    assert_eq!(k("Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=n;SharedAccessKey=k="), Kind::ServiceBus);
    assert_eq!(k("Data Source=app.db"), Kind::Sqlite);
}

#[test]
fn masks_only_secrets() {
    assert_eq!(
        mask("Server=sql01;User ID=svc;Password=\"a;b\";Database=App").unwrap(),
        "Server=sql01;User ID=svc;Password=••••;Database=App"
    );
    assert_eq!(
        mask("AccountName=a;AccountKey=abc==").unwrap(),
        "AccountName=a;AccountKey=••••"
    );
    let ef = "metadata=m;provider connection string=\"data source=.;password=p\"";
    assert_eq!(
        mask(ef).unwrap(),
        "metadata=m;provider connection string=\"data source=.;password=••••\""
    );
    assert_eq!(mask("Password=ab;cd"), None);
}

#[test]
fn file_escaping_round_trips() {
    let mut r = Rng(7);
    for _ in 0..5_000 {
        let v = value(&mut r);
        let (back, map, bad) = decode_json(&json_string(&v));
        assert_eq!(back, v);
        assert!(bad.is_empty());
        assert_eq!(map.len(), v.len() + 1);
        let (back, map) = decode_xml(&xml_attr(&v));
        assert_eq!(back, v);
        assert_eq!(map.len(), v.len() + 1);
    }
}

#[test]
fn json_backslash_mistakes() {
    // `\S` is not JSON at all: the whole file fails, in both checkers.
    let bad = "{\n  \"ConnectionStrings\": {\n    \"Main\": \"Server=.\\SQLEXPRESS;Database=App\"\n  }\n}\n";
    for mut r in [
        crate::json::check(bad),
        crate::json_stream::check_chunks([bad]).report,
    ] {
        crate::explain::json(&mut r, [bad]);
        assert_eq!(r.errors(), 1, "{:?}", r.issues);
        let i = &r.issues[0];
        assert_eq!((i.line, i.column), (2, 21), "{i:?}");
        assert_eq!(&bad[i.range.clone()], "\\S");
        assert_eq!(i.path.as_deref(), Some("ConnectionStrings:Main"));
        assert!(i.message.contains("`\\\\S`"), "{}", i.message);
    }
    // `\t` is JSON, but a tab in a server name.
    let text = "{\n  \"ConnectionStrings\": {\n    \"Old\": \"Server=sql01\\test;Database=App\"\n  }\n}\n";
    let entries = crate::json::flatten(text).unwrap();
    let issues = lint_entries(Container::Json, text, &entries);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].severity, Severity::Warning);
    assert_eq!(&text[issues[0].range.clone()], "\\t");
    assert_eq!(issues[0].path.as_deref(), Some("ConnectionStrings:Old"));
}

#[test]
fn xml_problems_land_on_the_written_text() {
    let text = "<configuration>\n  <connectionStrings>\n    <add name=\"Main\" connectionString=\"Server=a&amp;b;Password=x;y;Databse=App\" />\n  </connectionStrings>\n</configuration>\n";
    let entries = crate::xml::flatten(text).unwrap();
    let issues = lint_entries(Container::Xml, text, &entries);
    let spots: Vec<&str> = issues.iter().map(|i| &text[i.range.clone()]).collect();
    assert_eq!(spots, ["y"], "{issues:?}");
    assert_eq!(issues[0].line, 2);
}

/// Prints `value \t written` lines for checking `quote_value` against .NET
/// (`cargo test -p np-formats print_quoted -- --ignored --nocapture`, then
/// feed the second column to `DbConnectionStringBuilder`).
#[test]
#[ignore]
fn print_quoted() {
    let mut r = Rng(1234);
    for _ in 0..3_000 {
        let v = value(&mut r);
        let s = format!("k={};z=1", quote_value(&v));
        println!(
            "{}\t{}",
            serde_json::to_string(&v).unwrap(),
            serde_json::to_string(&s).unwrap()
        );
    }
}

#[test]
fn join_stray_quotes_the_value_it_belongs_to() {
    let (t, k) = join_stray("Server=a;Password=ab;cd;Database=App").unwrap();
    assert_eq!(t, "Server=a;Password=\"ab;cd\";Database=App");
    assert_eq!(k, "Password");
    let (t, _) = join_stray("Server=a;Password=ab;cd").unwrap();
    assert_eq!(t, "Server=a;Password=\"ab;cd\"");
    let (t, _) = join_stray("Password=a\"b;c;d").unwrap();
    assert_eq!(t, "Password='a\"b;c';d");
    assert!(join_stray("Server=a;Database=b").is_none());
}

#[test]
fn library_strips_and_refills_secrets() {
    let s = "Server=sql01;User ID=svc;Password=\"p;w\";Database=App";
    let saved = strip_secrets(s).unwrap();
    assert_eq!(saved, "Server=sql01;User ID=svc;Password=\"\";Database=App");
    // Loaded over a string that has the password under another name.
    assert_eq!(
        fill_secrets(&saved, "Data Source=old;PWD=q"),
        "Server=sql01;User ID=svc;Password=\"q\";Database=App"
    );
    let ef = "metadata=m;provider connection string=\"data source=.;password=\"\"\"\"\"";
    assert_eq!(parse(ef).parts[1].value, "data source=.;password=\"\"");
    let filled = fill_secrets(ef, "metadata=m;provider connection string=\"password=x\"");
    let inner = parse(&filled).parts[1].value.clone();
    assert_eq!(parse(&inner).effective()[1], ("password".into(), "x".into()));
}

#[test]
fn adds_to_web_config() {
    let with = "<configuration>\r\n  <connectionStrings>\r\n    <add name=\"A\" connectionString=\"x\" />\r\n  </connectionStrings>\r\n</configuration>\r\n";
    let out = xml_add(with, "B", "Server=s;Password=a\"&<b").unwrap();
    assert_eq!(
        out,
        "<configuration>\r\n  <connectionStrings>\r\n    <add name=\"A\" connectionString=\"x\" />\r\n    <add name=\"B\" connectionString=\"Server=s;Password=a&quot;&amp;&lt;b\" />\r\n  </connectionStrings>\r\n</configuration>\r\n"
    );
    assert!(crate::xml::check(&out).issues.is_empty());
    assert!(xml_add(with, "a", "x").is_err());
    let without = "<?xml version=\"1.0\"?>\n<configuration>\n  <appSettings />\n</configuration>\n";
    let out = xml_add(without, "M", "Server=s").unwrap();
    assert_eq!(
        out,
        "<?xml version=\"1.0\"?>\n<configuration>\n  <connectionStrings>\n    <add name=\"M\" connectionString=\"Server=s\" />\n  </connectionStrings>\n  <appSettings />\n</configuration>\n"
    );
    let empty = "<configuration>\n  <connectionStrings />\n</configuration>";
    let out = xml_add(empty, "M", "Server=s").unwrap();
    assert_eq!(out, "<configuration>\n  <connectionStrings>\n    <add name=\"M\" connectionString=\"Server=s\" />\n  </connectionStrings>\n</configuration>");
}

#[test]
fn adds_to_appsettings() {
    let src = "{\n  \"ConnectionStrings\": {\n    \"A\": \"x\"\n  }\n}\n";
    let out = json_add(src, "B", "Server=.\\SQLEXPRESS;Password=\"q\"").unwrap();
    let entries = crate::json::flatten(&out).unwrap();
    let b = entries.iter().find(|e| e.path == "ConnectionStrings:B").unwrap();
    assert_eq!(b.value, "Server=.\\SQLEXPRESS;Password=\"q\"");
    assert!(crate::json::check(&out).issues.is_empty());
    assert!(json_add(src, "A", "y").is_err());
}

#[test]
fn new_section_is_laid_out_like_the_file() {
    let src = "{\n    \"AllowedHosts\": \"*\"\n}\n";
    let out = json_add(src, "Main", "Server=s").unwrap();
    assert_eq!(
        out,
        "{\n    \"AllowedHosts\": \"*\",\n    \"ConnectionStrings\": {\n        \"Main\": \"Server=s\"\n    }\n}\n"
    );
}

#[test]
fn edits_keep_the_quotes_they_can() {
    assert_eq!(set_value("pwd='a';x=1", 0, "b;c").unwrap(), "pwd='b;c';x=1");
    assert_eq!(set_value("pwd='a';x=1", 0, "it's").unwrap(), "pwd=it's;x=1");
    assert_eq!(set_value("pwd='a';x=1", 0, "it's;").unwrap(), "pwd=\"it's;\";x=1");
    assert_eq!(set_value("pwd=a;x=1", 0, "b").unwrap(), "pwd=b;x=1");
}

#[test]
fn key_names_and_redis_passwords() {
    use super::{is_secret_key, mask};
    assert!(!is_secret_key("SharedAccessKeyName"), "a name, not a key");
    assert!(is_secret_key("SharedAccessKey"));
    assert_eq!(
        mask("redis01:6379,password=FAKE-1,ssl=True,abortConnect=False").unwrap(),
        "redis01:6379,password=••••,ssl=True,abortConnect=False"
    );
    let sb = mask("Endpoint=sb://x.servicebus.windows.net/;SharedAccessKeyName=reader;SharedAccessKey=FAKE").unwrap();
    assert!(sb.contains("SharedAccessKeyName=reader") && sb.contains("SharedAccessKey=••••"), "{sb}");
    // A .NET string with a comma in a value is still read the .NET way.
    assert_eq!(mask("Server=db,1433;Password=FAKE").unwrap(), "Server=db,1433;Password=••••");
}

