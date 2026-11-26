//! A pool's history in the IIS app panel: recycles, crashes and rapid-fail
//! from the event log (read when asked, never on its own), the endpoint
//! security software on the server, and a report for the security team with
//! the evidence they need to look a block up (paths, SHA-256, times, exit
//! codes, events, firewall).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_iis_manager::events::{Kind, PoolEvent};
use np_iis_manager::run::Source;
use np_services::security::{self, Product};

use crate::iis_ui::IisView;
use crate::workspace::Workspace;

/// How far back the panel looks.
pub const DAYS: u32 = 7;

/// What the panel shows for a pool.
#[derive(Clone, Debug)]
pub struct PoolHistory {
    pub events: Vec<PoolEvent>,
    pub products: Vec<Product>,
}

/// The demo's security software (no services to read there).
fn demo_products() -> Vec<Product> {
    use np_services::{Service, StartType, State};
    let svc = |name: &str| Service {
        name: name.into(),
        display_name: name.into(),
        description: String::new(),
        state: State::Running,
        start_type: StartType::Automatic,
        account: "LocalSystem".into(),
        command_line: String::new(),
        pid: None,
        exit_code: 0,
        service_exit_code: 0,
    };
    security::detect(&[svc("RepMgr"), svc("WinDefend")])
}

fn products(source: &Source) -> Vec<Product> {
    match source {
        Source::Fixtures(_) => demo_products(),
        Source::Appcmd => np_services::read(&np_services::Source::Local).map(|l| security::detect(&l)).unwrap_or_default(),
    }
}

impl Workspace {
    /// Read the pool's recent events and the server's security software.
    pub(crate) fn iis_pool_history(&mut self, pool: String, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view_mut() else { return };
        v.history.insert(pool.clone(), None);
        let source = v.source.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let p = pool.clone();
            let history = cx
                .background_spawn(async move {
                    PoolHistory { events: np_iis_manager::events::pool_events(&source, &p, DAYS), products: products(&source) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.iis_view_mut() {
                    v.history.insert(pool, Some(Rc::new(history)));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Put a report for the security team on the clipboard: what failed,
    /// the files involved with their SHA-256, the events and exit codes, the
    /// security software, and whether the firewall lets the site's ports in.
    pub(crate) fn iis_security_report(&mut self, app_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.iis_view() else { return };
        let Some(server) = &v.server else { return };
        let Some((ai, app)) = server.apps.iter().enumerate().find(|(_, a)| a.appcmd_id() == app_id) else { return };
        let pool = server.pool(&app.pool);
        let account = pool.map(|p| p.account());
        let ports: Vec<u16> = server
            .site(&app.site)
            .map(|s| s.bindings.iter().filter_map(|b| b.port.parse().ok()).collect())
            .unwrap_or_default();
        let folder = v.files.get(ai).map(|f| f.folder.clone());
        let web_config = v.files.get(ai).and_then(|f| f.web_config.clone());
        // A plain copy: it goes to another thread.
        let events: Option<PoolHistory> = v.history.get(&app.pool).cloned().flatten().map(|h| (*h).clone());
        let subject = format!("IIS application pool '{}' (site {}, path {})", app.pool, app.site, app.path);
        let source = v.source.clone();
        let pool_name = app.pool.clone();
        cx.spawn_in(window, async move |this, cx| {
            let report = cx
                .background_spawn(async move {
                    let history = match events {
                        Some(h) => h,
                        None => PoolHistory {
                            events: np_iis_manager::events::pool_events(&source, &pool_name, DAYS),
                            products: products(&source),
                        },
                    };
                    build_report(&source, &pool_name, subject, account, &history, folder.as_deref(), web_config.as_deref(), &ports)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Probe runs print it: they must not touch the user's clipboard.
                if std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some() {
                    println!("{report}");
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(report));
                this.notify_info(
                    "Report copied: paste it into an email or a ticket for the security team. It has the files with their SHA-256, the times and exit codes, and the events.",
                    window,
                    cx,
                );
            });
        })
        .detach();
    }
}

/// The files a block would be about: IIS's worker process and the app's own
/// program (`aspNetCore processPath` / the .dll in `arguments`).
fn app_files(folder: Option<&Path>, web_config: Option<&Path>) -> Vec<PathBuf> {
    let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let mut out = vec![PathBuf::from(windir).join(r"System32\inetsrv\w3wp.exe")];
    let (Some(folder), Some(text)) = (folder, web_config.and_then(|p| std::fs::read_to_string(p).ok())) else { return out };
    let entries = np_formats::xml::flatten(&text).unwrap_or_default();
    let attr = |name: &str| entries.iter().find(|e| e.path.ends_with(&format!("aspNetCore/@{name}"))).map(|e| e.value.clone());
    let local = |p: &str| {
        let p = p.trim().trim_start_matches(".\\").trim_start_matches("./");
        if Path::new(p).is_absolute() { PathBuf::from(p) } else { folder.join(p) }
    };
    match attr("processPath") {
        Some(pp) if pp.eq_ignore_ascii_case("dotnet") || pp.to_ascii_lowercase().ends_with("dotnet.exe") => {
            if let Some(dll) = attr("arguments").and_then(|a| a.split_whitespace().next().map(str::to_string)) {
                out.push(local(dll.trim_matches('"')));
            }
        }
        Some(pp) => out.push(local(&pp)),
        None => {}
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    source: &Source,
    pool_name: &str,
    subject: String,
    account: Option<String>,
    history: &PoolHistory,
    folder: Option<&Path>,
    web_config: Option<&Path>,
    ports: &[u16],
) -> String {
    let demo = matches!(source, Source::Fixtures(_));
    let mut codes: Vec<u32> = Vec::new();
    for e in &history.events {
        if let Some(c) = e.exit_code
            && !codes.contains(&c)
        {
            codes.push(c);
        }
    }
    let firewall = if demo {
        vec!["Not read (demo data)".to_string()]
    } else {
        match security::firewall() {
            None => vec!["Could not be read (PowerShell's firewall commands need administrator rights)".into()],
            Some(fw) if !fw.on() => vec!["Windows Firewall is off in every profile".into()],
            Some(fw) => {
                let mut lines: Vec<String> = fw.profiles.iter().map(|(n, on)| format!("{n} profile: {}", if *on { "on" } else { "off" })).collect();
                let mut seen = Vec::new();
                for p in ports {
                    if seen.contains(p) {
                        continue;
                    }
                    seen.push(*p);
                    lines.push(match fw.allows(*p) {
                        Some(r) => match fw.allowing(*p).count() {
                            1 => format!("TCP {p}: allowed in by \"{}\"", r.name),
                            n => format!("TCP {p}: allowed in by \"{}\" (and {} other rules)", r.name, n - 1),
                        },
                        None => format!("TCP {p}: no enabled inbound rule allows it, so clients cannot reach the site on this port"),
                    });
                }
                lines
            }
        }
    };
    let report = security::Report {
        subject,
        server: if demo { "DEMO-SERVER".into() } else { std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this server".into()) },
        written: jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S UTC").to_string(),
        summary: format!("Last {DAYS} days: {}", np_iis_manager::events::summary(&history.events)),
        process: Some(format!(
            "`w3wp.exe -ap \"{}\"`, started by the Windows Process Activation Service (svchost.exe, WAS)",
            pool_name
        )),
        account,
        files: app_files(folder, web_config).iter().map(|p| security::file_evidence(p)).collect(),
        events: history
            .events
            .iter()
            .map(|e| {
                let pid = e.pid.map(|p| format!(" (PID {p})")).unwrap_or_default();
                format!("{}  WAS {}  {}{pid}", e.date, e.id, e.text)
            })
            .collect(),
        exit_codes: codes.into_iter().map(|c| (c, security::exit_code_meaning(c))).collect(),
        products: history.products.clone(),
        firewall,
    };
    report.to_markdown()
}

/// The HISTORY part of the app panel.
pub fn section(v: &IisView, pool: &str, app_id: &str, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let ws = cx.entity().downgrade();
    let (pool_read, pool_report) = (pool.to_string(), app_id.to_string());
    let w2 = ws.clone();
    let read_button = |label: &'static str| {
        let (ws, pool) = (ws.clone(), pool_read.clone());
        Button::new("insp-history").icon(IconName::Calendar).label(label).xsmall().on_click(move |_, _, cx| {
            let _ = ws.update(cx, |this, cx| this.iis_pool_history(pool.clone(), cx));
        })
    };
    let report_button = Button::new("insp-sec-report")
        .icon(IconName::Copy)
        .label("Copy report for the security team")
        .xsmall()
        .ghost()
        .tooltip("The files with their SHA-256, the times and exit codes, the events, the security software and the firewall, as text to send")
        .on_click(move |_, window, cx| {
            let _ = w2.update(cx, |this, cx| this.iis_security_report(pool_report.clone(), window, cx));
        });
    match v.history.get(pool) {
        None => v_flex()
            .gap_1()
            .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                "Recycles, crashes and stops in the last {DAYS} days, from the event log."
            )))
            .child(h_flex().gap_1().child(read_button("Recent events")))
            .into_any_element(),
        Some(None) => div().text_xs().text_color(theme.muted_foreground).child("Reading the event log\u{2026}").into_any_element(),
        Some(Some(h)) => {
            let mut list = v_flex().gap_1();
            for e in h.events.iter().take(8) {
                let (icon, color) = match e.kind {
                    Kind::Crash | Kind::Stopped | Kind::CannotStart => (IconName::CircleX, theme.danger),
                    Kind::Hung | Kind::SlowShutdown => (IconName::TriangleAlert, theme.warning),
                    _ => (IconName::Info, theme.muted_foreground),
                };
                let meaning = e.exit_code.and_then(security::exit_code_meaning);
                list = list.child(
                    h_flex()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .child(div().pt(px(2.)).child(Icon::new(icon).xsmall().text_color(color)))
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(div().child(e.text.clone()))
                                .when_some(meaning, |el, m| el.child(div().text_color(theme.muted_foreground).child(m)))
                                .child(div().text_color(theme.muted_foreground).child(format!(
                                    "{}{}",
                                    e.date,
                                    e.pid.map(|p| format!(" · PID {p}")).unwrap_or_default()
                                ))),
                        ),
                );
            }
            if h.events.len() > 8 {
                list = list.child(div().text_xs().text_color(theme.muted_foreground).child(format!("and {} older", h.events.len() - 8)));
            }
            let security_line = if h.products.is_empty() {
                "No endpoint security software found by its service.".to_string()
            } else {
                format!(
                    "Security software: {}",
                    h.products
                        .iter()
                        .map(|p| format!("{}{}", p.product, if p.running { "" } else { " (not running)" }))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let failing = h.events.iter().any(|e| matches!(e.kind, Kind::Crash | Kind::Stopped | Kind::CannotStart | Kind::Hung));
            v_flex()
                .gap_1p5()
                .child(div().text_xs().child(np_iis_manager::events::summary(&h.events)))
                .child(list)
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_start()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(div().pt(px(2.)).child(Icon::new(IconName::Inspector).xsmall()))
                        .child(div().min_w_0().child(security_line)),
                )
                .when(failing && !h.products.is_empty(), |el| {
                    el.child(div().text_xs().text_color(theme.muted_foreground).child(
                        "Security software can end a worker process or block its program without IIS saying why. The report has what their team needs to check.",
                    ))
                })
                .child(h_flex().gap_1().flex_wrap().child(read_button("Read again")).child(report_button))
                .into_any_element()
        }
    }
}
