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

/// `appcmd list … /xml` as Windows Server 2025 (IIS 10) printed it in a test
/// VM: the elements only, blank lines between them, an empty
/// RuntimeVersion for "No managed code" and an unexpanded %SystemDrive%.
#[test]
fn windows_server_2025_output() {
    let pools = r#"<APPPOOL APPPOOL.NAME="DefaultAppPool" PipelineMode="Integrated" RuntimeVersion="v4.0" state="Started" />

<APPPOOL APPPOOL.NAME=".NET v4.5 Classic" PipelineMode="Classic" RuntimeVersion="v4.0" state="Started" />

<APPPOOL APPPOOL.NAME=".NET v4.5" PipelineMode="Integrated" RuntimeVersion="v4.0" state="Started" />

<APPPOOL APPPOOL.NAME="ApiPool" PipelineMode="Integrated" RuntimeVersion="" state="Started" />

<APPPOOL APPPOOL.NAME="LegacyPool" PipelineMode="Classic" RuntimeVersion="v4.0" state="Started" />
"#;
    let sites = r#"<SITE SITE.NAME="Default Web Site" SITE.ID="1" bindings="http/*:80:" state="Started" />

<SITE SITE.NAME="ApiSite" SITE.ID="2" bindings="http/*:8081:" state="Started" />

<SITE SITE.NAME="LegacySite" SITE.ID="3" bindings="http/*:8082:" state="Started" />
"#;
    let apps = r#"<APP path="/" APP.NAME="Default Web Site/" APPPOOL.NAME="DefaultAppPool" SITE.NAME="Default Web Site" />

<APP path="/reports" APP.NAME="Default Web Site/reports" APPPOOL.NAME="LegacyPool" SITE.NAME="Default Web Site" />

<APP path="/" APP.NAME="ApiSite/" APPPOOL.NAME="ApiPool" SITE.NAME="ApiSite" />

<APP path="/" APP.NAME="LegacySite/" APPPOOL.NAME="LegacyPool" SITE.NAME="LegacySite" />
"#;
    let vdirs = r#"<VDIR physicalPath="%SystemDrive%\inetpub\wwwroot" path="/" APP.NAME="Default Web Site/" VDIR.NAME="Default Web Site/" />

<VDIR physicalPath="C:\inetpub\wwwroot\reports" path="/" APP.NAME="Default Web Site/reports" VDIR.NAME="Default Web Site/reports/" />

<VDIR physicalPath="C:\inetpub\ApiSite" path="/" APP.NAME="ApiSite/" VDIR.NAME="ApiSite/" />

<VDIR physicalPath="C:\inetpub\LegacySite" path="/" APP.NAME="LegacySite/" VDIR.NAME="LegacySite/" />
"#;
    let wps = r#"<WP WP.NAME="9364" APPPOOL.NAME="LegacyPool" />

<WP WP.NAME="3956" APPPOOL.NAME="ApiPool" />

<WP WP.NAME="1200" APPPOOL.NAME="DefaultAppPool" />
"#;
    let wrap = |s: &str| format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<appcmd>\n{s}</appcmd>\n");
    for s in [
        Server::from_xml(pools, sites, apps, vdirs, Some(wps)).unwrap(),
        Server::from_xml(&wrap(pools), &wrap(sites), &wrap(apps), &wrap(vdirs), Some(&wrap(wps))).unwrap(),
    ] {
        let names: Vec<&str> = s.pools.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, [".NET v4.5", ".NET v4.5 Classic", "ApiPool", "DefaultAppPool", "LegacyPool"]);
        let api = s.pool("ApiPool").unwrap();
        assert_eq!(api.state, State::Started);
        assert_eq!(api.runtime_label(), "No managed code");
        assert_eq!(api.pipeline, "Integrated");
        assert_eq!(api.account(), r"IIS AppPool\ApiPool");
        assert_eq!(api.pids, [3956]);
        assert_eq!(s.pool("LegacyPool").unwrap().pipeline, "Classic");
        assert_eq!(s.sites.len(), 3);
        assert_eq!(s.site("ApiSite").unwrap().url("/").as_deref(), Some("http://localhost:8081"));
        assert_eq!(s.apps.len(), 4);
        let legacy: Vec<String> = s.apps_in_pool("LegacyPool").map(App::display_name).collect();
        assert_eq!(legacy, ["Default Web Site/reports", "LegacySite"]);
        let root = s.apps.iter().find(|a| a.site == "Default Web Site" && a.path == "/").unwrap();
        assert_eq!(root.physical_path, r"%SystemDrive%\inetpub\wwwroot");
    }
}


#[test]
fn pool_settings_are_read() {
    let s = demo();
    let api = s.pool("ApiPool").unwrap();
    assert_eq!(api.idle_minutes(), Some(0));
    assert!(api.never_sleeps());
    assert_eq!(api.auto_start, Some(true));
    let admin = s.pool("AdminPool").unwrap();
    assert_eq!(admin.recycle_minutes(), Some(29 * 60));
    assert_eq!(admin.auto_start, Some(false));
    // Not in the output: unknown, not a guessed default.
    let default = s.pool("DefaultAppPool").unwrap();
    assert_eq!(default.idle_timeout, None);
    assert!(!default.never_sleeps());
}

#[test]
fn timespans() {
    assert_eq!(timespan_minutes("00:20:00"), Some(20));
    assert_eq!(timespan_minutes("1.05:00:00"), Some(29 * 60));
    assert_eq!(timespan_minutes("00:00:00"), Some(0));
    assert_eq!(timespan_minutes("00:00:30.5"), Some(0));
    assert_eq!(timespan_minutes("nonsense"), None);
    assert_eq!(minutes_timespan(20), "00:20:00");
    assert_eq!(minutes_timespan(29 * 60), "1.05:00:00");
    assert_eq!(minutes_timespan(0), "00:00:00");
    assert_eq!(idle_label(Some(0)), "never stops when idle");
    assert_eq!(idle_label(Some(20)), "stops after 20 min idle");
    assert_eq!(recycle_label(Some(29 * 60)), "recycles every 29 h");
}

#[test]
fn changes_become_appcmd_commands() {
    let set = Change::PoolSettings {
        pool: "Api Pool".into(),
        settings: PoolSettings { runtime: Some(String::new()), ..PoolSettings::never_sleep() },
    };
    assert_eq!(
        set.commands(),
        [[
            "set",
            "apppool",
            "/apppool.name:Api Pool",
            "/managedRuntimeVersion:",
            "/startMode:AlwaysRunning",
            "/processModel.idleTimeout:00:00:00",
            "/autoStart:true",
        ]]
    );
    let mv = Change::MoveApp { app: "Default Web Site/reports".into(), to_pool: "ReportsPool".into() };
    assert_eq!(mv.commands(), [["set", "app", "Default Web Site/reports", "/applicationPool:ReportsPool"]]);
    let path = Change::PhysicalPath { app: "Default Web Site/reports".into(), path: r"D:\sites\reports".into() };
    assert_eq!(path.commands(), [["set", "vdir", "Default Web Site/reports/", r"/physicalPath:D:\sites\reports"]]);
    let root = Change::PhysicalPath { app: "Api/".into(), path: r"D:\sites\Api2".into() };
    assert_eq!(root.commands()[0][2], "Api/");
    let site = Change::AddSite {
        name: "Docs".into(),
        physical_path: r"C:\inetpub\Docs".into(),
        binding: "http/*:8090:".into(),
        pool: "DocsPool".into(),
    };
    assert_eq!(
        site.commands(),
        [
            vec!["add", "site", "/name:Docs", r"/physicalPath:C:\inetpub\Docs", "/bindings:http/*:8090:"],
            vec!["set", "app", "Docs/", "/applicationPool:DocsPool"],
        ]
    );
    assert_eq!(site.describe(), r"New site Docs on http :8090 in pool DocsPool, serving C:\inetpub\Docs.");
}

#[test]
fn copyable_script_quotes_for_cmd() {
    let changes = [
        Change::MoveApp { app: "Default Web Site/reports".into(), to_pool: "ReportsPool".into() },
        Change::PoolSettings {
            pool: "ApiPool".into(),
            settings: PoolSettings { runtime: Some(String::new()), ..Default::default() },
        },
    ];
    let s = script(&changes);
    assert!(s.contains("\r\n%windir%\\system32\\inetsrv\\appcmd.exe set app \"Default Web Site/reports\" /applicationPool:ReportsPool\r\n"), "{s}");
    assert!(s.contains("appcmd.exe set apppool /apppool.name:ApiPool /managedRuntimeVersion:\r\n"), "{s}");
    assert!(s.contains("REM Run Default Web Site/reports in pool ReportsPool."), "{s}");
}

#[test]
fn changes_apply_in_memory() {
    let mut s = demo();
    let reports = s.apps.iter().find(|a| a.site == "Default Web Site" && a.path != "/").unwrap().appcmd_id();
    let moved = Change::MoveApp { app: reports.clone(), to_pool: "ApiPool".into() };
    assert_eq!(moved.restarts(&s), ["Default Web Site/reports-legacy"]);
    moved.apply(&mut s);
    assert_eq!(s.app_by_id(&reports).unwrap().pool, "ApiPool");

    let pool = s.pool("DefaultAppPool").unwrap().clone();
    let wanted = PoolSettings { pipeline: Some("Integrated".into()), ..PoolSettings::never_sleep() };
    // Integrated already: only the rest is set.
    let changed = wanted.changed_from(&pool);
    assert_eq!(changed.pipeline, None);
    assert_eq!(changed.idle_minutes, Some(0));
    Change::PoolSettings { pool: pool.name.clone(), settings: changed }.apply(&mut s);
    assert!(s.pool("DefaultAppPool").unwrap().never_sleeps());

    Change::AddPool { name: "DocsPool".into(), settings: PoolSettings { runtime: Some(String::new()), ..Default::default() } }
        .apply(&mut s);
    Change::AddSite {
        name: "Docs".into(),
        physical_path: r"C:\inetpub\Docs".into(),
        binding: "http/*:8090:".into(),
        pool: "DocsPool".into(),
    }
    .apply(&mut s);
    assert_eq!(s.pool("DocsPool").unwrap().runtime_label(), "No managed code");
    assert_eq!(s.apps_in_pool("DocsPool").map(App::display_name).collect::<Vec<_>>(), ["Docs"]);
    assert_eq!(s.site("Docs").unwrap().url("/").as_deref(), Some("http://localhost:8090"));

    // The demo applies without IIS and without a backup.
    let mut s2 = demo();
    let applied = run::apply(&Source::Fixtures(demo_dir()), &mut s2, &[moved]).unwrap();
    assert_eq!(applied, run::Applied { backup: None, done: 1 });
}


/// `appcmd list apppool /config:* /xml` and `list app /config:* /xml` on
/// Windows Server 2025 (scratch pool and site in a test VM; one password
/// filled in here to check it is dropped).
#[test]
fn windows_server_2025_config_star() {
    let pools = r#"<?xml version="1.0" encoding="UTF-8"?>
<appcmd>
    <APPPOOL APPPOOL.NAME="NpScratchPool" PipelineMode="Integrated" RuntimeVersion="v4.0" state="Started">
        <add name="NpScratchPool" queueLength="1000" autoStart="true" enable32BitAppOnWin64="false" enableEmulationOnWinArm64="true" managedRuntimeVersion="v4.0" managedRuntimeLoader="webengine4.dll" enableConfigurationOverride="true" managedPipelineMode="Integrated" CLRConfigFile="" passAnonymousToken="true" startMode="OnDemand">
            <processModel identityType="SpecificUser" userName="CORP\svc-web" password="Secret;Pass" requestQueueDelegatorIdentity="" loadUserProfile="false" setProfileEnvironment="true" logonType="LogonBatch" manualGroupMembership="false" idleTimeout="00:20:00" idleTimeoutAction="Terminate" maxProcesses="1" shutdownTimeLimit="00:01:30" startupTimeLimit="00:01:30" pingingEnabled="true" pingInterval="00:00:30" pingResponseTime="00:01:30" logEventOnProcessModel="IdleTimeout" />
            <recycling disallowOverlappingRotation="false" disallowRotationOnConfigChange="false" logEventOnRecycle="Time, Requests, Schedule, Memory, IsapiUnhealthy, OnDemand, ConfigChange, PrivateMemory">
                <periodicRestart memory="0" privateMemory="0" requests="0" time="1.05:00:00">
                    <schedule>
                    </schedule>
                </periodicRestart>
            </recycling>
            <failure loadBalancerCapabilities="HttpLevel" orphanWorkerProcess="false" orphanActionExe="" orphanActionParams="" rapidFailProtection="true" rapidFailProtectionInterval="00:05:00" rapidFailProtectionMaxCrashes="5" autoShutdownExe="" autoShutdownParams="" />
            <cpu limit="0" action="NoAction" resetInterval="00:05:00" smpAffinitized="false" smpProcessorAffinityMask="4294967295" smpProcessorAffinityMask2="4294967295" processorGroup="0" numaNodeAssignment="MostAvailableMemory" numaNodeAffinityMode="Soft" />
            <environmentVariables>
            </environmentVariables>
        </add>
    </APPPOOL>

</appcmd>
"#;
    let apps = r#"<?xml version="1.0" encoding="UTF-8"?>
<appcmd>
    <APP path="/" APP.NAME="NpScratchSite/" APPPOOL.NAME="NpScratchPool" SITE.NAME="NpScratchSite">
        <application path="/" applicationPool="NpScratchPool" enabledProtocols="http" serviceAutoStartEnabled="false" serviceAutoStartProvider="" preloadEnabled="true">
            <virtualDirectoryDefaults path="" physicalPath="" userName="" password="" logonMethod="ClearText" allowSubDirConfig="true" />
            <virtualDirectory path="/" physicalPath="C:\inetpub\NpScratchSite" userName="" password="" logonMethod="ClearText" allowSubDirConfig="true" />
        </application>
    </APP>
</appcmd>
"#;
    let vdirs = r#"<appcmd><VDIR physicalPath="C:\inetpub\NpScratchSite" path="/" APP.NAME="NpScratchSite/" VDIR.NAME="NpScratchSite/" /></appcmd>"#;
    let sites = r#"<appcmd><SITE SITE.NAME="NpScratchSite" SITE.ID="4" bindings="http/*:8090:" state="Started" /></appcmd>"#;
    let s = Server::from_xml(pools, sites, apps, vdirs, None).unwrap();
    let p = s.pool("NpScratchPool").unwrap();
    assert_eq!(p.idle_minutes(), Some(20));
    assert_eq!(p.recycle_minutes(), Some(29 * 60));
    assert_eq!((p.auto_start, p.enable_32bit), (Some(true), Some(false)));
    assert_eq!(p.start_mode, "OnDemand");
    assert_eq!(p.account(), r"CORP\svc-web");
    assert!(!format!("{s:?}").contains("Secret"), "a password was kept");
    let a = s.app_by_id("NpScratchSite/").unwrap();
    assert_eq!(a.preload, Some(true));
    assert_eq!(a.pool, "NpScratchPool");
    assert_eq!(a.physical_path, r"C:\inetpub\NpScratchSite");
}


#[test]
fn folders_become_applications() {
    let s = demo();
    // The demo's /aspnet_client is a virtual directory, /v1 an application.
    assert_eq!(s.path_taken("Default Web Site", "/aspnet_client"), Some("a virtual directory"));
    assert_eq!(s.path_taken("Api", "/v1"), Some("an application"));
    assert_eq!(s.path_taken("Api", "/v1/"), Some("an application"));
    assert_eq!(s.path_taken("Api", "/admin-tools"), None);
    assert_eq!(s.site("Api").unwrap().hosts(), ["api.contoso.com"]);
    assert_eq!(s.site("Default Web Site").unwrap().hosts(), ["*"]);

    let add = Change::AddApp {
        site: "Api".into(),
        path: "/admin tools".into(),
        physical_path: r"D:\sites\prod\Api\admin tools".into(),
        pool: "ApiPool".into(),
    };
    assert_eq!(
        add.commands(),
        [
            vec!["add", "app", "/site.name:Api", "/path:/admin tools", r"/physicalPath:D:\sites\prod\Api\admin tools"],
            vec!["set", "app", "Api/admin tools", "/applicationPool:ApiPool"],
        ]
    );
    let mut s2 = s.clone();
    add.apply(&mut s2);
    assert_eq!(s2.path_taken("Api", "/admin tools"), Some("an application"));
    assert_eq!(s2.app_by_id("Api/admin tools").unwrap().pool, "ApiPool");
    assert!(script(&[add]).contains("\"/path:/admin tools\""));
}


#[test]
fn webdav_from_application_host_config() {
    let with = "<configuration><system.webServer><globalModules>\n<add name=\"StaticFileModule\" image=\"%windir%\\System32\\inetsrv\\static.dll\" />\n<add name=\"WebDAVModule\" image=\"%windir%\\System32\\inetsrv\\webdav.dll\" />\n</globalModules></system.webServer></configuration>";
    assert!(run::webdav_registered(with));
    assert!(!run::webdav_registered(&with.replace("WebDAVModule", "Other")));
    // Mentioned elsewhere (a site's <remove>) is not installed.
    assert!(!run::webdav_registered("<globalModules></globalModules><modules><remove name=\"WebDAVModule\" /></modules>"));
}


#[test]
fn server_facts_from_application_host_config() {
    let cfg = "<configuration><system.webServer>\n<globalModules>\n<add name=\"HttpLoggingModule\" image=\"x.dll\" />\n<add name=\"RewriteModule\" image=\"%SystemRoot%\\system32\\inetsrv\\rewrite.dll\" />\n</globalModules>\n<proxy enabled=\"true\" />\n</system.webServer></configuration>";
    assert_eq!(run::global_modules(cfg), ["HttpLoggingModule", "RewriteModule"]);
    assert!(run::proxy_enabled(cfg));
    assert!(!run::proxy_enabled(&cfg.replace("enabled=\"true\"", "enabled=\"false\"")));
    assert!(!run::proxy_enabled("<proxyStuff enabled=\"true\" />"));
}
