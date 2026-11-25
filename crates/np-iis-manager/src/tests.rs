use std::path::{Path, PathBuf};

use super::*;
use crate::run::Source;

fn demo_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/demo")
}

fn demo() -> Server {
    run::load(&Source::Fixtures(demo_dir())).unwrap()
}

#[test]
fn pools_are_read_with_config() {
    let s = demo();
    let names: Vec<&str> = s.pools.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["AdminPool", "ApiPool", "DefaultAppPool", "ReportsPool", "StagingApiPool"]);
    let admin = s.pool("AdminPool").unwrap();
    assert_eq!(admin.state, State::Stopped);
    assert_eq!(admin.account(), r"CORP\svc-admin");
    assert_eq!(admin.runtime_label(), "No managed code");
    let api = s.pool("ApiPool").unwrap();
    assert_eq!(api.account(), r"IIS AppPool\ApiPool");
    assert_eq!(api.start_mode, "AlwaysRunning");
    assert_eq!(api.pids, [4812]);
    let reports = s.pool("ReportsPool").unwrap();
    assert_eq!(reports.pipeline, "Classic");
    assert_eq!(reports.runtime_label(), ".NET CLR v4.0");
    assert_eq!(reports.account(), r"NT AUTHORITY\NETWORK SERVICE");
    // Defaults when /config has no value.
    assert_eq!(s.pool("DefaultAppPool").unwrap().start_mode, "OnDemand");
}

#[test]
fn pools_join_their_sites_and_apps() {
    let s = demo();
    let api: Vec<String> = s.apps_in_pool("ApiPool").map(App::display_name).collect();
    assert_eq!(api, ["Api", "Api/v1"]);
    assert_eq!(s.sites_in_pool("ApiPool"), ["Api"]);
    // One pool serving apps of two sites.
    let reports: Vec<String> = s.apps_in_pool("ReportsPool").map(App::display_name).collect();
    assert_eq!(reports, ["Default Web Site/reports-legacy", "Reports"]);
    assert_eq!(s.sites_in_pool("ReportsPool"), ["Default Web Site", "Reports"]);
    // Every app found its root folder (not the aspnet_client vdir).
    for a in &s.apps {
        assert!(!a.physical_path.is_empty(), "{}", a.display_name());
    }
    let root = s.apps.iter().find(|a| a.site == "Default Web Site" && a.path == "/").unwrap();
    assert_eq!(root.physical_path, r"%SystemDrive%\inetpub\wwwroot");
}

#[test]
fn bindings_and_urls() {
    let s = demo();
    let api = s.site("Api").unwrap();
    assert_eq!(api.bindings.len(), 2);
    assert_eq!(api.bindings[0].label(), "https :443 api.contoso.com");
    assert_eq!(api.url("/v1").as_deref(), Some("https://api.contoso.com/v1"));
    let dws = s.site("Default Web Site").unwrap();
    assert_eq!(dws.url("/").as_deref(), Some("http://localhost"));
    assert_eq!(dws.bindings[1].label(), "net.tcp :808");
    assert_eq!(dws.bindings[1].url("/"), None);
    assert_eq!(s.site("Admin").unwrap().url("/").as_deref(), Some("https://localhost:8443"));
    assert_eq!(s.site("Reports").unwrap().url("/").as_deref(), Some("http://10.0.0.12:8080"));
    // IPv6 address binding.
    let b = Binding::parse("https/[::1]:8443:").unwrap();
    assert_eq!((b.ip.as_str(), b.port.as_str(), b.host.as_str()), ("[::1]", "8443", ""));
}

#[test]
fn states_refresh_without_reloading_config() {
    let mut s = demo();
    s.update_states(
        r#"<appcmd><APPPOOL APPPOOL.NAME="ApiPool" state="Stopped" /></appcmd>"#,
        r#"<appcmd><SITE SITE.NAME="Admin" state="Started" /></appcmd>"#,
        Some("<appcmd></appcmd>"),
    )
    .unwrap();
    assert_eq!(s.pool("ApiPool").unwrap().state, State::Stopped);
    assert!(s.pool("ApiPool").unwrap().pids.is_empty());
    assert_eq!(s.site("Admin").unwrap().state, State::Started);
    // Config untouched.
    assert_eq!(s.pool("ApiPool").unwrap().start_mode, "AlwaysRunning");
}

#[test]
fn actions_build_appcmd_arguments_and_apply() {
    assert_eq!(
        Action::RecyclePool.appcmd_args("Api Pool"),
        ["recycle", "apppool", "/apppool.name:Api Pool"]
    );
    assert_eq!(Action::StopSite.appcmd_args("Admin"), ["stop", "site", "/site.name:Admin"]);
    let mut s = demo();
    let src = Source::Fixtures(demo_dir());
    run::perform(&src, &mut s, Action::StopPool, "ApiPool").unwrap();
    assert_eq!(s.pool("ApiPool").unwrap().state, State::Stopped);
    run::perform(&src, &mut s, Action::StartSite, "Admin").unwrap();
    assert_eq!(s.site("Admin").unwrap().state, State::Started);
}

#[test]
fn appcmd_errors_read_as_sentences() {
    assert_eq!(
        run::error_message(r#"ERROR ( message:Cannot find APPPOOL object with identifier "X". )"#, ""),
        r#"Cannot find APPPOOL object with identifier "X"."#
    );
    assert!(
        run::error_message("ERROR ( message:Cannot read configuration file due to insufficient permissions )", "")
            .contains("administrator")
    );
}

#[test]
fn environment_variables_expand() {
    let env = |n: &str| (n.eq_ignore_ascii_case("SystemDrive")).then(|| "C:".to_string());
    assert_eq!(expand_vars(r"%SystemDrive%\inetpub", env), r"C:\inetpub");
    assert_eq!(expand_vars(r"%Unknown%\x", env), r"%Unknown%\x");
    assert_eq!(expand_vars("50% off", env), "50% off");
}

#[test]
fn demo_paths_map_into_the_fixture_drives() {
    let src = Source::Fixtures(demo_dir());
    let p = local_path(&src, r"D:\sites\prod\Api");
    assert!(p.join("web.config").is_file(), "{}", p.display());
    let p = local_path(&src, r"%SystemDrive%\inetpub\wwwroot");
    assert!(p.join("web.config").is_file(), "{}", p.display());
}

#[test]
fn garbage_is_an_error_not_a_panic() {
    // Cut-off output: an error or nothing, never a panic.
    if let Ok(s) = Server::from_xml("<appcmd><APPPOOL", "", "", "", None) {
        assert!(s.pools.is_empty());
    }
    let empty = Server::from_xml("", "", "", "", None).unwrap();
    assert!(empty.pools.is_empty() && empty.sites.is_empty());
}
