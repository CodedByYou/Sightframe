//! The Services tab: the services deployed on this server (Windows' own
//! hidden unless asked), each with its state, account and command line;
//! start / stop / restart / remove; "why won't it start?" (findings with
//! fixes, the event log, and running the program here to read its output);
//! and creating a service with least privilege.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_services::diagnose::{self, Event, Finding, Level};
use np_services::{Account, Action, NewService, Service, Source, StartType, State};

use crate::workspace::{TabItem, Workspace};

/// "Run it here": the program's output, read by worker threads.
pub struct Console {
    pub service: String,
    pub lines: Arc<Mutex<Vec<String>>>,
    pub child: Arc<Mutex<Option<std::process::Child>>>,
    /// Exit status once it ended.
    pub ended: Arc<Mutex<Option<String>>>,
}

impl Drop for Console {
    fn drop(&mut self) {
        if let Ok(mut c) = self.child.lock()
            && let Some(mut child) = c.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// What a diagnosis found, and the event log entries about the service.
pub type Diagnosis = (Vec<Finding>, Vec<Event>);

/// A group of the service list: its title and who is in it.
type Group = (&'static str, fn(&Service) -> bool);

pub struct ServicesView {
    pub id: u64,
    pub source: Source,
    pub services: Vec<Service>,
    pub loading: bool,
    pub error: Option<String>,
    pub selected: Option<String>,
    pub filter: Entity<InputState>,
    /// Windows' own services too.
    pub show_all: bool,
    /// An action running: (service, what).
    pub busy: Option<(String, &'static str)>,
    /// Diagnosis by service: `None` while running.
    pub diagnosis: std::collections::HashMap<String, Option<Diagnosis>>,
    pub console: Option<Console>,
    /// Log folders found, by service: `None` while looking.
    pub logs: std::collections::HashMap<String, Option<Vec<np_services::logs::LogFolder>>>,
    /// Recent events, by service: `None` while reading.
    pub events: std::collections::HashMap<String, Option<Vec<Event>>>,
    /// Event Viewer section: errors and warnings only.
    pub errors_only: bool,
    pub elevated: bool,
    _sub: Subscription,
    _console_task: Task<()>,
}

fn state_color(s: State, cx: &App) -> Hsla {
    let t = cx.theme();
    match s {
        State::Running => t.success,
        State::Stopped => t.muted_foreground.opacity(0.6),
        State::StartPending | State::StopPending => t.warning,
        State::Paused | State::Unknown => t.muted_foreground,
    }
}

fn dot(color: Hsla, size: f32) -> Div {
    div().size(px(size)).flex_shrink_0().rounded_full().bg(color)
}

/// Needs attention: set to start automatically but not running, or ended
/// with an error.
fn troubled(s: &Service) -> bool {
    let auto = matches!(s.start_type, StartType::Automatic | StartType::Delayed);
    (auto && s.state == State::Stopped) || !matches!(s.exit_code, 0 | 1077)
}

/// Whether services can be shown here (Windows, or the demo).
pub(crate) fn services_available() -> bool {
    Source::detect().is_some()
}

impl Workspace {
    pub(crate) fn services_ix(&self) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t, TabItem::Services(_)))
    }

    pub(crate) fn services_view_mut(&mut self) -> Option<&mut ServicesView> {
        self.tabs.iter_mut().find_map(|t| match t {
            TabItem::Services(v) => Some(v),
            _ => None,
        })
    }

    /// Open the Services tab (or bring it to the front).
    pub(crate) fn open_services(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.services_ix() {
            self.activate(ix, window, cx);
            return;
        }
        let Some(source) = Source::detect() else {
            self.notify_info("Windows services are managed on Windows.", window, cx);
            return;
        };
        let id = self.alloc_id();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter: name, account, path"));
        let sub = cx.subscribe(&filter, |_, _, _: &InputEvent, cx| cx.notify());
        let view = ServicesView {
            id,
            elevated: source.is_demo() || np_iis_manager::run::is_elevated(),
            source,
            services: Vec::new(),
            loading: true,
            error: None,
            selected: None,
            filter,
            show_all: false,
            busy: None,
            diagnosis: Default::default(),
            console: None,
            logs: Default::default(),
            events: Default::default(),
            errors_only: false,
            _sub: sub,
            _console_task: Task::ready(()),
        };
        self.tabs.push(TabItem::Services(view));
        let ix = self.tabs.len() - 1;
        self.activate(ix, window, cx);
        self.services_reload(cx);
    }

    /// Find the service's log folders (cached; `again` looks again).
    pub(crate) fn services_logs(&mut self, name: String, again: bool, cx: &mut Context<Self>) {
        let Some(v) = self.services_view_mut() else { return };
        if !again && v.logs.contains_key(&name) {
            return;
        }
        let Some(svc) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        v.logs.insert(name.clone(), None);
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { np_services::logs::find_logs(&svc) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.services_view_mut() {
                    v.logs.insert(name, Some(found));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Put a report for the security team on the clipboard (printed in
    /// probe runs).
    pub(crate) fn services_security_report(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        use np_services::security;
        let Some(v) = self.services_view_mut() else { return };
        let Some(s) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        let products = security::detect(&v.services);
        let events: Vec<Event> = v
            .events
            .get(&name)
            .cloned()
            .flatten()
            .or_else(|| v.diagnosis.get(&name).cloned().flatten().map(|(_, e)| e))
            .unwrap_or_default();
        let demo = v.source.is_demo();
        cx.spawn_in(window, async move |this, cx| {
            let report = cx
                .background_spawn(async move {
                    let mut codes = Vec::new();
                    for c in [s.exit_code, s.service_exit_code] {
                        if c != 0 && c != 1077 && !codes.contains(&c) {
                            codes.push(c);
                        }
                    }
                    security::Report {
                        subject: format!("Windows service '{}' ({})", s.display_name, s.name),
                        server: if demo { "DEMO-SERVER".into() } else { std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this server".into()) },
                        written: jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S UTC").to_string(),
                        summary: format!("state {}, last exit code {}", s.state.label(), s.exit_code),
                        account: Some(s.account.clone()),
                        process: Some(format!("`{}`, started by the Service Control Manager (services.exe)", s.command_line)),
                        files: vec![security::file_evidence(&s.exe())],
                        events: events.iter().map(|e| format!("{}  {} {}  {}", e.date, e.source, e.id, e.text)).collect(),
                        exit_codes: codes
                            .into_iter()
                            .map(|c| (c, security::exit_code_meaning(c).or_else(|| np_services::diagnose::meaning(c))))
                            .collect(),
                        products,
                        firewall: Vec::new(),
                    }
                    .to_markdown()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some() {
                    println!("{report}");
                    return;
                }
                cx.write_to_clipboard(ClipboardItem::new_string(report));
                this.notify_info(
                    "Report copied: paste it into an email or a ticket for the security team. It has the program with its SHA-256, the times and exit codes, and the events.",
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// The last week's events by and about the service.
    pub(crate) fn services_events(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(v) = self.services_view_mut() else { return };
        let Some(svc) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        let source = v.source.clone();
        v.events.insert(name.clone(), None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let list = cx.background_spawn(async move { np_services::logs::recent_events(&source, &svc, 7) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.services_view_mut() {
                    v.events.insert(name, Some(list));
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn services_reload(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.services_view_mut() else { return };
        v.loading = true;
        let source = v.source.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { np_services::read(&source) }).await;
            let mut gone = None;
            let _ = this.update(cx, |this, cx| {
                let mut first = None;
                let wanted = this.session.services_wanted.take();
                let Some(v) = this.services_view_mut() else { return };
                v.loading = false;
                match result {
                    Ok(list) => {
                        // Reopened from the session: the service selected then.
                        if let Some(w) = wanted {
                            if list.iter().any(|x| x.name == w) {
                                first = Some(w);
                            } else {
                                gone = Some(format!("Service {w} is no longer installed."));
                            }
                        }
                        // The first read picks one; later a service that is
                        // gone (removed) leaves nothing selected, never another.
                        if v.services.is_empty() && v.selected.is_none() {
                            v.selected = list.iter().find(|s| !s.is_system()).map(|s| s.name.clone());
                            first = v.selected.clone();
                        } else if v.selected.as_ref().is_some_and(|s| !list.iter().any(|x| &x.name == s)) {
                            v.selected = None;
                        }
                        v.services = list;
                        v.error = None;
                    }
                    Err(e) => v.error = Some(e),
                }
                if let Some(name) = first {
                    this.services_logs(name, false, cx);
                }
                cx.notify();
            });
            if let Some(msg) = gone
                && let Some(handle) = cx.update(|cx| cx.try_global::<crate::MainWindow>().map(|m| m.handle))
            {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.notify_info(msg, window, cx));
                });
            }
        })
        .detach();
    }

    /// Start / stop / restart / remove (stop and remove ask first).
    pub(crate) fn services_action(&mut self, name: String, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.services_view_mut() else { return };
        if !v.elevated {
            self.notify_error("Services are changed with administrator rights: restart Sightframe as administrator.", window, cx);
            return;
        }
        // Windows' own and security software: never from here.
        let Some(svc) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        if svc.protected() {
            self.notify_info("This is part of Windows or of security software: Sightframe does not start, stop or remove it. Use your infrastructure team's tools.", window, cx);
            return;
        }
        // Every change asks first, saying what it does.
        {
            let shown = if svc.display_name.is_empty() { name.clone() } else { svc.display_name.clone() };
            let account = if svc.account.is_empty() { "LocalSystem".to_string() } else { svc.account.clone() };
            let (msg, detail, verb) = match action {
                Action::Start => (format!("Start {shown}?"), format!("It runs as {account}."), "Start"),
                Action::Restart => (
                    format!("Restart {shown}?"),
                    "It stops and starts again: whatever it is doing is interrupted, and anything it serves is unavailable for a moment.".to_string(),
                    "Restart",
                ),
                Action::Stop => (format!("Stop {shown}?"), "Whatever it does stops until it is started again.".to_string(), "Stop"),
                Action::Delete => (
                    format!("Remove the service {name}?"),
                    "Windows forgets it (its program and files stay where they are). Creating it again needs its settings. If it ran as its own account, Windows keeps that account's profile folder (C:\\Windows\\ServiceProfiles) until the next restart.".to_string(),
                    "Remove",
                ),
            };
            // Cancel first: the default, so Enter or Space changes nothing.
            let answer = window.prompt(PromptLevel::Warning, &msg, Some(&detail), &["Cancel", verb], cx);
            cx.spawn_in(window, async move |this, cx| {
                if answer.await == Ok(1) {
                    let _ = this.update(cx, |this, cx| this.services_run(name, action, cx));
                }
            })
            .detach();
        }
    }

    fn services_run(&mut self, name: String, action: Action, cx: &mut Context<Self>) {
        let Some(v) = self.services_view_mut() else { return };
        let what = match action {
            Action::Start => "Starting",
            Action::Stop => "Stopping",
            Action::Restart => "Restarting",
            Action::Delete => "Removing",
        };
        v.busy = Some((name.clone(), what));
        let source = v.source.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let steps = np_services::action_steps(&name, action);
            let r = cx.background_spawn(async move { np_services::run_steps(&source, &steps) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.services_view_mut() {
                    v.busy = None;
                    // A failed start: the reason, straight away.
                    v.diagnosis.remove(&name);
                }
                if let Err((_, e)) = r {
                    this.notify_error_cx(format!("{what} {name}: {e}"), cx);
                    if action == Action::Start || action == Action::Restart {
                        this.services_diagnose(name.clone(), cx);
                        // Windows writes its event log entries a moment after
                        // the failure: look again.
                        let n = name.clone();
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_secs(5)).await;
                            let _ = this.update(cx, |this, cx| this.services_diagnose(n, cx));
                        })
                        .detach();
                    }
                }
                this.services_reload(cx);
            });
        })
        .detach();
    }

    /// Why won't it start: findings, then the event log (slower).
    pub(crate) fn services_diagnose(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(v) = self.services_view_mut() else { return };
        let Some(svc) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        let source = v.source.clone();
        v.diagnosis.insert(name.clone(), None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { (diagnose::check_with(&svc, diagnose::installed_for(&source).as_ref()), diagnose::events(&source, &svc)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.services_view_mut() {
                    v.diagnosis.insert(name, Some(result));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Run the program here and show what it prints.
    /// *Run it here*, after asking: it starts the service's program on the
    /// server.
    pub(crate) fn services_run_here_asking(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.services_view_mut() else { return };
        let Some(svc) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Run {} here?", if svc.display_name.is_empty() { &svc.name } else { &svc.display_name }),
            Some(&format!(
                "Its program starts on this server, as you (not as {}), in its folder, until you stop it here: whatever it does when it runs (connect, process queues, write files) it does now.",
                if svc.account.is_empty() { "LocalSystem" } else { &svc.account }
            )),
            &["Cancel", "Run it"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |this, cx| this.services_run_here(name, cx));
            }
        })
        .detach();
    }

    pub(crate) fn services_run_here(&mut self, name: String, cx: &mut Context<Self>) {
        // Starting its program is a change on the server too.
        if self.settings.read_only {
            return;
        }
        let Some(v) = self.services_view_mut() else { return };
        let Some(svc) = v.services.iter().find(|s| s.name == name).cloned() else { return };
        if svc.protected() {
            return;
        }
        let lines: Arc<Mutex<Vec<String>>> = Default::default();
        let ended: Arc<Mutex<Option<String>>> = Default::default();
        let child: Arc<Mutex<Option<std::process::Child>>> = Default::default();
        if v.source.is_demo() {
            if let Ok(mut l) = lines.lock() {
                l.push("Demo data: the program is not run here.".into());
            }
            if let Ok(mut e) = ended.lock() {
                *e = Some("not run".into());
            }
        } else {
            let env = diagnose::environment(&v.source, &svc.name);
            match diagnose::run_here(&svc, &env) {
                Ok(mut c) => {
                    // stdout and stderr, each on a thread, into one list.
                    for pipe in [c.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>), c.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>)]
                        .into_iter()
                        .flatten()
                    {
                        let lines = lines.clone();
                        std::thread::spawn(move || {
                            use std::io::BufRead;
                            for line in std::io::BufReader::new(pipe).lines().map_while(Result::ok) {
                                if let Ok(mut l) = lines.lock() {
                                    l.push(line);
                                    // Keep the last 2,000 lines.
                                    if l.len() > 2000 {
                                        l.drain(..500);
                                    }
                                }
                            }
                        });
                    }
                    if let Ok(mut slot) = child.lock() {
                        *slot = Some(c);
                    }
                }
                Err(e) => {
                    if let Ok(mut e2) = ended.lock() {
                        *e2 = Some(format!("could not start it: {e}"));
                    }
                }
            }
        }
        v.console = Some(Console { service: name, lines, child: child.clone(), ended: ended.clone() });
        // Redraw while it runs; note when it ends.
        v._console_task = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(250)).await;
            let exited = child.lock().ok().and_then(|mut c| c.as_mut()?.try_wait().ok().flatten());
            if let Some(status) = exited {
                if let Ok(mut e) = ended.lock() {
                    *e = Some(match status.code() {
                        Some(0) => "ended normally (exit code 0)".into(),
                        Some(c) => format!("ended with exit code {}", exit_code_text(c)),
                        None => "ended".into(),
                    });
                }
                if let Ok(mut c) = child.lock() {
                    c.take();
                }
            }
            let done = ended.lock().map(|e| e.is_some()).unwrap_or(true);
            if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                let _ = this.update(cx, |_, cx| cx.notify());
                break;
            }
        });
        cx.notify();
    }

    pub(crate) fn services_stop_console(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = self.services_view_mut()
            && let Some(c) = &v.console
        {
            if let Ok(mut slot) = c.child.lock()
                && let Some(mut child) = slot.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Ok(mut e) = c.ended.lock()
                && e.is_none()
            {
                *e = Some("stopped".into());
            }
        }
        cx.notify();
    }

    /// The new-service dialog.
    pub(crate) fn services_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.services_new_with(None, window, cx)
    }

    /// The dialog with a program filled in already.
    pub(crate) fn services_new_with(&mut self, exe: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.services_view_mut() else { return };
        let (source, existing, elevated) = (v.source.clone(), v.services.clone(), v.elevated);
        let ws = cx.entity().downgrade();
        let dialog = cx.new(|cx| {
            let mut d = NewServiceDialog::new(ws, source, existing, elevated, window, cx);
            if let Some(exe) = exe {
                // `path|arguments` (probes).
                let (exe, args) = exe.split_once('|').unwrap_or((exe.as_str(), ""));
                // `first>second`: one program chosen, then another.
                for one in exe.split('>') {
                    d.exe.update(cx, |s, cx| s.set_value(one.to_string(), window, cx));
                    d.exe_changed(window, cx);
                }
                d.args.update(cx, |s, cx| s.set_value(args.to_string(), window, cx));
            }
            d
        });
        window.open_dialog(cx, move |d, _, _| d.title("New Windows service").w(px(680.)).child(dialog.clone()));
    }

    fn notify_error_cx(&mut self, msg: String, cx: &mut Context<Self>) {
        self.services_error = Some(msg);
        cx.notify();
    }
}

/// The tab's content.
pub fn render_services(ws: &Workspace, v: &ServicesView, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let filter = v.filter.read(cx).value().trim().to_lowercase();
    let shown: Vec<&Service> = v
        .services
        .iter()
        .filter(|s| v.show_all || !s.is_system())
        .filter(|s| {
            filter.is_empty()
                || [&s.name, &s.display_name, &s.account, &s.command_line].iter().any(|t| t.to_lowercase().contains(&filter))
        })
        .collect();
    let header = h_flex()
        .h(px(46.))
        .flex_shrink_0()
        .px_4()
        .gap_3()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(Icon::new(IconName::Settings).small().text_color(theme.muted_foreground))
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Services"))
        .child(div().text_xs().text_color(theme.muted_foreground).child(if v.loading {
            "Reading…".to_string()
        } else {
            format!("{} shown of {}", shown.len(), v.services.len())
        }))
        .when(v.source.is_demo(), |el| {
            el.child(div().px_1p5().rounded(px(4.)).text_xs().text_color(theme.info).bg(theme.info.opacity(0.12)).child("Demo data"))
        })
        .when(ws.settings.read_only, |el| el.child(div().text_xs().text_color(theme.warning).child("Read-only mode (View menu)")))
        .when(!v.elevated && !ws.settings.read_only, |el| el.child(div().text_xs().text_color(theme.warning).child("Read-only: changes need administrator rights")))
        .child(div().flex_1())
        .child(
            Switch::new("svc-all").checked(v.show_all).small().label("Windows' own").on_click(cx.listener(|this, on: &bool, _, cx| {
                if let Some(v) = this.services_view_mut() {
                    v.show_all = *on;
                }
                cx.notify();
            })),
        )
        .child(div().w(px(220.)).child(Input::new(&v.filter).small()))
        .child(
            Button::new("svc-new")
                .icon(IconName::Plus)
                .label("New service")
                .small()
                .on_click(cx.listener(|this, _, window, cx| this.services_new(window, cx))),
        )
        .child(
            Button::new("svc-reload")
                .icon(IconName::RefreshCw)
                .small()
                .ghost()
                .tooltip("Read again")
                .on_click(cx.listener(|this, _, _, cx| this.services_reload(cx))),
        );

    // The list, in three groups.
    let mut list = v_flex().p_2().gap_px();
    let groups: [Group; 3] = [
        ("Needs attention", troubled),
        ("Running", |s| !troubled(s) && s.state != State::Stopped),
        ("Stopped", |s| !troubled(s) && s.state == State::Stopped),
    ];
    for (gi, (title, pick)) in groups.iter().enumerate() {
        let members: Vec<&&Service> = shown.iter().filter(|s| pick(s)).collect();
        if members.is_empty() {
            continue;
        }
        list = list.child(
            h_flex()
                .mt_1()
                .px_1()
                .h(px(22.))
                .items_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if gi == 0 { theme.danger } else { theme.muted_foreground })
                .child(div().flex_1().child(*title))
                .child(members.len().to_string()),
        );
        for s in members {
            let selected = v.selected.as_deref() == Some(s.name.as_str());
            let name = s.name.clone();
            list = list.child(
                v_flex()
                    .id(SharedString::from(format!("svc-row-{}", s.name)))
                    .px_2()
                    .py_1p5()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(selected, |el| el.bg(theme.sidebar_accent))
                    .when(!selected, |el| el.hover(|st| st.bg(theme.sidebar_accent.opacity(0.5))))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(dot(state_color(s.state, cx), 8.))
                            .child(div().flex_1().min_w_0().truncate().text_sm().child(s.display_name.clone())),
                    )
                    .child(div().pl(px(16.)).text_xs().text_color(theme.muted_foreground).truncate().child(format!(
                        "{} · {}",
                        s.name,
                        short_account(&s.account)
                    )))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(v) = this.services_view_mut() {
                            v.selected = Some(name.clone());
                        }
                        this.services_logs(name.clone(), false, cx);
                        cx.notify();
                    })),
            );
        }
    }
    if shown.is_empty() && !v.loading {
        list = list.child(div().p_2().text_sm().text_color(theme.muted_foreground).child(if v.services.is_empty() {
            "No services read."
        } else {
            "None match. Windows' own services are hidden: turn them on above."
        }));
    }

    let detail = match v.selected.as_deref().and_then(|n| v.services.iter().find(|s| s.name == n)) {
        Some(s) => service_detail(ws, v, s, cx),
        None => div().p_6().text_sm().text_color(theme.muted_foreground).child("Select a service.").into_any_element(),
    };
    v_flex()
        .size_full()
        .child(header)
        .when_some(ws.services_error.clone(), |el, e| {
            el.child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .bg(theme.danger.opacity(0.1))
                    .child(div().flex_1().text_sm().child(e))
                    .child(Button::new("svc-err-x").icon(IconName::Close).xsmall().ghost().on_click(cx.listener(|this, _, _, cx| {
                        this.services_error = None;
                        cx.notify();
                    }))),
            )
        })
        .when_some(v.error.clone(), |el, e| el.child(div().px_4().py_2().text_sm().text_color(theme.danger).child(e)))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .items_start()
                .child(
                    div()
                        .id("svc-list")
                        .w(px(290.))
                        .flex_shrink_0()
                        .h_full()
                        .overflow_y_scroll()
                        .border_r_1()
                        .border_color(theme.border)
                        .bg(theme.sidebar)
                        .child(list),
                )
                .child(div().id("svc-detail").flex_1().min_w_0().h_full().overflow_y_scroll().child(detail)),
        )
        .into_any_element()
}

/// A section title on the service page.
fn section_head(title: &'static str, cx: &App) -> Div {
    div().pt_3().text_sm().font_weight(FontWeight::MEDIUM).text_color(cx.theme().foreground).child(title)
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
fn ago(t: Option<std::time::SystemTime>) -> String {
    let Some(secs) = t.and_then(|t| t.elapsed().ok()).map(|d| d.as_secs()) else { return String::new() };
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86400),
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

/// An exit code as Windows people know it: crash codes in hex with what
/// they mean (-532462766 → 0xE0434352, an unhandled .NET exception).
fn exit_code_text(c: i32) -> String {
    if c >= 0 {
        return c.to_string();
    }
    let hex = c as u32;
    let meaning = match hex {
        0xE043_4352 => " (an unhandled .NET exception: its message is above)",
        0xC000_0005 => " (access violation: the program crashed)",
        0xC000_0135 => " (a DLL it needs is missing: often a runtime that is not installed)",
        0xC000_0409 => " (it stopped itself on a fatal error)",
        0xC000_013A => " (stopped with Ctrl+C)",
        0xC000_0142 => " (it could not initialise: a DLL failed to load)",
        _ => "",
    };
    format!("0x{hex:08X}{meaning}")
}

/// `NT SERVICE\Api` → "own account"; `LocalSystem` → "LocalSystem (every right)".
fn short_account(a: &str) -> String {
    let l = a.to_lowercase();
    if l.starts_with("nt service\\") {
        "its own account".into()
    } else if l.is_empty() || l == "localsystem" {
        "LocalSystem (every right)".into()
    } else if l.contains("localservice") || l.contains("local service") {
        "LocalService".into()
    } else if l.contains("networkservice") || l.contains("network service") {
        "NetworkService".into()
    } else {
        a.to_string()
    }
}

fn service_detail(ws: &Workspace, v: &ServicesView, s: &Service, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let busy = v.busy.as_ref().filter(|(n, _)| *n == s.name).map(|(_, w)| *w);
    let any_busy = v.busy.is_some() || !v.elevated || ws.settings.read_only;
    let name = s.name.clone();
    let running = s.state == State::Running;
    let protected = s.protected();
    let tip = if ws.settings.read_only {
        "Read-Only Mode is on (View menu)"
    } else if !v.elevated {
        "Changing a service needs administrator rights"
    } else {
        "Start, stop, restart or remove: each asks first"
    };
    let line = |label: &'static str, value: String| {
        h_flex()
            .gap_3()
            .items_start()
            .text_sm()
            .child(div().w(px(110.)).flex_shrink_0().text_color(theme.muted_foreground).child(label))
            .child(div().flex_1().min_w_0().child(value))
    };
    let exe_dir = np_services::folder_of(&s.exe());
    let mut body = v_flex()
        .p_5()
        .gap_3()
        .child(
            h_flex()
                .gap_2p5()
                .flex_wrap()
                .items_center()
                .child(dot(state_color(s.state, cx), 10.))
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(s.display_name.clone()))
                .child(div().text_sm().text_color(theme.muted_foreground).child(busy.map_or_else(|| s.state.label().to_string(), |b| format!("{b}…"))))
                .child(div().flex_1())
                // Windows' own and security software: no controls at all.
                .when(protected, |el| {
                    el.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(Icon::new(IconName::Inspector).xsmall())
                            .child("Windows or security software: changed with your infrastructure team's tools, not here"),
                    )
                })
                // The rest: one menu, and every item asks first.
                .when(!protected, |el| {
                    let n = name.clone();
                    let ws = cx.entity().downgrade();
                    el.child(
                        Button::new("svc-actions")
                            .label("Actions")
                            .icon(IconName::ChevronDown)
                            .small()
                            .disabled(any_busy)
                            .tooltip(tip)
                            .dropdown_menu(move |mut menu, _, _| {
                                let item = |label: &'static str, action: Action| {
                                    let (n, ws) = (n.clone(), ws.clone());
                                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                        let _ = ws.update(cx, |this, cx| this.services_action(n.clone(), action, window, cx));
                                    })
                                };
                                menu = if running {
                                    menu.item(item("Restart\u{2026}", Action::Restart)).item(item("Stop\u{2026}", Action::Stop))
                                } else {
                                    menu.item(item("Start\u{2026}", Action::Start))
                                };
                                menu.separator().item(item("Remove the service\u{2026}", Action::Delete))
                            }),
                    )
                }),
        )
        .when(!s.description.is_empty(), |el| el.child(div().text_sm().text_color(theme.muted_foreground).child(s.description.clone())))
        .child(line("Name", s.name.clone()))
        .child(line("Runs as", format!("{} ({})", if s.account.is_empty() { "LocalSystem" } else { &s.account }, short_account(&s.account))))
        .child(line("Starts", s.start_type.label().to_string()))
        .child(line("Command line", s.command_line.clone()))
        .when_some(s.pid, |el, p| el.child(line("Process", format!("PID {p}"))));
    if let Some(dir) = exe_dir.clone() {
        body = body.child(h_flex().gap_2().child(Button::new("svc-folder").icon(IconName::FolderOpen).label("Open its folder").xsmall().on_click(
            cx.listener(move |this, _, window, cx| this.iis_open_folder(dir.clone(), window, cx)),
        )));
    }

    // Its logs: found from its settings and the usual places.
    body = body.child(section_head("Logs", cx));
    match v.logs.get(&s.name) {
        None | Some(None) => body = body.child(div().text_xs().text_color(theme.muted_foreground).child("Looking…")),
        Some(Some(folders)) if folders.is_empty() => {
            body = body.child(div().text_xs().text_color(theme.muted_foreground).child(
                "No log files found: none in its settings (NLog, Serilog, a log setting in its config file), no logs folder or .log files next to it. It may log to the Event Viewer only (below), or to a database.",
            ))
        }
        Some(Some(folders)) => {
            for (fi, f) in folders.iter().enumerate() {
                let dir = f.folder.clone();
                let mut files = v_flex().gap_0p5();
                for (i, lf) in f.files.iter().enumerate() {
                    let path = lf.path.clone();
                    let name = lf.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    files = files.child(
                        h_flex()
                            .id(SharedString::from(format!("svc-log-{fi}-{i}")))
                            .gap_2()
                            .px_1()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|st| st.bg(theme.muted.opacity(0.5)))
                            .child(Icon::new(IconName::FileText).xsmall().text_color(theme.muted_foreground))
                            .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
                            .child(div().text_xs().text_color(theme.muted_foreground).child(format!("{} · {}", ago(lf.modified), size(lf.size))))
                            .on_click(cx.listener(move |this, _, window, cx| this.iis_open_files(vec![path.clone()], window, cx))),
                    );
                }
                body = body.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(Icon::new(IconName::FolderOpen).xsmall().text_color(theme.muted_foreground))
                                .child(div().flex_1().min_w_0().truncate().text_xs().font_family(theme.mono_font_family.clone()).child(f.folder.display().to_string()))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(f.source.clone()))
                                .child(Button::new(("svc-log-dir", fi)).label("Open folder").xsmall().ghost().on_click(
                                    cx.listener(move |this, _, window, cx| this.iis_open_folder(dir.clone(), window, cx)),
                                )),
                        )
                        .child(if f.files.is_empty() {
                            div().pl_5().text_xs().text_color(theme.muted_foreground).child("No log files in it yet.").into_any_element()
                        } else {
                            files.into_any_element()
                        }),
                );
            }
        }
    }

    // What it (and Windows about it) wrote to the event log.
    let n_ev = name.clone();
    body = body.child(
        h_flex()
            .pt_3()
            .gap_2()
            .items_center()
            .child(div().flex_1().text_sm().font_weight(FontWeight::MEDIUM).child("Event Viewer"))
            .when(v.events.contains_key(&s.name), |el| {
                el.child(Switch::new("svc-ev-errors").checked(v.errors_only).small().label("Errors and warnings only").on_click(cx.listener(
                    |this, on: &bool, _, cx| {
                        if let Some(v) = this.services_view_mut() {
                            v.errors_only = *on;
                        }
                        cx.notify();
                    },
                )))
            })
            .child(
                Button::new("svc-events")
                    .icon(IconName::RefreshCw)
                    .label(if v.events.contains_key(&s.name) { "Read again" } else { "Show recent events" })
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| this.services_events(n_ev.clone(), cx))),
            ),
    );
    // Security software that can stop a program without the service saying why.
    let products = np_services::security::detect(&v.services);
    let n_rep = name.clone();
    body = body.child(
        h_flex()
            .gap_2()
            .items_center()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().flex_1().min_w_0().child(if products.is_empty() {
                "No endpoint security software found by its service.".to_string()
            } else {
                format!(
                    "Security software: {}",
                    products.iter().map(|p| format!("{}{}", p.product, if p.running { "" } else { " (not running)" })).collect::<Vec<_>>().join(", ")
                )
            }))
            .child(
                Button::new("svc-sec-report")
                    .icon(IconName::Copy)
                    .label("Copy report for the security team")
                    .xsmall()
                    .ghost()
                    .tooltip("The program with its SHA-256, its account and command line, exit codes and events, and the security software, as text to send")
                    .on_click(cx.listener(move |this, _, window, cx| this.services_security_report(n_rep.clone(), window, cx))),
            ),
    );
    match v.events.get(&s.name) {
        Some(None) => body = body.child(div().text_xs().text_color(theme.muted_foreground).child("Reading…")),
        Some(Some(list)) => {
            let shown: Vec<&Event> = list.iter().filter(|e| !v.errors_only || matches!(e.level, 1..=3)).collect();
            if shown.is_empty() {
                body = body.child(div().text_xs().text_color(theme.muted_foreground).child(if v.source.is_demo() {
                    "Demo data: the event log is read on the server only."
                } else {
                    "Nothing in the last 7 days: it does not write to the Event Viewer, and Windows noted nothing about it."
                }));
            } else {
                let mut ev = v_flex().gap_1p5();
                for e in shown.into_iter().take(40) {
                    let color = match e.level {
                        1 | 2 => theme.danger,
                        3 => theme.warning,
                        _ => theme.muted_foreground,
                    };
                    ev = ev.child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(dot(color, 7.).mt(px(5.)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!("{} · {} · {}", e.date, e.source, e.id)))
                                    .child(div().text_xs().child(e.text.clone())),
                            ),
                    );
                }
                body = body.child(ev);
            }
        }
        None => {}
    }

    // Why won't it start?
    let n1 = name.clone();
    let n2 = name.clone();
    body = body.child(
        h_flex()
            .pt_3()
            .gap_2()
            .items_center()
            .child(div().flex_1().text_sm().font_weight(FontWeight::MEDIUM).child(if running { "Check it" } else { "Why won't it start?" }))
            .child(Button::new("svc-diagnose").icon(IconName::Search).label("Diagnose").small().on_click(
                cx.listener(move |this, _, _, cx| this.services_diagnose(n1.clone(), cx)),
            ))
            .child(
                Button::new("svc-run-here")
                    .icon(IconName::Play)
                    .label("Run it here")
                    .small()
                    .tooltip("Start its program directly (as you, in its folder, with its arguments and environment) and show what it prints")
                    .disabled(running || protected || ws.settings.read_only)
                    .on_click(cx.listener(move |this, _, window, cx| this.services_run_here_asking(n2.clone(), window, cx))),
            ),
    );
    match v.diagnosis.get(&s.name) {
        Some(None) => body = body.child(div().text_sm().text_color(theme.muted_foreground).child("Looking…")),
        Some(Some((findings, events))) => {
            let mut list = v_flex().rounded(px(6.)).border_1().border_color(theme.border).overflow_hidden();
            for (i, f) in findings.iter().enumerate() {
                let color = match f.level {
                    Level::Problem => theme.danger,
                    Level::Warning => theme.warning,
                    Level::Info => theme.info,
                    Level::Ok => theme.success,
                };
                let fix = f.fix.clone();
                list = list.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .items_start()
                        .when(i > 0, |el| el.border_t_1().border_color(theme.border))
                        .child(dot(color, 8.).mt(px(5.)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(f.title.clone()))
                                .child(div().text_xs().text_color(theme.muted_foreground).child(f.detail.clone())),
                        )
                        .when_some(fix, |el, fix| {
                            el.child(
                                Button::new(("svc-fix", i))
                                    .icon(IconName::Copy)
                                    .label("Copy fix")
                                    .xsmall()
                                    .outline()
                                    .tooltip(format!("Run as administrator:\n{fix}"))
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(fix.clone()))),
                            )
                        }),
                );
                // A runtime to install: how, right under it.
                if let Some(help) = &f.install {
                    list = list.child(div().px_3().pb_3().pl(px(28.)).child(crate::runtime_ui::install_card(help, &format!("svc-rt-{i}"), cx)));
                }
            }
            body = body.child(list);
            if !events.is_empty() {
                let mut ev = v_flex().gap_1();
                for e in events {
                    ev = ev.child(
                        v_flex()
                            .gap_0p5()
                            .child(div().text_xs().text_color(theme.muted_foreground).child(format!("{} · {} · event {}", e.date, e.source, e.id)))
                            .child(div().text_xs().child(e.text.clone())),
                    );
                }
                body = body
                    .child(div().pt_2().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child("EVENT LOG (LAST 24 H)"))
                    .child(ev);
            } else if !v.source.is_demo() {
                body = body.child(div().text_xs().text_color(theme.muted_foreground).child("No event log entries about it in the last 24 hours."));
            }
        }
        None => {}
    }

    // Run it here: its output.
    if let Some(c) = v.console.as_ref().filter(|c| c.service == s.name) {
        let lines = c.lines.lock().map(|l| l.clone()).unwrap_or_default();
        let ended = c.ended.lock().ok().and_then(|e| e.clone());
        let tail: Vec<String> = lines.iter().rev().take(400).rev().cloned().collect();
        body = body.child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .pt_2()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted_foreground).child(match &ended {
                            Some(e) => format!("ITS OUTPUT · it {e}"),
                            None => "ITS OUTPUT · running (as you, not as its account)".into(),
                        }))
                        .when(ended.is_none(), |el| {
                            el.child(Button::new("svc-console-stop").icon(IconName::Square).label("Stop it").xsmall().on_click(
                                cx.listener(|this, _, _, cx| this.services_stop_console(cx)),
                            ))
                        }),
                )
                .child(
                    div()
                        .id("svc-console")
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(px(6.))
                        .bg(theme.muted.opacity(0.5))
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .children(if tail.is_empty() { vec!["(nothing printed yet)".to_string()] } else { tail }.into_iter().map(|l| div().child(l))),
                )
                .child(div().text_xs().text_color(theme.muted_foreground).child(
                    "If it fails here too, the error is in the program or its settings. If it runs here but not as a service: its account's rights, its working folder (System32 for services), or it does not speak to the service manager.",
                )),
        );
    }
    body.into_any_element()
}

/// The new-service dialog's content.
pub struct NewServiceDialog {
    ws: WeakEntity<Workspace>,
    source: Source,
    existing: Vec<Service>,
    elevated: bool,
    exe: Entity<InputState>,
    name: Entity<InputState>,
    display: Entity<InputState>,
    description: Entity<InputState>,
    args: Entity<InputState>,
    env: Entity<InputState>,
    folders: Entity<InputState>,
    gmsa: Entity<InputState>,
    account: u8,
    start: StartType,
    restart: bool,
    least: bool,
    show_commands: bool,
    /// All the settings, not just the summary of the defaults.
    advanced: bool,
    /// The names filled in from the program (replaced when it changes, as
    /// long as nobody edited them).
    auto_name: String,
    auto_display: String,
    auto_folders: String,
    auto_env: String,
    /// Suggested arguments shown.
    show_suggestions: bool,
    /// Why the program may not run as a service, shown.
    show_why: bool,
    kind: Option<np_services::ExeKind>,
    /// What this server has installed (read when the dialog opens).
    installed: Option<diagnose::Installed>,
    /// What the program runs on, and how to install it when it is missing.
    runtime: Option<(String, Option<np_formats::runtime::InstallHelp>)>,
    show_install: bool,
    /// Usual arguments and environment for that kind of program.
    suggestions: Option<np_services::args::Suggestions>,
    /// What the program said it takes (`-h`): `None` while asking.
    options: Option<Option<Result<Vec<np_services::args::Option_>, String>>>,
    running: bool,
    result: Option<Result<String, String>>,
    _subs: Vec<Subscription>,
}

impl NewServiceDialog {
    fn new(ws: WeakEntity<Workspace>, source: Source, existing: Vec<Service>, elevated: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |ph: &str, window: &mut Window, cx: &mut Context<Self>| cx.new(|cx| InputState::new(window, cx).placeholder(ph.to_string()));
        let exe = input(r"The program, e.g. C:\Services\Sync\sync.exe", window, cx);
        let name = input("Contoso.Sync", window, cx);
        let display = input("Contoso Sync", window, cx);
        let description = input("What it does (shown in services.msc)", window, cx);
        let args = input("Arguments (optional)", window, cx);
        let env = input("NAME=value; NAME2=value (only this service sees them)", window, cx);
        let folders = input(r"Folders it writes to, ; between (logs, data)", window, cx);
        let gmsa = input(r"CONTOSO\svc-sync$", window, cx);
        let subs = vec![cx.subscribe_in(&exe, window, |this: &mut Self, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::Change) {
                this.exe_changed(window, cx);
            }
        })];
        let installed = diagnose::installed_for(&source);
        let mut d = NewServiceDialog {
            ws,
            source,
            existing,
            elevated,
            exe,
            name,
            display,
            description,
            args,
            env,
            folders,
            gmsa,
            account: 0,
            start: StartType::Delayed,
            restart: true,
            least: true,
            show_commands: false,
            advanced: false,
            auto_name: String::new(),
            auto_display: String::new(),
            auto_folders: String::new(),
            auto_env: String::new(),
            show_suggestions: false,
            show_why: false,
            kind: None,
            suggestions: None,
            options: None,
            installed,
            runtime: None,
            show_install: false,
            running: false,
            result: None,
            _subs: subs,
        };
        d.exe_changed(window, cx);
        d
    }

    fn val(e: &Entity<InputState>, cx: &App) -> String {
        e.read(cx).value().trim().to_string()
    }

    /// A program chosen: suggest names and a logs folder, and look at it.
    fn exe_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let exe = PathBuf::from(Self::val(&self.exe, cx));
        self.kind = exe.is_file().then(|| np_services::inspect_exe(&exe));
        self.suggestions = self.kind.as_ref().map(|k| np_services::args::suggest(&exe, k));
        self.runtime = match (&self.kind, &self.installed) {
            (Some(k), Some(inst)) => diagnose::runtime_status(&exe, k, inst),
            _ => None,
        };
        self.options = None;
        // The usual environment for this kind, filled in (visible, editable)
        // and following the program while nobody edited it.
        let env_now = Self::val(&self.env, cx);
        if env_now.is_empty() || env_now == self.auto_env {
            let v = self.suggestions.as_ref().and_then(|s| s.env.first()).map(|h| h.text.clone()).unwrap_or_default();
            self.env.update(cx, |st, cx| st.set_value(v.clone(), window, cx));
            self.auto_env = v;
        }
        // Names from the program, once it is a real file (not while its path
        // is being typed), and only while they are still ours: a name typed
        // by hand stays.
        let stem = exe
            .to_string_lossy()
            .rsplit(['\\', '/'])
            .next()
            .map(|f| f.rsplit_once('.').map_or(f, |(a, _)| a).to_string())
            .unwrap_or_default();
        if exe.is_file() && !stem.is_empty() {
            let n: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c)).collect();
            let d = stem.replace(['.', '-', '_'], " ");
            let name_now = Self::val(&self.name, cx);
            if name_now.is_empty() || name_now == self.auto_name {
                self.name.update(cx, |s, cx| s.set_value(n.clone(), window, cx));
                self.auto_name = n;
            }
            let display_now = Self::val(&self.display, cx);
            if display_now.is_empty() || display_now == self.auto_display {
                self.display.update(cx, |s, cx| s.set_value(d.clone(), window, cx));
                self.auto_display = d;
            }
        }
        // Its logs folder may be written to: this program's, never the one
        // chosen before (re-derived while nobody edited the field).
        let folders_now = Self::val(&self.folders, cx);
        if folders_now.is_empty() || folders_now == self.auto_folders {
            let logs = np_services::folder_of(&exe)
                .map(|d| d.join("logs"))
                .filter(|l| exe.is_file() && l.is_dir())
                .map(|l| l.display().to_string())
                .unwrap_or_default();
            self.folders.update(cx, |s, cx| s.set_value(logs.clone(), window, cx));
            self.auto_folders = logs;
        }
        cx.notify();
    }

    /// Add `text` to a `;`/space separated field unless it is there.
    fn append(field: &Entity<InputState>, text: &str, sep: &str, window: &mut Window, cx: &mut Context<Self>) {
        let cur = Self::val(field, cx);
        if cur.contains(text) {
            return;
        }
        let next = if cur.is_empty() { text.to_string() } else { format!("{cur}{sep}{text}") };
        field.update(cx, |s, cx| s.set_value(next, window, cx));
    }

    /// A clickable suggestion, with why on hover.
    fn chip(&self, id: String, text: String, why: String, on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        div()
            .id(SharedString::from(id))
            .px_1p5()
            .py_0p5()
            .rounded(px(4.))
            .border_1()
            .border_color(theme.border)
            .max_w(px(500.))
            .truncate()
            .text_xs()
            .font_family(theme.mono_font_family.clone())
            .cursor_pointer()
            .hover(|s| s.bg(theme.muted))
            .child(text)
            .when(!why.is_empty(), |el| el.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(why.clone()).build(window, cx)))
            .on_click(cx.listener(move |this, _, window, cx| on(this, window, cx)))
            .into_any_element()
    }

    /// Under Arguments: a path to fix first (if any), then one quiet line
    /// with suggestions on request.
    fn args_help(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let mut out = Vec::new();
        let indent = |el: AnyElement| h_flex().pl(px(122.)).child(div().flex_1().min_w_0().child(el)).into_any_element();
        // A relative path: the one thing worth saying unasked.
        let exe = PathBuf::from(Self::val(&self.exe, cx));
        for (i, (rel, full)) in np_services::args::relative_paths(&Self::val(&self.args, cx), &exe).into_iter().enumerate() {
            let (r, f) = (rel.clone(), if full.contains(' ') { format!("\"{full}\"") } else { full.clone() });
            out.push(indent(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(Icon::new(IconName::Info).xsmall().text_color(theme.warning))
                    .child(div().flex_1().min_w_0().text_xs().child(format!(
                        "Use the full path for {rel}: a service doesn't start in its program's folder."
                    )))
                    .child(Button::new(("ns-abs", i)).label("Fix it").xsmall().on_click(cx.listener(move |this, _, window, cx| {
                        let next = Self::val(&this.args, cx).replace(r.as_str(), &f);
                        this.args.update(cx, |s, cx| s.set_value(next, window, cx));
                        cx.notify();
                    })))
                    .into_any_element(),
            ));
        }
        let Some(s) = self.suggestions.clone() else { return out };
        let have = Self::val(&self.args, cx);
        let fresh: Vec<_> = s.args.iter().filter(|h| !have.contains(&h.text)).collect();
        let something = !fresh.is_empty() || s.can_ask;
        out.push(indent(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().text_xs().text_color(theme.muted_foreground).child(s.summary.clone()))
                .when(something, |el| {
                    el.child(
                        Button::new("ns-suggest")
                            .label(if self.show_suggestions { "Hide suggestions" } else { "Suggestions" })
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_suggestions = !this.show_suggestions;
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        ));
        if !self.show_suggestions {
            return out;
        }
        let mut chips = h_flex().gap_1().flex_wrap().items_center();
        for (i, h) in fresh.into_iter().enumerate() {
            let t = h.text.clone();
            chips = chips.child(self.chip(format!("ns-arg-{i}"), h.text.clone(), h.why.clone(), move |this, window, cx| {
                Self::append(&this.args, &t, " ", window, cx)
            }, cx));
        }
        if s.can_ask {
            chips = chips.child(
                Button::new("ns-ask")
                    .label(if matches!(self.options, Some(None)) { "Asking…" } else { "Ask the program" })
                    .xsmall()
                    .ghost()
                    .tooltip("Starts it with -h / --help for a few seconds and lists the options it prints")
                    .on_click(cx.listener(|this, _, _, cx| this.ask_options(cx))),
            );
        }
        out.push(indent(chips.into_any_element()));
        match &self.options {
            Some(Some(Ok(opts))) if opts.is_empty() => {
                out.push(indent(div().text_xs().text_color(theme.muted_foreground).child("It didn't list any options.").into_any_element()))
            }
            Some(Some(Ok(opts))) => {
                let mut list = h_flex().gap_1().flex_wrap();
                for (i, o) in opts.iter().enumerate() {
                    let text = if o.value.is_empty() { o.flag.clone() } else { format!("{} <{}>", o.flag, o.value) };
                    let insert = if o.value.is_empty() { o.flag.clone() } else { format!("{} ", o.flag) };
                    list = list.child(self.chip(format!("ns-opt-{i}"), text, o.help.clone(), move |this, window, cx| {
                        Self::append(&this.args, insert.trim_end(), " ", window, cx)
                    }, cx));
                }
                out.push(indent(list.into_any_element()));
            }
            Some(Some(Err(e))) => out.push(indent(div().text_xs().text_color(theme.muted_foreground).child(e.clone()).into_any_element())),
            _ => {}
        }
        out
    }

    /// Under Environment: the usual variables for this kind.
    fn env_help(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(s) = self.suggestions.clone() else { return Vec::new() };
        let have = Self::val(&self.env, cx);
        let fresh: Vec<_> = s.env.iter().filter(|h| !have.contains(h.text.split('=').next().unwrap_or(""))).collect();
        if fresh.is_empty() {
            return Vec::new();
        }
        let mut chips = h_flex().gap_1().flex_wrap().items_center().child(div().text_xs().text_color(cx.theme().muted_foreground).child("Suggested:"));
        for (i, h) in fresh.into_iter().enumerate() {
            let t = h.text.clone();
            chips = chips.child(self.chip(format!("ns-env-{i}"), h.text.clone(), h.why.clone(), move |this, window, cx| {
                Self::append(&this.env, &t, "; ", window, cx)
            }, cx));
        }
        vec![h_flex().pl(px(122.)).child(chips).into_any_element()]
    }

    /// Run the program's -h / --help (only on request: it is the program).
    fn ask_options(&mut self, cx: &mut Context<Self>) {
        let (Some(kind), exe) = (self.kind.clone(), PathBuf::from(Self::val(&self.exe, cx))) else { return };
        if self.source.is_demo() {
            self.options = Some(Some(Err("Demo data: the program is not run.".into())));
            cx.notify();
            return;
        }
        self.options = Some(None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async move { np_services::args::ask_options(&exe, &kind).map(|t| np_services::args::parse_options(&t)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.options = Some(Some(r));
                cx.notify();
            });
        })
        .detach();
    }

    fn spec(&self, cx: &App) -> NewService {
        let split = |t: String| t.split(';').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
        NewService {
            name: Self::val(&self.name, cx),
            display_name: Some(Self::val(&self.display, cx)).filter(|d| !d.is_empty()).unwrap_or_else(|| Self::val(&self.name, cx)),
            description: Self::val(&self.description, cx),
            exe: PathBuf::from(Self::val(&self.exe, cx)),
            args: Self::val(&self.args, cx),
            account: match self.account {
                1 => Account::LocalService,
                2 => Account::NetworkService,
                3 => Account::Managed(Self::val(&self.gmsa, cx)),
                _ => Account::Virtual,
            },
            start: self.start,
            restart_on_failure: self.restart,
            environment: split(Self::val(&self.env, cx))
                .into_iter()
                .map(|kv| match kv.split_once('=') {
                    Some((k, v)) => (k.trim().to_string(), v.trim().to_string()),
                    None => (kv, String::new()),
                })
                .collect(),
            write_folders: split(Self::val(&self.folders, cx)).into_iter().map(PathBuf::from).collect(),
            least_privileges: self.least,
        }
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Service program".into()) });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.exe.update(cx, |s, cx| s.set_value(p.display().to_string(), window, cx));
                this.exe_changed(window, cx);
            });
        })
        .detach();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let spec = self.spec(cx);
        if self.running || !np_services::check_new(&spec, &self.existing).is_empty() {
            return;
        }
        self.running = true;
        cx.notify();
        let source = self.source.clone();
        cx.spawn(async move |this, cx| {
            let steps = np_services::create_steps(&spec);
            let name = spec.name.clone();
            let r = cx.background_spawn(async move { np_services::run_steps(&source, &steps).map(|_| steps.len()) }).await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                this.result = Some(match r {
                    Ok(_) if this.source.is_demo() => Ok("Demo data: nothing was created.".into()),
                    Ok(_) => Ok(format!("Created {name}. Start it from its page; Diagnose tells why if it does not.")),
                    Err((done, e)) => Err(format!(
                        "{e}{}",
                        if done > 0 { format!(" ({done} step(s) done before: remove the service and create it again)") } else { String::new() }
                    )),
                });
                let _ = this.ws.update(cx, |ws, cx| {
                    if let Some(v) = ws.services_view_mut() {
                        v.selected = Some(name.clone());
                    }
                    ws.services_reload(cx);
                });
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for NewServiceDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let spec = self.spec(cx);
        let typed = !Self::val(&self.exe, cx).is_empty();
        let problems = if typed { np_services::check_new(&spec, &self.existing) } else { vec![] };
        let row = |label: &'static str, el: AnyElement| {
            h_flex()
                .gap_3()
                .items_center()
                .child(div().w(px(110.)).flex_shrink_0().text_sm().text_color(theme.muted_foreground).child(label))
                .child(div().flex_1().min_w_0().child(el))
        };
        let indent = |el: AnyElement| h_flex().pl(px(122.)).child(div().flex_1().min_w_0().child(el));
        const ACCOUNTS: [(&str, &str); 4] = [
            ("Its own limited account", "Recommended. No password, and no rights beyond the folders below."),
            ("LocalService", "A shared limited account; anonymous on the network."),
            ("NetworkService", "Limited, but uses the computer's identity on the network (SQL Server with Windows login, file shares)."),
            ("Managed service account", "A domain account whose password Windows manages (gMSA)."),
        ];

        // 1. The program, and one calm line about it.
        let mut body = v_flex().gap_2().child(row(
            "Program",
            h_flex()
                .gap_2()
                .child(div().flex_1().child(Input::new(&self.exe).small()))
                .child(Button::new("ns-browse").label("Browse…").small().on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))))
                .into_any_element(),
        ));
        if let Some(kind) = self.kind.clone() {
            let (icon, color, text) = match kind.is_service() {
                Some(true) => (IconName::CircleCheck, theme.success, format!("Ready to run as a service · {}", kind.label())),
                Some(false) => (IconName::TriangleAlert, theme.warning, "It doesn't look built to run as a service: Windows may stop it after 30 seconds.".to_string()),
                None => (IconName::Info, theme.muted_foreground, "Can't tell whether it's built as a service. If it doesn't start, Diagnose will say why.".to_string()),
            };
            let why = kind.advice().filter(|_| kind.is_service() == Some(false)).map(str::to_string);
            body = body.child(indent(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Icon::new(icon).xsmall().text_color(color))
                            .child(div().text_xs().child(text))
                            .when(why.is_some(), |el| {
                                el.child(Button::new("ns-why").label(if self.show_why { "Hide" } else { "Why?" }).xsmall().ghost().on_click(cx.listener(|this, _, _, cx| {
                                    this.show_why = !this.show_why;
                                    cx.notify();
                                })))
                            }),
                    )
                    .when_some(why.filter(|_| self.show_why), |el, w| el.child(div().text_xs().text_color(theme.muted_foreground).child(w)))
                    .into_any_element(),
            ));
        }

        // What it runs on: installed, or how to install it.
        if let Some((on, help)) = self.runtime.clone() {
            body = body.child(indent(match help {
                None => h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(Icon::new(IconName::CircleCheck).xsmall().text_color(theme.success))
                    .child(div().text_xs().child(if on.starts_with("Self-contained") { on.clone() } else { format!("Runs on {on}: installed here") }))
                    .into_any_element(),
                Some(h) => v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Icon::new(IconName::Info).xsmall().text_color(theme.warning))
                            .child(div().text_xs().child(format!("Needs the {}, which isn't installed here.", h.product)))
                            .child(
                                Button::new("ns-install")
                                    .label(if self.show_install { "Hide" } else { "How to install" })
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_install = !this.show_install;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(self.show_install, |el| el.child(crate::runtime_ui::install_card(&h, "ns-rt", cx)))
                    .into_any_element(),
            }));
        }

        // 2. Name and arguments.
        body = body
            .child(row("Name", Input::new(&self.name).small().into_any_element()))
            .child(row("Arguments", Input::new(&self.args).small().into_any_element()))
            .children(self.args_help(cx));

        // 3. How it will run: the defaults in words, changed on request.
        let account = ACCOUNTS[self.account as usize].0.to_lowercase();
        let writes: Vec<String> = spec
            .write_folders
            .iter()
            .map(|f| f.file_name().map(|n| format!("{}\\", n.to_string_lossy())).unwrap_or_else(|| f.display().to_string()))
            .collect();
        let item = |text: String| {
            h_flex()
                .gap_1p5()
                .items_center()
                .text_xs()
                .child(Icon::new(IconName::Check).xsmall().text_color(theme.success))
                .child(text)
        };
        body = body.child(
            v_flex()
                .mt_1()
                .p_3()
                .gap_1()
                .rounded(px(6.))
                .bg(theme.muted.opacity(0.5))
                .child(
                    h_flex()
                        .items_center()
                        .child(div().flex_1().text_sm().font_weight(FontWeight::MEDIUM).child("How it will run"))
                        .child(
                            Button::new("ns-advanced")
                                .label(if self.advanced { "Done" } else { "Change settings" })
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.advanced = !this.advanced;
                                    cx.notify();
                                })),
                        ),
                )
                .child(item(format!("Runs as {account}")))
                .child(item(match self.start {
                    StartType::Delayed => "Starts by itself, a moment after Windows starts".into(),
                    StartType::Automatic => "Starts by itself with Windows".into(),
                    StartType::Manual => "Starts only when you start it".into(),
                    StartType::Disabled => "Disabled".into(),
                }))
                .when(self.restart, |el| el.child(item("Restarts by itself if it crashes".into())))
                .child(item(if writes.is_empty() {
                    "Can read its own folder (and write nowhere)".into()
                } else {
                    format!("Can read its own folder and write to {}", writes.join(", "))
                }))
                .when(!spec.environment.is_empty(), |el| {
                    el.child(item(format!(
                        "Sees {}",
                        spec.environment.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")
                    )))
                }),
        );

        // Everything else, when asked for.
        if self.advanced {
            let account_menu = {
                let current = self.account;
                let this = cx.entity().downgrade();
                Button::new("ns-account").label(ACCOUNTS[self.account as usize].0).small().dropdown_menu(move |mut menu, _, _| {
                    for (i, (l, _)) in ACCOUNTS.iter().enumerate() {
                        let this = this.clone();
                        menu = menu.item(PopupMenuItem::new(*l).checked(current as usize == i).on_click(move |_, _, cx| {
                            let _ = this.update(cx, |d, cx| {
                                d.account = i as u8;
                                cx.notify();
                            });
                        }));
                    }
                    menu
                })
            };
            let start_menu = {
                let current = self.start;
                let this = cx.entity().downgrade();
                Button::new("ns-start").label(self.start.label()).small().dropdown_menu(move |mut menu, _, _| {
                    for t in [StartType::Delayed, StartType::Automatic, StartType::Manual] {
                        let this = this.clone();
                        menu = menu.item(PopupMenuItem::new(t.label()).checked(current == t).on_click(move |_, _, cx| {
                            let _ = this.update(cx, |d, cx| {
                                d.start = t;
                                cx.notify();
                            });
                        }));
                    }
                    menu
                })
            };
            body = body
                .child(row("Display name", Input::new(&self.display).small().into_any_element()))
                .child(row("Description", Input::new(&self.description).small().into_any_element()))
                .child(row(
                    "Runs as",
                    v_flex()
                        .gap_1()
                        .child(h_flex().child(account_menu))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(ACCOUNTS[self.account as usize].1))
                        .when(self.account == 3, |el| el.child(Input::new(&self.gmsa).small()))
                        .into_any_element(),
                ))
                .child(row("Writes to", Input::new(&self.folders).small().into_any_element()))
                .child(row("Environment", Input::new(&self.env).small().into_any_element()))
                .children(self.env_help(cx))
                .child(row(
                    "Starts",
                    h_flex()
                        .gap_3()
                        .items_center()
                        .child(start_menu)
                        .child(Switch::new("ns-restart").checked(self.restart).small().label("Restart if it crashes").on_click(cx.listener(|this, v: &bool, _, cx| {
                            this.restart = *v;
                            cx.notify();
                        })))
                        .into_any_element(),
                ))
                .child(row(
                    "Rights",
                    Switch::new("ns-least")
                        .checked(self.least)
                        .small()
                        .label("Only the basics every program needs (recommended)")
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            this.least = *v;
                            cx.notify();
                        }))
                        .into_any_element(),
                ));
            let steps = np_services::create_steps(&spec);
            body = body.child(
                h_flex().child(
                    Button::new("ns-commands")
                        .label(if self.show_commands { "Hide the commands" } else { "Show the commands it runs" })
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_commands = !this.show_commands;
                            cx.notify();
                        })),
                ),
            );
            if self.show_commands {
                let mut list = v_flex().gap_1();
                for st in &steps {
                    list = list.child(
                        v_flex()
                            .child(div().text_xs().text_color(theme.muted_foreground).child(st.what.clone()))
                            .child(div().text_xs().font_family(theme.mono_font_family.clone()).child(st.display())),
                    );
                }
                // Scrolls, so the buttons below stay on screen.
                body = body.child(
                    div().id("ns-command-list").max_h(px(220.)).overflow_y_scroll().p_2().rounded(px(6.)).bg(theme.muted.opacity(0.5)).child(list),
                );
            }
        }

        match &self.result {
            Some(Ok(m)) => body = body.child(div().text_sm().text_color(theme.success).child(m.clone())),
            Some(Err(e)) => body = body.child(div().text_sm().text_color(theme.danger).child(e.clone())),
            None => {}
        }
        let done = matches!(self.result, Some(Ok(_)));
        // Only what blocks creating, in a few words.
        let note: Option<(String, Hsla)> = if let Some(p) = problems.first() {
            Some((p.clone(), theme.danger))
        } else if self.source.is_demo() {
            Some(("Demo data: nothing is created.".into(), theme.muted_foreground))
        } else if !self.elevated {
            Some(("Needs Sightframe running as administrator.".into(), theme.warning))
        } else {
            None
        };
        let can = !self.running && problems.is_empty() && typed && !done && (self.elevated || self.source.is_demo());
        body.child(
            h_flex()
                .pt_2()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().text_xs().when_some(note, |el, (t, c)| el.text_color(c).child(t)))
                .child(Button::new("ns-close").label(if done { "Close" } else { "Cancel" }).small().on_click(|_, window, cx| window.close_dialog(cx)))
                .when(!done, |el| {
                    el.child(
                        Button::new("ns-create")
                            .label(if self.running { "Creating…" } else { "Create service" })
                            .small()
                            .primary()
                            .disabled(!can)
                            .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                    )
                }),
        )
    }
}

impl Workspace {
    /// Probe (`NOTEPADPRO_PROBE_SERVICES=<name>[:diagnose|:new|:run|:events|:report]`): open
    /// the Services tab, select `name`, and do that.
    pub(crate) fn probe_services(&mut self, spec: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_services(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let (name, what) = spec.split_once(':').unwrap_or((spec.as_str(), ""));
                if let Some(v) = this.services_view_mut() {
                    v.selected = Some(name.to_string());
                }
                this.services_logs(name.to_string(), false, cx);
                match what {
                    "diagnose" => this.services_diagnose(name.to_string(), cx),
                    "run" => this.services_run_here(name.to_string(), cx),
                    "events" => this.services_events(name.to_string(), cx),
                    "report" => this.services_security_report(name.to_string(), window, cx),
                    "new" => this.services_new(window, cx),
                    w if w.starts_with("new=") => this.services_new_with(Some(w[4..].to_string()), window, cx),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn exit_codes_read_like_windows() {
        assert_eq!(super::exit_code_text(1), "1");
        assert!(super::exit_code_text(-532462766).starts_with("0xE0434352 (an unhandled .NET exception"));
        assert!(super::exit_code_text(0xC0000135u32 as i32).contains("DLL"));
    }
}
