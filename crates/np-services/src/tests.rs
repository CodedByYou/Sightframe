use std::path::{Path, PathBuf};

use super::*;
use crate::diagnose::{
    Installed, Level, check, check_with, parse_events, parse_reg_multi, split_args,
};

fn demo() -> Source {
    Source::Demo(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/demo"))
}

fn by_name<'a>(list: &'a [Service], name: &str) -> &'a Service {
    list.iter().find(|s| s.name == name).unwrap()
}

#[test]
fn services_are_read() {
    let list = read(&demo()).unwrap();
    assert_eq!(list.len(), 6);
    let w = by_name(&list, "Contoso.Worker");
    assert_eq!(w.state, State::Running);
    assert_eq!(w.start_type, StartType::Delayed);
    assert_eq!(w.pid, Some(6120));
    assert!(w.exe().is_file(), "{}", w.exe().display());
    assert!(by_name(&list, "W3SVC").is_system());
    assert!(!w.is_system());
    // One object (a single service) parses too.
    let one = r#"{"Name":"A","State":"Stopped","StartMode":"Manual","PathName":"C:\\a.exe"}"#;
    assert_eq!(parse_services(one).unwrap()[0].name, "A");
}

#[test]
fn command_lines_split() {
    assert_eq!(
        split_command(r#""C:\Program Files\x\a.exe" --y 1"#),
        (r"C:\Program Files\x\a.exe".into(), "--y 1".into())
    );
    assert_eq!(
        split_command(r"C:\Program Files\x\a.exe /s"),
        (r"C:\Program Files\x\a.exe".into(), "/s".into())
    );
    assert_eq!(
        split_args(r#"-config "my file.yaml" -x \"q\""#),
        vec!["-config", "my file.yaml", "-x", "\"q\""]
    );
}

fn new_service() -> NewService {
    NewService {
        name: "Contoso.Sync".into(),
        display_name: "Contoso Sync".into(),
        description: "Syncs orders.".into(),
        exe: PathBuf::from(r"C:\Services\Contoso Sync\sync.exe"),
        args: "-config sync.yaml".into(),
        account: Account::Virtual,
        start: StartType::Delayed,
        restart_on_failure: true,
        environment: vec![
            ("APP_ENV".into(), "Production".into()),
            ("PORT".into(), "8081".into()),
        ],
        write_folders: vec![PathBuf::from(r"C:\Services\Contoso Sync\logs")],
        least_privileges: true,
    }
}

#[test]
fn a_new_service_gets_least_privilege() {
    let steps = create_steps(&new_service());
    let shown: Vec<String> = steps.iter().map(Step::display).collect();
    // Quoted program (spaces), its own virtual account, delayed start.
    assert_eq!(
        steps[0].args,
        vec![
            "create",
            "Contoso.Sync",
            "binPath=",
            r#""C:\Services\Contoso Sync\sync.exe" -config sync.yaml"#,
            "start=",
            "delayed-auto",
            "obj=",
            r"NT SERVICE\Contoso.Sync",
            "DisplayName=",
            "Contoso Sync"
        ]
    );
    assert!(
        shown
            .iter()
            .any(|s| s == "sc.exe privs Contoso.Sync SeChangeNotifyPrivilege"),
        "{shown:#?}"
    );
    assert!(
        shown
            .iter()
            .any(|s| s.contains("failure Contoso.Sync reset= 86400"))
    );
    assert!(
        shown
            .iter()
            .any(|s| s.contains(r"REG_MULTI_SZ /d APP_ENV=Production\0PORT=8081"))
    );
    // Read its folder, write only its logs.
    assert!(
        shown.iter().any(|s| s.contains(
            r#"icacls.exe "C:\Services\Contoso Sync" /grant "NT SERVICE\Contoso.Sync:(OI)(CI)RX""#
        )),
        "{shown:#?}"
    );
    assert!(
        shown
            .iter()
            .any(|s| s.contains(r#""NT SERVICE\Contoso.Sync:(OI)(CI)M""#) && s.contains("logs"))
    );
    assert!(!shown.iter().any(|s| s.contains("LocalSystem")));
}

#[test]
fn new_service_mistakes_are_caught() {
    let list = read(&demo()).unwrap();
    let mut s = new_service();
    s.name = "Contoso.Worker".into();
    s.exe = PathBuf::from("sync.exe");
    s.account = Account::Managed("svc-sync".into());
    let problems = check_new(&s, &list);
    assert_eq!(problems.len(), 3, "{problems:#?}");
    assert_eq!(
        Account::Managed(r"CONTOSO\svc-sync".into()).name("x"),
        r"CONTOSO\svc-sync$"
    );
}

#[test]
fn programs_are_recognised() {
    let list = read(&demo()).unwrap();
    assert_eq!(
        inspect_exe(&by_name(&list, "Contoso.Worker").exe()),
        ExeKind::DotNet {
            hosting: true,
            runtime: Some("Microsoft.NETCore.App 8.0.0".into())
        }
    );
    // A Go program without golang.org/x/sys/windows/svc: 1053 waiting to happen.
    let go = inspect_exe(&by_name(&list, "contoso-sync").exe());
    assert_eq!(go, ExeKind::Go { svc: false });
    assert!(go.advice().unwrap().contains("1053"));
    let dir = tempfile::tempdir().unwrap();
    let ok = dir.path().join("svc.exe");
    std::fs::write(&ok, b"MZ Go build ID golang.org/x/sys/windows/svc.Run").unwrap();
    assert_eq!(inspect_exe(&ok), ExeKind::Go { svc: true });
}

#[test]
fn why_it_does_not_start() {
    let list = read(&demo()).unwrap();
    let sync = check(by_name(&list, "contoso-sync"));
    assert_eq!(sync[0].level, Level::Problem);
    assert!(
        sync.iter()
            .any(|f| f.title == "Windows: error 1053" && f.detail.contains("30 s")),
        "{sync:#?}"
    );
    assert!(
        sync.iter()
            .any(|f| f.title.starts_with("Go program, not written as a service"))
    );
    // `-config sync.yaml`: looked for in System32.
    let rel = sync
        .iter()
        .find(|f| f.title == "Its arguments use relative paths")
        .expect("relative path finding");
    assert!(rel.fix.as_deref().unwrap().contains("sync.yaml") && rel.detail.contains("System32"));
    let legacy = check(by_name(&list, "LegacyAgent"));
    let unquoted = legacy
        .iter()
        .find(|f| f.title == "Its path has spaces and no quotes")
        .unwrap();
    // Windows' first guess for ".../Legacy Agent/agent.exe" is ".../Legacy.exe".
    assert!(
        unquoted.detail.contains("Legacy.exe first"),
        "{}",
        unquoted.detail
    );
    // No arguments: no trailing space inside the quotes.
    assert!(!legacy.is_empty());
    assert!(
        legacy
            .iter()
            .any(|f| f.title.contains("crash") || f.detail.contains("ended unexpectedly")),
        "{legacy:#?}"
    );
    assert!(
        legacy
            .iter()
            .any(|f| f.title == "Its path has spaces and no quotes"
                && f.fix.as_deref().unwrap().contains("binPath="))
    );
    assert!(legacy.iter().any(|f| {
        f.title == "It runs as LocalSystem"
            && f.fix
                .as_deref()
                .unwrap()
                .contains(r"NT SERVICE\LegacyAgent")
    }));
    // Windows' own services are not lectured about LocalSystem.
    assert!(
        !check(by_name(&list, "W3SVC"))
            .iter()
            .any(|f| f.title.contains("LocalSystem"))
    );
    // A healthy one (on a machine with .NET 8: given here, whatever this
    // machine has).
    let shared = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(shared.path().join("Microsoft.NETCore.App").join("8.0.11")).unwrap();
    let here = Installed {
        runtimes: Installed::read_shared(shared.path()),
        netfx_release: None,
    };
    let worker = check_with(by_name(&list, "Contoso.Worker"), Some(&here));
    assert!(
        worker.iter().all(|f| f.level != Level::Problem),
        "{worker:#?}"
    );
}

#[test]
fn a_missing_runtime_is_named_with_how_to_install() {
    let list = read(&demo()).unwrap();
    // Only .NET 6 on this server; the worker needs 8.
    let here = Installed {
        runtimes: vec![("Microsoft.NETCore.App".into(), "6.0.36".into())],
        netfx_release: None,
    };
    let f = check_with(by_name(&list, "Contoso.Worker"), Some(&here));
    let missing = f
        .iter()
        .find(|x| x.title == "Needs the .NET Runtime 8.0 (x64), which isn't installed here")
        .unwrap_or_else(|| panic!("{f:#?}"));
    assert_eq!(missing.level, Level::Problem);
    assert_eq!(missing.detail, "It is built for .NET 8.0.");
    let help = missing.install.as_ref().unwrap();
    assert_eq!(
        help.page,
        "https://dotnet.microsoft.com/download/dotnet/8.0"
    );
    assert_eq!(help.file, "dotnet-runtime-8.0.x-win-x64.exe");
    assert!(
        crate::diagnose::parse_reg_dword("    Release    REG_DWORD    0x82348\r\n")
            == Some(533_320)
    );
}

#[test]
fn a_folder_anyone_can_change_is_flagged() {
    use crate::diagnose::writable_by_anyone_in;
    let open = "C:\\svc\\good NT AUTHORITY\\SYSTEM:(I)(OI)(CI)(F)\n             BUILTIN\\Users:(I)(OI)(CI)(RX)\n             NT AUTHORITY\\Authenticated Users:(I)(M)\n";
    assert_eq!(
        writable_by_anyone_in(open).as_deref(),
        Some("Authenticated Users")
    );
    let closed = "C:\\svc\\good NT AUTHORITY\\SYSTEM:(OI)(CI)(F)\n             BUILTIN\\Administrators:(OI)(CI)(F)\n             BUILTIN\\Users:(OI)(CI)(RX)\n";
    assert_eq!(writable_by_anyone_in(closed), None);
}

#[test]
fn event_log_and_registry_output() {
    use crate::diagnose::{about_program, about_service};
    let xml = r#"<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Service Control Manager' Guid='{555908d1}' EventSourceName='Service Control Manager'/><EventID Qualifiers='49152'>7009</EventID><TimeCreated SystemTime='2026-11-25T18:22:04.3730000Z'/></System><EventData><Data Name='param1'>30000</Data><Data Name='param2'>C</Data></EventData><RenderingInfo Culture='en-US'><Message>A timeout was reached (30000 milliseconds) while waiting for the C service to connect.</Message></RenderingInfo></Event><Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Service Control Manager'/><EventID Qualifiers='49152'>7023</EventID><TimeCreated SystemTime='2026-11-25T08:00:01.0000000Z'/></System><EventData><Data Name='param1'>Network List Service</Data><Data Name='param2'>%%3221225473</Data></EventData><RenderingInfo Culture='en-US'><Message>The Network List Service service terminated with the following error: Connected</Message></RenderingInfo></Event><Event xmlns='x'><System><Provider Name='.NET Runtime'/><EventID Qualifiers='0'>1026</EventID><TimeCreated SystemTime='2026-11-25T18:30:00.1Z'/></System><EventData><Data>Application: Crash.exe&#xD;&#xA;Framework Version: v4.0.30319&#xD;&#xA;Description: The process was terminated due to an unhandled exception.</Data></EventData><RenderingInfo Culture='en-US'><Message>Application: Crash.exe Framework Version: v4.0.30319</Message></RenderingInfo></Event>"#;
    let ev = parse_events(xml);
    assert_eq!(ev.len(), 3);
    assert_eq!(ev[0].id, 7009);
    assert_eq!(ev[0].date, "2026-11-25 18:22:04 UTC");
    assert_eq!(ev[0].data, vec!["30000", "C"]);
    assert_eq!(ev[0].source, "Service Control Manager");
    assert!(ev[0].text.starts_with("A timeout was reached"));
    // A service displayed as "C" matches its own event only, not every
    // message that has a C in it.
    let mut svc = read(&demo()).unwrap().remove(0);
    svc.display_name = "C".into();
    svc.name = "NpTestHello".into();
    assert!(about_service(&ev[0], &svc));
    assert!(!about_service(&ev[1], &svc));
    assert!(about_program(&ev[2], "crash.exe"));
    assert!(!about_program(&ev[2], "rash.exe"));
    let reg = "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\X\r\n    Environment    REG_MULTI_SZ    DOTNET_ENVIRONMENT=Production\\0PORT=5000\r\n";
    assert_eq!(
        parse_reg_multi(reg),
        vec![
            ("DOTNET_ENVIRONMENT".into(), "Production".into()),
            ("PORT".into(), "5000".into())
        ]
    );
}

#[test]
fn actions_wait_for_the_service() {
    let del = action_steps("O'Brien.Svc", Action::Delete);
    assert!(del[0].args.last().unwrap().contains("'O''Brien.Svc'"));
    assert_eq!(del[1].args, vec!["delete", "O'Brien.Svc"]);
}
