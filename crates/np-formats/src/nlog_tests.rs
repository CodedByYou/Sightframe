use std::path::{Path, PathBuf};

use super::*;
use crate::config_sources::{Lookup, Origin, Sources};

const SITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/nlog/site");

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(Path::new(SITE).join(rel)).unwrap()
}

/// The fixture site as texts, at made-up paths (no disk reads).
fn site_sources() -> Sources {
    let root = PathBuf::from("/srv/site");
    let files = [
        "web.config",
        "Contoso.Api.runtimeconfig.json",
        "Contoso.Api.deps.json",
        "config/appsettings.json",
        "config/appsettings.Production.json",
        "config/appsettings.Staging.json",
        "config/auth.json",
        "config/auth.Production.json",
    ];
    Sources::from_texts(files.iter().map(|f| (root.join(f), fixture(f))).collect())
}

fn messages(issues: &[crate::Issue]) -> Vec<String> {
    issues.iter().map(|i| i.message.clone()).collect()
}

/// Without the "does not write exceptions" notes (tested in nlog_edit).
fn but_exceptions(mut issues: Vec<crate::Issue>) -> Vec<crate::Issue> {
    issues.retain(|i| !i.message.contains("does not write exceptions"));
    issues
}

fn find<'a>(issues: &'a [crate::Issue], needle: &str) -> &'a crate::Issue {
    issues
        .iter()
        .find(|i| i.message.contains(needle))
        .unwrap_or_else(|| panic!("no issue with {needle:?} in {:#?}", messages(issues)))
}

#[test]
fn renderers_nest_and_take_defaults() {
    let raw =
        "'${lowercase:inner=${configsetting:item=Logging.DbOn:default=false}}' x ${var:cs} ${cs}";
    let r = renderers(raw, 10);
    let names: Vec<&str> = r.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["lowercase", "configsetting", "var", "cs"]);
    let cs = &r[1];
    assert_eq!(cs.param(&["item"]), Some("Logging.DbOn"));
    assert_eq!(cs.named(&["default"]), Some("false"));
    assert_eq!(
        &raw[cs.range.start - 10..cs.range.end - 10],
        "${configsetting:item=Logging.DbOn:default=false}"
    );
    // Positional parameter, escaped colon.
    let r = renderers(r"${environment:MY\:VAR}", 0);
    assert_eq!(r[0].param(&["variable"]), Some("MY:VAR"));
    // Dots are sections; `\.` is a dot.
    assert_eq!(
        config_key("ConnectionStrings.Default"),
        "ConnectionStrings:Default"
    );
    assert_eq!(
        config_key(r"Hosts.api\.example\.test.Url"),
        "Hosts:api.example.test:Url"
    );
    // Unclosed: nothing, no panic.
    assert!(renderers("${configsetting:item=A", 0).is_empty());
}

#[test]
fn parses_targets_rules_variables_and_references() {
    let src = fixture("config/NLog.config");
    let cfg = parse(&src).unwrap();
    let kinds: Vec<(Option<&str>, &str)> = cfg
        .targets
        .iter()
        .map(|t| (t.name.as_deref(), t.kind.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (Some("file"), "asyncwrapper"),
            (None, "file"),
            (Some("database"), "asyncwrapper"),
            (None, "database"),
            (Some("audit"), "database"),
            (Some("legacy"), "database"),
            (Some("reports"), "database"),
            (Some("ops"), "file"),
        ]
    );
    // The unnamed Database target sits in the "database" wrapper, with its columns.
    let db = &cfg.targets[3];
    assert_eq!(db.wrapper, Some(2));
    assert_eq!(
        db.columns.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["@time", "@level", "@message"]
    );
    assert_eq!(
        cfg.variables
            .iter()
            .map(|v| v.0.as_str())
            .collect::<Vec<_>>(),
        ["logsDb"]
    );
    // The first logger has no writeTo (a level filter only).
    assert_eq!(
        cfg.rules[0]
            .write_to
            .iter()
            .map(|w| w.0.as_str())
            .collect::<Vec<_>>(),
        ["file", "databse"]
    );
    assert_eq!(&src[cfg.rules[0].write_to[1].1.clone()], "databse");
    assert_eq!(
        cfg.rules[1]
            .write_to
            .iter()
            .map(|w| w.0.as_str())
            .collect::<Vec<_>>(),
        ["audit", "legacy"]
    );

    let refs: Vec<(RefKind, &str, bool)> = cfg
        .references
        .iter()
        .map(|r| (r.kind, r.key.as_str(), r.db_connection))
        .collect();
    assert_eq!(
        refs,
        [
            (RefKind::ConfigSetting, "ConnectionStrings.Logs", true),
            (RefKind::ConfigSetting, "Auth.Authority", false),
            (RefKind::Variable, "logsDb", true),
            (RefKind::ConfigSetting, "ConnectionStrings.Audit", true),
            (RefKind::ConnectionStrings, "Legacy", true),
            (RefKind::Environment, "MACHINE_ROLE", false),
            (RefKind::ConfigSetting, "Logging.OpsEnabled", false),
        ]
    );
    let logs = &cfg.references[0];
    assert_eq!(
        &src[logs.range.clone()],
        "${configsetting:item=ConnectionStrings.Logs}"
    );
    assert_eq!(logs.context, "variable \u{201c}logsDb\u{201d}");
    assert_eq!(
        cfg.references[3].context,
        "target \u{201c}audit\u{201d} › connectionString"
    );
    assert_eq!(
        cfg.references[1].context,
        "target \u{201c}file\u{201d} › layout"
    );
    assert!(cfg.references[6].has_default);
    assert_eq!(
        file_paths(&cfg)
            .iter()
            .map(|a| a.value.as_str())
            .collect::<Vec<_>>(),
        [
            "${basedir}/logs/${shortdate}.log",
            r"D:\logs\${environment:MACHINE_ROLE}\ops.log",
            "${basedir}/logs/nlog-internal.log",
        ]
    );
}

#[test]
fn sources_follow_the_host_order() {
    let s = site_sources();
    assert!(s.net_core);
    assert_eq!(s.running_environment(), ("Production".to_string(), true));
    assert_eq!(s.environments, ["Production", "Staging"]);
    assert!(s.deps.is_some());

    // The environment file beats the base; another environment falls back to it.
    let logs = Lookup::Config("connectionStrings:LOGS".into());
    let prod = s.resolve(&logs, "Production");
    assert_eq!(
        s.file_label(prod.winner.unwrap()),
        "appsettings.Production.json"
    );
    let staging = s.resolve(&logs, "Staging");
    assert_eq!(s.file_label(staging.winner.unwrap()), "appsettings.json");
    assert_eq!(s.defs[staging.winner.unwrap()].value, "");

    // web.config's environment variable beats appsettings.
    let audit = s.resolve(
        &Lookup::Config("ConnectionStrings:Audit".into()),
        "Production",
    );
    let w = audit.winner.unwrap();
    assert_eq!(
        (s.defs[w].origin.clone(), s.file_label(w)),
        (Origin::EnvironmentVariable, "web.config")
    );

    // An app-added set (auth.json) with nothing else: its own layering.
    let auth = s.resolve(&Lookup::Config("Auth:Authority".into()), "Production");
    assert_eq!(s.file_label(auth.winner.unwrap()), "auth.Production.json");
    assert!(!auth.ambiguous);

    // A section is not a value.
    let sec = s.resolve(&Lookup::Config("ConnectionStrings".into()), "Production");
    assert!(!sec.found() && sec.section);

    // .NET Core: ConfigurationManager does not read web.config.
    let legacy = s.resolve(&Lookup::ConnectionString("legacy".into()), "Production");
    assert!(!legacy.found() && legacy.only_in_web_config);

    let names: Vec<String> = s.connection_strings().iter().map(|l| l.label()).collect();
    assert_eq!(
        names,
        [
            "connectionStrings › Legacy",
            "ConnectionStrings:Audit",
            "ConnectionStrings:Logs",
            "ConnectionStrings:Default"
        ]
    );
}

#[test]
fn app_added_file_and_appsettings_name_no_winner() {
    let s = Sources::from_texts(vec![
        (
            PathBuf::from("/a/appsettings.json"),
            r#"{"Smtp":{"Host":"mail-a"}}"#.into(),
        ),
        (
            PathBuf::from("/a/auth.json"),
            r#"{"Smtp":{"Host":"mail-b"}}"#.into(),
        ),
    ]);
    let r = s.resolve(&Lookup::Config("Smtp:Host".into()), "Production");
    assert!(r.ambiguous && r.winner.is_none());
    assert_eq!(r.candidates.len(), 2);
}

#[test]
fn framework_app_reads_web_config_connection_strings() {
    let web = r#"<configuration><connectionStrings><add name="Logs" connectionString="Server=x;Database=y" /></connectionStrings></configuration>"#;
    let s = Sources::from_texts(vec![(PathBuf::from("/a/web.config"), web.into())]);
    assert!(!s.net_core);
    let r = s.resolve(&Lookup::ConnectionString("Logs".into()), "Production");
    assert_eq!(s.defs[r.winner.unwrap()].value, "Server=x;Database=y");
    // No ASPNETCORE_ENVIRONMENT: Production is assumed.
    assert_eq!(s.running_environment(), ("Production".to_string(), false));
}

#[test]
fn health_of_the_fixture() {
    let src = fixture("config/NLog.config");
    let issues = but_exceptions(check(&src, &site_sources()));
    // The Logs string resolves for Production, but is empty for Staging.
    let staging = find(
        &issues,
        "ConnectionStrings:Logs is missing or empty for Staging",
    );
    assert_eq!(staging.severity, Severity::Info);
    assert!(
        !messages(&issues)
            .iter()
            .any(|m| m.contains("ConnectionStrings.Logs} finds nothing"))
    );
    // The Audit string comes from web.config's environment variable: fine.
    assert!(!messages(&issues).iter().any(|m| m.contains("Audit")));
    // connectionStringName in a .NET Core app.
    let legacy = find(&issues, "only in web.config, but this is a .NET (Core) app");
    assert_eq!(legacy.severity, Severity::Warning);
    assert_eq!(&src[legacy.range.clone()], "Legacy");
    // No connection string at all.
    let reports = find(
        &issues,
        "Database target \u{201c}reports\u{201d} has no connection string",
    );
    assert_eq!(reports.severity, Severity::Warning);
    // The wrapped Database target relies on the default provider.
    find(
        &issues,
        "Database target \u{201c}database\u{201d} sets no dbProvider",
    );
    assert!(
        !messages(&issues)
            .iter()
            .any(|m| m.contains("\u{201c}audit\u{201d} sets no dbProvider"))
    );
    // A writeTo typo.
    let typo = find(&issues, "writeTo names \u{201c}databse\u{201d}");
    assert_eq!(&src[typo.range.clone()], "databse");
    // An environment variable only the server can set.
    assert_eq!(find(&issues, "%MACHINE_ROLE%").severity, Severity::Info);
    // A default makes a missing value a note, not a warning.
    assert_eq!(find(&issues, "Logging.OpsEnabled").severity, Severity::Info);
    // The internal log writes nothing; the fix sets a level.
    let internal = find(&issues, "internalLogFile is set without internalLogLevel");
    let fixed = internal.fix.as_ref().unwrap().apply(&src);
    assert!(fixed.contains("<nlog internalLogLevel=\"Warn\" xmlns="));
    assert!(parse(&fixed).is_some());
    find(&issues, "autoReload=\"true\"");
    // No value ever appears in a message.
    for m in messages(&issues) {
        assert!(!m.contains("FakeOnly") && !m.contains("sql-prod"), "{m}");
    }
}

#[test]
fn missing_values_are_warnings_naming_the_files() {
    let nlog = r#"<nlog autoReload="true" throwConfigExceptions="true">
  <targets><target xsi:type="Database" name="db" connectionString="${configsetting:item=ConnectionStrings.Logz}" /></targets>
  <rules><logger name="*" writeTo="db" /></rules>
</nlog>"#;
    let s = Sources::from_texts(vec![
        (
            PathBuf::from("/a/appsettings.json"),
            r#"{"ConnectionStrings":{"Logs":"Server=x"}}"#.into(),
        ),
        (
            PathBuf::from("/a/appsettings.Development.json"),
            r#"{"ConnectionStrings":{"Logz":"Server=y"}}"#.into(),
        ),
    ]);
    let issues = but_exceptions(check(nlog, &s));
    assert_eq!(issues.len(), 1, "{:#?}", messages(&issues));
    let i = &issues[0];
    assert_eq!(i.severity, Severity::Warning);
    assert!(
        i.message.contains("finds nothing for Production (assumed"),
        "{}",
        i.message
    );
    assert!(
        i.message
            .contains("appsettings.json, appsettings.Development.json"),
        "{}",
        i.message
    );
    assert!(
        i.message.contains("Only Development set it"),
        "{}",
        i.message
    );
    assert!(
        i.message
            .contains("database target gets no connection string"),
        "{}",
        i.message
    );
    assert_eq!(
        (i.line, &nlog[i.range.clone()]),
        (1, "${configsetting:item=ConnectionStrings.Logz}")
    );
}

#[test]
fn explicit_off_internal_log_is_a_warning_and_missing_keys_name_the_env_var() {
    let nlog = r#"<nlog autoReload="true" internalLogLevel="Off" internalLogFile="c:\temp\nlog.log"><variable name="a" value="${configsetting:item=ConnectionStrings.Logs}"/></nlog>"#;
    let s = Sources::from_texts(vec![(PathBuf::from("/a/appsettings.json"), "{}".into())]);
    let issues = but_exceptions(check(nlog, &s));
    let off = find(&issues, "internalLogLevel is Off");
    assert_eq!(off.severity, Severity::Warning);
    let fixed = off.fix.as_ref().unwrap().apply(nlog);
    assert!(fixed.contains("internalLogLevel=\"Warn\""));
    let missing = find(&issues, "finds nothing");
    assert!(
        missing.message.contains("ConnectionStrings__Logs"),
        "{}",
        missing.message
    );
}

#[test]
fn no_config_files_is_one_note() {
    let nlog = r#"<nlog autoReload="true" throwConfigExceptions="true"><variable name="a" value="${configsetting:item=A}"/><variable name="b" value="${configsetting:item=B}"/></nlog>"#;
    let issues = but_exceptions(check(nlog, &Sources::default()));
    assert_eq!(messages(&issues).len(), 1, "{:#?}", messages(&issues));
    assert!(issues[0].message.starts_with("No appsettings"));
}

#[test]
fn quiet_config_gets_an_internal_log_fix() {
    let nlog = "<nlog>\n  <targets><target xsi:type=\"Null\" name=\"n\" /></targets>\n</nlog>";
    let issues = but_exceptions(check(nlog, &Sources::default()));
    let quiet = find(&issues, "NLog stops logging and says nothing");
    let fixed = quiet.fix.as_ref().unwrap().apply(nlog);
    assert!(fixed.starts_with(
        "<nlog internalLogLevel=\"Warn\" internalLogFile=\"${basedir}/logs/nlog-internal.log\">"
    ));
    // Unknown variable, and a Database target written as an element.
    let nlog = r#"<nlog autoReload="true" throwConfigExceptions="true"><targets>
<target xsi:type="Database" name="db"><connectionString>${var:missing}</connectionString></target>
</targets></nlog>"#;
    let issues = but_exceptions(check(nlog, &Sources::default()));
    assert_eq!(messages(&issues).len(), 1, "{:#?}", messages(&issues));
    assert!(issues[0].message.contains("no <variable> declares"));
}

#[test]
fn nlog_section_inside_web_config() {
    let web = r#"<configuration><configSections><section name="nlog" type="NLog.Config.ConfigSectionHandler, NLog"/></configSections>
<nlog autoReload="true" throwConfigExceptions="true"><targets><target xsi:type="Database" name="db" connectionStringName="Logs"/></targets>
<rules><logger name="*" writeTo="db"/></rules></nlog>
<connectionStrings><add name="Logs" connectionString="Server=x"/></connectionStrings></configuration>"#;
    assert!(is_nlog(Some("web.config"), web));
    let s = Sources::from_texts(vec![(PathBuf::from("/a/web.config"), web.into())]);
    assert!(
        but_exceptions(check(web, &s)).is_empty(),
        "{:#?}",
        messages(&but_exceptions(check(web, &s)))
    );
    assert!(!is_nlog(Some("appsettings.json"), "{}"));
}

#[test]
fn load_reads_the_parent_of_a_config_folder() {
    let dir = std::env::temp_dir().join(format!("np-nlog-load-{}", std::process::id()));
    let config = dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    for f in [
        "web.config",
        "Contoso.Api.runtimeconfig.json",
        "Contoso.Api.deps.json",
    ] {
        std::fs::copy(Path::new(SITE).join(f), dir.join(f)).unwrap();
    }
    for f in [
        "appsettings.json",
        "appsettings.Production.json",
        "auth.json",
        "NLog.config",
    ] {
        std::fs::copy(Path::new(SITE).join("config").join(f), config.join(f)).unwrap();
    }
    let s = Sources::load(&config);
    assert_eq!(s.app_root.as_deref(), Some(dir.as_path()));
    let labels: Vec<&str> = s.files.iter().map(|f| f.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "web.config",
            "config/appsettings.Production.json",
            "config/appsettings.json",
            "config/auth.json"
        ]
    );
    assert!(s.net_core);
    for f in [
        "web.config",
        "Contoso.Api.runtimeconfig.json",
        "Contoso.Api.deps.json",
    ] {
        std::fs::remove_file(dir.join(f)).unwrap();
    }
    for f in [
        "appsettings.json",
        "appsettings.Production.json",
        "auth.json",
        "NLog.config",
    ] {
        std::fs::remove_file(config.join(f)).unwrap();
    }
    std::fs::remove_dir(&config).unwrap();
    std::fs::remove_dir(&dir).unwrap();
}
