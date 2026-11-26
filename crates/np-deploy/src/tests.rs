use std::fs;
use std::path::{Path, PathBuf};

use super::*;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

/// A published package and the site folder it goes to.
fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (pkg, site) = (dir.path().join("publish"), dir.path().join("site"));
    // The package: new build, configs with placeholders, a sub-app folder.
    write(&pkg, "Contoso.Api.dll", "new build");
    write(&pkg, "Contoso.Api.deps.json", "{\"runtimeTarget\":{}}");
    write(
        &pkg,
        "Contoso.Api.runtimeconfig.json",
        "{\"runtimeOptions\":{}}",
    );
    write(&pkg, "Lib.dll", "same");
    write(
        &pkg,
        "web.config",
        "<configuration><system.webServer><aspNetCore processPath=\"dotnet\" arguments=\".\\Contoso.Api.dll\" /></system.webServer></configuration>",
    );
    write(
        &pkg,
        "appsettings.json",
        "{\"ConnectionStrings\":{\"Main\":\"#{MainDb}#\"},\"Features\":{\"NewThing\":true},\"Logging\":{\"Level\":\"Info\"}}",
    );
    write(
        &pkg,
        "appsettings.Production.json",
        "{\"Api\":{\"Key\":\"__ApiKey__\"}}",
    );
    write(
        &pkg,
        "Views/web.config",
        "<configuration><system.web /></configuration>",
    );
    write(&pkg, "api/Other.dll", "the package's copy of another app");
    write(&pkg, "wwwroot/site.css", "body{}");
    // The server: real settings, logs, a sub-application in api/.
    write(&site, "Contoso.Api.dll", "old build");
    write(&site, "Lib.dll", "same");
    write(
        &site,
        "web.config",
        "<configuration><system.webServer><aspNetCore processPath=\"dotnet\" arguments=\".\\Contoso.Api.dll\" /></system.webServer></configuration>",
    );
    write(
        &site,
        "appsettings.json",
        "{\"ConnectionStrings\":{\"Main\":\"Server=sql01;Database=Main\"},\"Logging\":{\"Level\":\"Warning\"}}",
    );
    write(&site, "logs/stdout_1.log", "…");
    write(&site, "api/Other.dll", "the server's other app");
    (dir, pkg, site)
}

#[test]
fn the_plan_keeps_server_configs_and_other_apps() {
    let (_d, pkg, site) = setup();
    let skips = nested(
        &site,
        &[
            (site.join("api"), "application /api".into()),
            (site.join("../elsewhere"), "x".into()),
        ],
    );
    assert_eq!(
        skips,
        [Skip {
            rel: "api".into(),
            what: "application /api".into()
        }]
    );
    let p = plan(&pkg, &site, &skips, &[], &Rules::default()).unwrap();

    assert_eq!(p.changed, ["Contoso.Api.dll"]);
    // The runtime files and a folder's web.config come from the package;
    // appsettings.Production.json is new on the server, so it is copied.
    assert_eq!(
        p.new_files,
        [
            "Contoso.Api.deps.json",
            "Contoso.Api.runtimeconfig.json",
            "Views/web.config",
            "appsettings.Production.json",
            "wwwroot/site.css"
        ]
    );
    assert_eq!(p.unchanged, 1); // Lib.dll
    assert_eq!(
        p.new_configs(),
        [(
            "appsettings.Production.json".to_string(),
            "used when ASPNETCORE_ENVIRONMENT is Production".to_string()
        )]
    );
    // Server's root configs kept: the new setting is named, not its value.
    let app = p.kept.iter().find(|k| k.rel == "appsettings.json").unwrap();
    assert!(app.differs);
    assert_eq!(app.new_keys, ["Features:NewThing"]);
    assert!(app.placeholder_keys.is_empty());
    let wc = p.kept.iter().find(|k| k.rel == "web.config").unwrap();
    assert!(!wc.differs && wc.warnings.is_empty());
    // The other application's folder is left alone.
    assert_eq!(p.skipped, [(skips[0].clone(), 1)]);
    // The log only on the server: left alone. (Files in other apps' folders
    // are not counted again.)
    write(&site, "api/only-there.txt", "x");
    let p_again = plan(&pkg, &site, &skips, &[], &Rules::default()).unwrap();
    assert_eq!(p.server_only, 1);
    assert_eq!(p_again.server_only, 1);
    // Placeholders: in the copied production file (the kept one has none).
    assert_eq!(p.placeholders.len(), 1, "{:?}", p.placeholders);
    assert_eq!(p.placeholders[0].text, "__ApiKey__");
    assert_eq!(p.placeholders[0].rel, "appsettings.Production.json");

    // Asked to deploy the other app's folder too.
    let p2 = plan(&pkg, &site, &skips, &["api".into()], &Rules::default()).unwrap();
    assert!(p2.changed.contains(&"api/Other.dll".to_string()));
    assert!(p2.skipped.is_empty());
}

#[test]
fn a_kept_web_config_must_still_start_the_app() {
    let (_d, pkg, site) = setup();
    // The new build renamed the DLL; the server's web.config still names the old one…
    fs::rename(pkg.join("Contoso.Api.dll"), pkg.join("Contoso.Service.dll")).unwrap();
    fs::remove_file(site.join("Contoso.Api.dll")).unwrap();
    let p = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
    let wc = p.kept.iter().find(|k| k.rel == "web.config").unwrap();
    assert_eq!(wc.warnings.len(), 1);
    assert!(wc.warnings[0].starts_with("Contoso.Api.dll is not in this folder"));
}

#[test]
fn placeholder_patterns() {
    let text = "a=#{Db.Password}#\nb=__ConnectionString__\nc=$(ApiKey)\nd={{ secret }}\ne=REPLACE_ME\nf=${Token}\ng=YourPassword123\nh=snake_case_value and __init stays";
    let found: Vec<String> = placeholders("appsettings.json", text)
        .into_iter()
        .map(|p| p.text)
        .collect();
    assert_eq!(
        found,
        [
            "#{Db.Password}#",
            "__ConnectionString__",
            "$(ApiKey)",
            "{{ secret }}",
            "REPLACE_ME",
            "${Token}",
            "YourPassword123"
        ]
    );
    // NLog's ${basedir} is not a placeholder.
    assert!(
        placeholders(
            "NLog.config",
            "<nlog><target fileName=\"${basedir}/logs/${shortdate}.log\" /></nlog>"
        )
        .is_empty()
    );
}

#[test]
fn settings_files_are_found_wherever_they_are() {
    let (_dir, pkg, site) = setup();
    // Named by its name, in a folder that also holds a DLL.
    write(
        &pkg,
        "config/appsettings.json",
        "{\"Db\":\"#{Db}#\",\"NewFlag\":true}",
    );
    write(
        &site,
        "config/appsettings.json",
        "{\"Db\":\"Server=sql01\"}",
    );
    write(&pkg, "config/Helper.dll", "new helper");
    write(&site, "config/Helper.dll", "old helper");
    // Named in web.config (configSource), in a folder of any name.
    write(
        &site,
        "web.config",
        "<configuration><connectionStrings configSource=\"settings\\db.config\" /></configuration>",
    );
    write(&pkg, "settings/db.config", "<connectionStrings />");
    write(
        &site,
        "settings/db.config",
        "<connectionStrings><add name=\"Main\" connectionString=\"Server=sql01\" /></connectionStrings>",
    );
    // Compiled into the main DLL: AddJsonFile("cfg/feature.json").
    let utf16: Vec<u8> = "cfg/feature.json"
        .encode_utf16()
        .flat_map(|c| c.to_le_bytes())
        .collect();
    // At an odd offset, as in an assembly's string heap.
    let mut dll = b"MZ\0\0\x21".to_vec();
    dll.extend(&utf16);
    dll.extend([0, 0]);
    fs::write(pkg.join("Contoso.Api.dll"), &dll).unwrap();
    write(&pkg, "cfg/feature.json", "{\"A\":1}");
    write(&site, "cfg/feature.json", "{\"A\":2}");
    // The server's own secret in an unremarkable file.
    write(&pkg, "data/mail.json", "{\"Smtp\":{\"Password\":\"\"}}");
    write(
        &site,
        "data/mail.json",
        "{\"Smtp\":{\"Password\":\"hunter2\"}}",
    );
    // Front-end data with none of that: deployed.
    write(&pkg, "wwwroot/i18n/en.json", "{\"hello\":\"Hello\"}");
    write(&site, "wwwroot/i18n/en.json", "{\"hello\":\"Hi\"}");

    let p = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
    let why = |rel: &str| p.kept.iter().find(|k| k.rel == rel).map(|k| k.why.clone());
    assert!(
        why("config/appsettings.json")
            .unwrap()
            .contains("by its name")
    );
    assert!(
        why("settings/db.config").unwrap().contains("web.config"),
        "{:?}",
        why("settings/db.config")
    );
    assert!(why("cfg/feature.json").unwrap().contains("Contoso.Api.dll"));
    assert!(why("data/mail.json").unwrap().contains("secrets"));
    assert_eq!(
        p.kept
            .iter()
            .find(|k| k.rel == "config/appsettings.json")
            .unwrap()
            .new_keys,
        vec!["NewFlag"]
    );
    assert!(p.changed.contains(&"config/Helper.dll".to_string()));
    assert!(p.changed.contains(&"wwwroot/i18n/en.json".to_string()));
    assert!(why("wwwroot/i18n/en.json").is_none());

    // Taken from the package when the user says so.
    let rules = Rules {
        take: vec!["cfg/feature.json".into()],
        ..Rules::default()
    };
    let p = plan(&pkg, &site, &[], &[], &rules).unwrap();
    assert!(p.changed.contains(&"cfg/feature.json".to_string()));
    assert!(
        p.taken
            .iter()
            .any(|(f, w)| f == "cfg/feature.json" && w.contains("Contoso.Api.dll"))
    );
}

#[test]
fn logs_in_a_package_are_never_deployed() {
    let (_dir, pkg, site) = setup();
    write(&pkg, "logs/stdout_1.log", "the build machine's log");
    write(&pkg, "logs/.keep", "");
    write(&pkg, "trace.log", "x");
    let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
    assert_eq!(plan.logs_skipped, 2); // .keep is hidden, as everywhere
    assert!(
        !plan
            .changed
            .iter()
            .chain(&plan.new_files)
            .any(|f| f.contains("log"))
    );
}

#[test]
fn wildcards() {
    assert!(matches("appsettings*.json", "appsettings.Production.json"));
    assert!(matches("appsettings*.json", "AppSettings.json"));
    assert!(!matches("appsettings*.json", "myappsettings.json"));
    assert!(matches("*.config", "NLog.config"));
    assert!(matches("*.dll.config", "Contoso.Api.dll.config"));
    assert!(!matches("web.config", "web.config.bak"));
}

mod deploying {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use super::*;
    use crate::run::{Deploy, OFFLINE_FILE, State, unfinished};

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn deploy_then_roll_back() {
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let skips = nested(&site, &[(site.join("api"), "application /api".into())]);
        let plan = plan(&pkg, &site, &skips, &[], &Rules::default()).unwrap();
        let never = AtomicBool::new(false);

        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        d.take_offline("<h1>Updating</h1>").unwrap();
        assert!(read(&site.join(OFFLINE_FILE)).contains("Updating"));
        d.wait_unlocked(Duration::from_secs(2), &never).unwrap();
        let mut seen = 0;
        d.copy(&never, |done, _| seen = done).unwrap();
        assert_eq!(seen, plan.new_files.len() + plan.changed.len());
        d.bring_online().unwrap();
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(d.journal.state, State::Done);

        // New build in, the server's settings and the other app untouched.
        assert_eq!(read(&site.join("Contoso.Api.dll")), "new build");
        assert!(site.join("wwwroot/site.css").is_file());
        assert!(read(&site.join("appsettings.json")).contains("sql01"));
        assert_eq!(read(&site.join("api/Other.dll")), "the server's other app");
        assert!(site.join("logs/stdout_1.log").is_file());

        // Rolled back: old build, new files gone.
        d.rollback().unwrap();
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
        assert!(!site.join("wwwroot/site.css").exists());
        assert!(!site.join("Contoso.Api.deps.json").exists());
        assert!(read(&site.join("appsettings.json")).contains("sql01"));
        assert_eq!(d.journal.state, State::RolledBack);
        assert!(unfinished(&deploys).is_empty());
        // The folder made for wwwroot/site.css is gone again.
        assert!(!site.join("wwwroot").exists());
    }

    #[test]
    fn a_stop_before_copying_touches_nothing_and_comes_back_online() {
        // As when the application keeps its DLL locked: rolled back without
        // copying anything, the unchanged files are not written (a locked
        // one would fail) and app_offline.htm goes.
        let (dir, pkg, site) = setup();
        let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &dir.path().join("deploys")).unwrap();
        d.take_offline("down").unwrap();
        d.unlock_wait = Duration::from_millis(300);
        // A file that cannot be written stands in for the locked DLL.
        let dll = site.join("Contoso.Api.dll");
        let before = fs::metadata(&dll).unwrap().permissions();
        let mut perms = before.clone();
        perms.set_readonly(true);
        fs::set_permissions(&dll, perms).unwrap();
        d.rollback().unwrap();
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(read(&dll), "old build");
        fs::set_permissions(&dll, before.clone()).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_put_back_keeps_the_site_offline() {
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let never = AtomicBool::new(false);
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        d.take_offline("down").unwrap();
        d.copy(&never, |_, _| {}).unwrap();
        // The new DLL can't be replaced now.
        let dll = site.join("Contoso.Api.dll");
        let before = fs::metadata(&dll).unwrap().permissions();
        let mut perms = before.clone();
        perms.set_readonly(true);
        fs::set_permissions(&dll, perms).unwrap();
        d.unlock_wait = Duration::from_millis(300);
        let e = d.rollback().unwrap_err();
        assert!(e.contains("stays offline"), "{e}");
        assert!(site.join(OFFLINE_FILE).exists());
        assert_eq!(unfinished(&deploys).len(), 1);
        // Freed: rolling back again finishes.
        fs::set_permissions(&dll, before.clone()).unwrap();
        unfinished(&deploys)[0].rollback().unwrap();
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(read(&dll), "old build");
    }

    #[test]
    fn rolling_back_a_finished_deploy_goes_offline_first() {
        // The deploy is done and the site online; a file can't be put back:
        // the site must be offline (not serving old and new together), and
        // the rollback listed as unfinished.
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let never = AtomicBool::new(false);
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        d.take_offline("down").unwrap();
        d.copy(&never, |_, _| {}).unwrap();
        d.bring_online().unwrap();
        assert!(unfinished(&deploys).is_empty());
        let dll = site.join("Contoso.Api.dll");
        let before = fs::metadata(&dll).unwrap().permissions();
        let mut perms = before.clone();
        perms.set_readonly(true);
        fs::set_permissions(&dll, perms).unwrap();
        d.unlock_wait = Duration::from_millis(300);
        let e = d.rollback().unwrap_err();
        assert!(e.contains("stays offline") && !e.contains(".."), "{e}");
        assert!(site.join(OFFLINE_FILE).exists());
        let left = unfinished(&deploys);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].journal.state, State::RollingBack);
        // Freed: the banner's Roll back finishes and brings it online.
        fs::set_permissions(&dll, before).unwrap();
        unfinished(&deploys)[0].rollback().unwrap();
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(read(&dll), "old build");

        // A clean rollback of a finished deploy: offline during, online after.
        let mut d2 = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        d2.take_offline("down").unwrap();
        d2.copy(&never, |_, _| {}).unwrap();
        d2.bring_online().unwrap();
        d2.rollback().unwrap();
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(read(&dll), "old build");
        assert!(unfinished(&deploys).is_empty());
    }

    #[test]
    fn prepared_next_to_the_site_then_swapped() {
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let skips = nested(&site, &[(site.join("api"), "application /api".into())]);
        let plan = plan(&pkg, &site, &skips, &[], &Rules::default()).unwrap();
        assert_eq!(plan.programs(), ["Contoso.Api.dll"]);
        let never = AtomicBool::new(false);
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        d.prepare(&never, |_, _| {}).unwrap();
        let stage = d.journal.staged.clone().unwrap();
        assert!(stage.starts_with(site.parent().unwrap()) && !stage.starts_with(&site));
        assert!(stage.join("Contoso.Api.dll").is_file());
        // New non-program files go in first, still online.
        // (Not the new appsettings.Production.json, Views/web.config or the
        // runtime files: configuration waits for the offline part.)
        assert_eq!(d.journal.online_first, 1);
        assert_eq!(d.journal.files[0].rel, "wwwroot/site.css");
        d.copy_new_files(&never, |_, _| {}).unwrap();
        assert!(site.join("wwwroot/site.css").is_file());
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
        d.take_offline("down").unwrap();
        d.copy(&never, |_, _| {}).unwrap();
        // Renamed in: gone from the stage, in the site.
        assert!(!stage.join("Contoso.Api.dll").exists());
        assert_eq!(read(&site.join("Contoso.Api.dll")), "new build");
        d.bring_online().unwrap();
        assert!(!stage.exists());
        d.rollback().unwrap();
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
    }

    #[test]
    fn static_files_only_need_no_downtime() {
        let (_dir, pkg, site) = setup();
        fs::write(pkg.join("Contoso.Api.dll"), "old build").unwrap();
        let skips = nested(&site, &[(site.join("api"), "application /api".into())]);
        let plan = plan(&pkg, &site, &skips, &[], &Rules::default()).unwrap();
        assert!(plan.programs().is_empty(), "{:?}", plan.programs());
        assert!(!plan.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn backups_are_hard_links_next_to_the_site() {
        use std::os::unix::fs::MetadataExt;
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        let backup = d.journal.backup.clone().unwrap();
        assert!(backup.starts_with(site.parent().unwrap()) && !backup.starts_with(&site));
        // The same data, not a copy.
        let ino = |p: &Path| fs::metadata(p).unwrap().ino();
        assert_eq!(
            ino(&backup.join("Contoso.Api.dll")),
            ino(&site.join("Contoso.Api.dll"))
        );
        d.bring_online().unwrap();
        // Only the newest three backups of finished deploys stay.
        for _ in 0..4 {
            let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
            d.bring_online().unwrap();
        }
        let n = fs::read_dir(site.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".backup"))
            .count();
        // The newest three, the last one made included.
        assert_eq!(n, 3);
        let last = fs::read_dir(&deploys)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .max_by_key(|n| {
                let n = n.to_string_lossy().into_owned();
                let (t, k) = n
                    .split_once('-')
                    .map(|(t, k)| (t.to_owned(), k.to_owned()))
                    .unwrap_or((n, "0".into()));
                (t.parse::<u64>().unwrap(), k.parse::<u64>().unwrap())
            });
        let last = format!(".site.npdeploy-{}.backup", last.unwrap().to_string_lossy());
        assert!(site.parent().unwrap().join(last).is_dir());
    }

    #[test]
    fn a_deploy_cut_short_is_found_and_rolled_back() {
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let stop = AtomicBool::new(false);
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
        d.take_offline("down").unwrap();
        // Stop after the second file, as if the app were closed.
        let r = d.copy(&stop, |done, _| {
            if done == 2 {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        assert!(r.is_err());
        drop(d);
        // Next start: found, still offline.
        let mut left = unfinished(&deploys);
        assert_eq!(left.len(), 1);
        assert!(site.join(OFFLINE_FILE).exists());
        left[0].rollback().unwrap();
        assert!(!site.join(OFFLINE_FILE).exists());
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
        assert!(!site.join("Contoso.Api.deps.json").exists());
        assert!(unfinished(&deploys).is_empty());
    }

    #[test]
    fn an_unfinished_deploy_blocks_the_next_and_a_stale_rollback_is_refused() {
        let (dir, pkg, site) = setup();
        let deploys = dir.path().join("deploys");
        let plan1 = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let stop = AtomicBool::new(false);
        // Left unfinished (the app was closed mid-way).
        let mut first = Deploy::start(&plan1, "Api/", &pkg, &site, &deploys).unwrap();
        first.copy_new_files(&stop, |_, _| {}).unwrap();
        let e = Deploy::start(&plan1, "Api/", &pkg, &site, &deploys)
            .err()
            .unwrap();
        assert_eq!(e, crate::run::UNFINISHED);
        // A deploy finished after an older one (e.g. made by an earlier
        // version without this check): the older one's rollback is refused.
        let first_dir = first.dir.clone();
        let mut j = first.journal.clone();
        j.state = State::Done;
        fs::write(
            first_dir.join("journal.json"),
            serde_json::to_string(&j).unwrap(),
        )
        .unwrap();
        let plan2 = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let mut second = Deploy::start(&plan2, "Api/", &pkg, &site, &deploys).unwrap();
        second.copy(&stop, |_, _| {}).unwrap();
        second.bring_online().unwrap();
        write(&site, "Contoso.Api.dll", "second build");
        let mut stale = Deploy::open(&first_dir).unwrap();
        let e = stale.rollback().unwrap_err();
        assert!(e.contains("later deploy"), "{e}");
        assert_eq!(read(&site.join("Contoso.Api.dll")), "second build");
        assert!(!site.join(OFFLINE_FILE).exists());
        // The newest one still rolls back.
        second.rollback().unwrap();
    }

    #[test]
    fn someone_elses_app_offline_is_left_alone() {
        let (dir, pkg, site) = setup();
        write(
            &site,
            OFFLINE_FILE,
            "<p>Planned maintenance until 18:00</p>",
        );
        let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
        let mut d = Deploy::start(&plan, "Api/", &pkg, &site, &dir.path().join("deploys")).unwrap();
        let e = d.take_offline("ours").unwrap_err();
        assert!(e.contains("did not put there"), "{e}");
        assert_eq!(
            read(&site.join(OFFLINE_FILE)),
            "<p>Planned maintenance until 18:00</p>"
        );
        // Rolling back (nothing copied) leaves it too.
        d.rollback().unwrap();
        assert!(site.join(OFFLINE_FILE).exists());
    }
}

#[test]
fn a_new_setting_with_a_placeholder_value_says_so() {
    let (_d, pkg, site) = setup();
    write(
        &pkg,
        "appsettings.json",
        "{\"ConnectionStrings\":{\"Main\":\"x\"},\"FeatureFlags\":{\"NewCheckout\":\"#{NewCheckoutFlag}#\"},\"Logging\":{\"Level\":\"Info\"}}",
    );
    let p = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
    let app = p.kept.iter().find(|k| k.rel == "appsettings.json").unwrap();
    assert_eq!(app.new_keys, ["FeatureFlags:NewCheckout"]);
    assert_eq!(
        app.placeholder_keys,
        [(
            "FeatureFlags:NewCheckout".to_string(),
            "#{NewCheckoutFlag}#".to_string()
        )]
    );
}

mod zips {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::run::Deploy;
    use crate::unpack::{is_unpack_dir, unpack_dir, unpack_zip};

    /// A stored (uncompressed) zip of `files`, written by hand so that the
    /// tests can also hold entries a zip tool would refuse to make.
    fn zip(path: &Path, files: &[(&str, &str)]) {
        fn crc32(data: &[u8]) -> u32 {
            let mut c = !0u32;
            for &b in data {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 == 1 {
                        (c >> 1) ^ 0xEDB8_8320
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, text) in files {
            let (n, d) = (name.as_bytes(), text.as_bytes());
            let crc = crc32(d);
            let offset = out.len() as u32;
            let sizes = [crc, d.len() as u32, d.len() as u32];
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20u16, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
            out.extend(sizes.iter().flat_map(|v| v.to_le_bytes()));
            out.extend([n.len() as u16, 0].iter().flat_map(|v| v.to_le_bytes()));
            out.extend(n);
            out.extend(d);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend([20u16, 20, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
            central.extend(sizes.iter().flat_map(|v| v.to_le_bytes()));
            central.extend(
                [n.len() as u16, 0, 0, 0, 0]
                    .iter()
                    .flat_map(|v| v.to_le_bytes()),
            );
            central.extend([0u32, offset].iter().flat_map(|v| v.to_le_bytes()));
            central.extend(n);
        }
        let at = out.len() as u32;
        out.extend(&central);
        out.extend(0x0605_4b50u32.to_le_bytes());
        let n = files.len() as u16;
        out.extend([0u16, 0, n, n].iter().flat_map(|v| v.to_le_bytes()));
        out.extend(
            [central.len() as u32, at]
                .iter()
                .flat_map(|v| v.to_le_bytes()),
        );
        out.extend(0u16.to_le_bytes());
        fs::write(path, out).unwrap();
    }

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn a_zip_is_unpacked_next_to_the_site_and_deployed_from_there() {
        let (dir, _, site) = setup();
        let z = dir.path().join("Api.zip");
        // Zipped with its publish folder: unpacked as its contents.
        zip(
            &z,
            &[
                ("publish/Contoso.Api.dll", "zipped build"),
                ("publish/Lib.dll", "same"),
                ("publish/wwwroot/app.js", "let a"),
                (
                    "publish/appsettings.json",
                    "{\"ConnectionStrings\":{\"Main\":\"#{MainDb}#\"}}",
                ),
            ],
        );
        let into = unpack_dir(&site, true, &[]).unwrap();
        assert_eq!(into.parent(), site.parent());
        assert!(is_unpack_dir(&into));
        unpack_zip(&z, &into, &site, &AtomicBool::new(false)).unwrap();
        assert_eq!(read(&into.join("Contoso.Api.dll")), "zipped build");
        assert!(!into.join("publish").exists());

        let skips = crate::nested(&site, &[(site.join("api"), "application /api".into())]);
        let plan = plan(&into, &site, &skips, &[], &Rules::default()).unwrap();
        assert_eq!(plan.changed, vec!["Contoso.Api.dll"]);
        assert_eq!(plan.new_files, vec!["wwwroot/app.js"]);
        let deploys = dir.path().join("deploys");
        let mut d = Deploy::start(&plan, "Api/", &into, &site, &deploys).unwrap();
        let stop = AtomicBool::new(false);
        d.prepare(&stop, |_, _| {}).unwrap();
        // No second copy: the unpacked folder is the preparation folder.
        assert_eq!(d.journal.staged.as_deref(), Some(into.as_path()));
        d.take_offline("down").unwrap();
        d.copy(&stop, |_, _| {}).unwrap();
        d.bring_online().unwrap();
        assert_eq!(read(&site.join("Contoso.Api.dll")), "zipped build");
        assert_eq!(read(&site.join("wwwroot/app.js")), "let a");
        // The server's settings stay, the unpacked folder is gone.
        assert!(read(&site.join("appsettings.json")).contains("Server=sql01"));
        assert!(!into.exists());
        // And it rolls back from the backup as any deploy.
        d.rollback().unwrap();
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
    }

    #[test]
    fn a_zip_of_only_wwwroot_stays_wwwroot() {
        // Even for a site without a wwwroot yet.
        let (dir, _, site) = setup();
        let _ = fs::remove_dir_all(site.join("wwwroot"));
        let z = dir.path().join("static.zip");
        zip(
            &z,
            &[("wwwroot/site.css", "new"), ("wwwroot/app.js", "let a")],
        );
        let into = unpack_dir(&site, true, &[]).unwrap();
        unpack_zip(&z, &into, &site, &AtomicBool::new(false)).unwrap();
        assert_eq!(read(&into.join("wwwroot/site.css")), "new");
    }

    #[test]
    fn a_zip_reaching_outside_is_refused() {
        let (dir, _, site) = setup();
        let z = dir.path().join("evil.zip");
        zip(&z, &[("../escaped.txt", "x"), ("ok.txt", "fine")]);
        let into = unpack_dir(&site, true, &[]).unwrap();
        let _ = unpack_zip(&z, &into, &site, &AtomicBool::new(false));
        assert!(!site.parent().unwrap().join("escaped.txt").exists());
        assert!(!dir.path().join("escaped.txt").exists());
    }

    #[test]
    fn a_crash_after_moving_from_the_zip_resumes() {
        let (dir, _, site) = setup();
        let z = dir.path().join("Api.zip");
        zip(
            &z,
            &[
                ("Contoso.Api.dll", "zipped build"),
                ("wwwroot/a.css", "a"),
                ("wwwroot/b.css", "b"),
            ],
        );
        let into = unpack_dir(&site, true, &[]).unwrap();
        unpack_zip(&z, &into, &site, &AtomicBool::new(false)).unwrap();
        let plan = plan(&into, &site, &[], &[], &Rules::default()).unwrap();
        let deploys = dir.path().join("deploys");
        let stop = AtomicBool::new(false);
        let mut d = Deploy::start(&plan, "Api/", &into, &site, &deploys).unwrap();
        d.prepare(&stop, |_, _| {}).unwrap();
        d.copy(&stop, |_, _| {}).unwrap();
        // As if the journal had last been saved before any file was counted.
        d.journal.copied = 0;
        d.copy(&stop, |_, _| {}).unwrap();
        d.bring_online().unwrap();
        assert_eq!(read(&site.join("Contoso.Api.dll")), "zipped build");
        assert_eq!(read(&site.join("wwwroot/b.css")), "b");
    }

    #[test]
    fn old_unpacked_folders_are_tidied_unless_in_use() {
        let (_dir, _, site) = setup();
        let a = unpack_dir(&site, true, &[]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = unpack_dir(&site, true, &[]).unwrap();
        assert!(!a.exists() && b.exists());
        std::thread::sleep(std::time::Duration::from_millis(5));
        let c = unpack_dir(&site, true, std::slice::from_ref(&b)).unwrap();
        assert!(b.exists() && c.exists());
    }
}

mod releases {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::link;
    use crate::release::{self, CURRENT, RELEASES, Releases};

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    /// The site converted: `logs` a data folder, `api` another app's.
    fn converted() -> (tempfile::TempDir, PathBuf, PathBuf, Releases) {
        let (dir, pkg, site) = setup();
        write(&site, "api/Other.dll", "another app");
        let r = release::convert(&site, &["logs".into()], &["api".into()]).unwrap();
        (dir, pkg, site, r)
    }

    #[test]
    fn links_are_made_repointed_and_removed_as_links() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let (a, b, l) = (base.join("a"), base.join("b"), base.join("l"));
        write(&a, "x", "in a");
        write(&b, "x", "in b");
        link::make(&l, &a).unwrap();
        assert!(link::is_link(&l));
        assert_eq!(read(&l.join("x")), "in a");
        link::repoint(&l, &b).unwrap();
        assert_eq!(read(&l.join("x")), "in b");
        assert_eq!(link::read(&l).unwrap(), b);
        // A real folder is never treated as a link.
        assert!(link::remove(&a).is_err());
        assert!(link::repoint(&a, &b).is_err());
        link::remove(&l).unwrap();
        assert!(!l.exists() && b.join("x").exists());
    }

    #[test]
    fn converting_keeps_the_site_and_its_logs_real() {
        let (_dir, _pkg, site, r) = converted();
        let current = site.join(CURRENT);
        assert!(link::is_link(&current));
        assert_eq!(Releases::of(&current).unwrap().site, site);
        // The app's files through current; the site's own still there.
        assert_eq!(read(&current.join("Contoso.Api.dll")), "old build");
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
        // Logs: a link back to the real folder, which stays real.
        assert!(!link::is_link(&site.join("logs")));
        assert!(link::is_link(&current.join("logs")));
        fs::write(current.join("logs/new.log"), "written by the app").unwrap();
        assert_eq!(read(&site.join("logs/new.log")), "written by the app");
        // Another application's folder is not part of the release.
        assert!(!current.join("api").exists());
        // Nothing under .releases is served.
        assert_eq!(
            read(&site.join(RELEASES).join("web.config")),
            release::DENY_ALL
        );
        // Not a release-folder site: the site's own folder.
        assert!(Releases::of(&site).is_none());
        drop(r);
    }

    #[test]
    fn a_release_is_built_switched_and_rolled_back() {
        let (dir, pkg, site, mut r) = converted();
        let current = site.join(CURRENT);
        let first = r.current().unwrap();
        // The app wrote a file into its folder.
        write(&current, "wwwroot/uploads/a.png", "upload 1");
        let skips = crate::nested(&current, &[]);
        let plan = plan(&pkg, &current, &skips, &[], &Rules::default()).unwrap();
        let id = r
            .build(&plan, &pkg, &AtomicBool::new(false), |_, _| {})
            .unwrap();
        // Built beside, the site still on the first release.
        assert_eq!(read(&current.join("Contoso.Api.dll")), "old build");
        // Written after the build: caught up before switching.
        write(&current, "wwwroot/uploads/b.png", "upload 2");
        assert_eq!(r.catch_up(&id).unwrap(), 1);
        r.switch(&id).unwrap();
        r.confirm().unwrap();
        assert_eq!(read(&current.join("Contoso.Api.dll")), "new build");
        // The server's settings and the app's files came along.
        assert!(read(&current.join("appsettings.json")).contains("sql01"));
        assert_eq!(read(&current.join("wwwroot/uploads/a.png")), "upload 1");
        assert_eq!(read(&current.join("wwwroot/uploads/b.png")), "upload 2");
        // Logs still the real folder.
        assert!(link::is_link(&current.join("logs")));
        // Configuration is a copy: editing it leaves the old release alone.
        fs::write(current.join("appsettings.json"), "{\"edited\":true}").unwrap();
        let old = site.join(RELEASES).join(&first);
        assert!(read(&old.join("appsettings.json")).contains("sql01"));
        // Rolling back: point back.
        let prev = r.manifest.previous.clone().unwrap();
        r.switch(&prev).unwrap();
        assert_eq!(read(&current.join("Contoso.Api.dll")), "old build");
        // An in-place deploy into `current` is refused.
        let e =
            crate::run::Deploy::start(&plan, "Api/", &pkg, &current, &dir.path().join("deploys"))
                .err()
                .unwrap();
        assert!(e.contains("release folders"), "{e}");
    }

    #[test]
    fn a_failed_recycle_switches_back_and_half_builds_are_never_used() {
        let (_dir, pkg, site, mut r) = converted();
        let current = site.join(CURRENT);
        let plan = plan(&pkg, &current, &[], &[], &Rules::default()).unwrap();
        let id = r
            .build(&plan, &pkg, &AtomicBool::new(false), |_, _| {})
            .unwrap();
        r.switch(&id).unwrap();
        // Recycle failed:
        r.switch_back().unwrap();
        assert_eq!(read(&current.join("Contoso.Api.dll")), "old build");
        assert!(r.manifest.switching.is_none());
        // A build stopped half-way is never switched to.
        let stop = AtomicBool::new(true);
        assert!(r.build(&plan, &pkg, &stop, |_, _| {}).is_err());
        let half = r.manifest.releases.last().unwrap().id.clone();
        assert!(r.switch(&half).unwrap_err().contains("not complete"));
    }

    #[test]
    fn going_back_puts_the_live_release_into_the_site_folder() {
        let (_dir, pkg, site, mut r) = converted();
        let current = site.join(CURRENT);
        let plan = plan(&pkg, &current, &[], &[], &Rules::default()).unwrap();
        let id = r
            .build(&plan, &pkg, &AtomicBool::new(false), |_, _| {})
            .unwrap();
        r.switch(&id).unwrap();
        r.confirm().unwrap();
        fs::write(
            current.join("appsettings.json"),
            "{\"edited\":\"in the live release\"}",
        )
        .unwrap();
        // The site's own files are still the version it was converted at.
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
        let n = r
            .copy_live_back(&AtomicBool::new(false), |_, _| {})
            .unwrap();
        assert!(n >= 2, "{n}");
        assert_eq!(read(&site.join("Contoso.Api.dll")), "new build");
        assert!(read(&site.join("appsettings.json")).contains("in the live release"));
        assert_eq!(read(&site.join("wwwroot/site.css")), "body{}");
        // Again: nothing left to do.
        assert_eq!(
            r.copy_live_back(&AtomicBool::new(false), |_, _| {})
                .unwrap(),
            0
        );
        // (IIS is pointed back here.) The app wrote one more file meanwhile.
        write(&current, "wwwroot/late.txt", "written after the copy");
        write(&site, "logs/canary.log", "must survive");
        // A zip unpacked for a release deploy, left behind.
        write(&site, ".current.npdeploy-unpacked-1/x.dll", "unpacked");
        release::finish_going_back(&site).unwrap();
        assert!(!site.join(".current.npdeploy-unpacked-1").exists());
        assert_eq!(
            read(&site.join("wwwroot/late.txt")),
            "written after the copy"
        );
        assert!(!site.join(CURRENT).exists() && !site.join(RELEASES).exists());
        assert!(!link::is_link(&site.join("logs")));
        assert_eq!(read(&site.join("logs/canary.log")), "must survive");
        assert_eq!(read(&site.join("Contoso.Api.dll")), "new build");
        // No leftovers of the swap.
        assert!(!site.join(".Contoso.Api.dll.npback").exists());
    }

    #[test]
    fn pruning_never_follows_links_into_the_real_logs() {
        let (_dir, pkg, site, mut r) = converted();
        write(&site, "logs/canary.log", "must survive");
        let current = site.join(CURRENT);
        for _ in 0..4 {
            let plan = plan(&pkg, &current, &[], &[], &Rules::default()).unwrap();
            let id = r
                .build(&plan, &pkg, &AtomicBool::new(false), |_, _| {})
                .unwrap();
            r.switch(&id).unwrap();
            r.confirm().unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }
        r.prune(2).unwrap();
        let left = fs::read_dir(site.join(RELEASES))
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_dir())
            .count();
        assert_eq!(left, 2);
        assert_eq!(read(&site.join("logs/canary.log")), "must survive");
        assert!(r.current().is_some() && current.join("Contoso.Api.dll").exists());
        // Undo: everything but the site's own files goes.
        release::unconvert(&site).unwrap();
        assert!(!site.join(CURRENT).exists() && !site.join(RELEASES).exists());
        assert_eq!(read(&site.join("logs/canary.log")), "must survive");
        assert_eq!(read(&site.join("Contoso.Api.dll")), "old build");
    }
}

#[test]
fn a_hand_edited_journal_is_read_and_a_damaged_one_blocks() {
    let (dir, pkg, site) = setup();
    let deploys = dir.path().join("deploys");
    let plan = plan(&pkg, &site, &[], &[], &Rules::default()).unwrap();
    let d = crate::run::Deploy::start(&plan, "Api/", &pkg, &site, &deploys).unwrap();
    // Saved again by Notepad: a byte-order mark in front.
    let j = d.dir.join("journal.json");
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend(fs::read(&j).unwrap());
    fs::write(&j, &bytes).unwrap();
    assert_eq!(crate::run::unfinished(&deploys).len(), 1);
    // Damaged: listed, and no new deploy until it is dealt with.
    fs::write(&j, "{ not json").unwrap();
    assert!(crate::run::unfinished(&deploys).is_empty());
    assert_eq!(crate::run::unreadable(&deploys), vec![j.clone()]);
    let e = crate::run::Deploy::start(&plan, "Api/", &pkg, &site, &deploys)
        .err()
        .unwrap();
    assert!(e.contains("cannot be read"), "{e}");
}
