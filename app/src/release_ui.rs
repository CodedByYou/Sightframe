//! Switching an application to release folders: a preview of what changes
//! (IIS's folder, which folders stay real and shared, which are other
//! applications'), then the conversion and the IIS change in one step, so
//! the app is never reachable twice (`Site\` and `Site\current\`).

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_deploy::Skip;
use np_deploy::release::{self, CURRENT};
use np_iis_manager::run::Source;
use np_iis_manager::{Change, Server};

use crate::workspace::Workspace;

pub struct ConvertDialog {
    ws: WeakEntity<Workspace>,
    /// appcmd id (`Api/`).
    app_id: String,
    /// `api.contoso.com`, for the title line.
    label: String,
    /// The application's folder on this machine (becomes `Site\`).
    site: PathBuf,
    /// The folder as IIS holds it (`D:\sites\prod\Api`, `%SystemDrive%\…`).
    iis_path: String,
    source: Source,
    server: Server,
    /// Folders directly inside: (name, data folder?).
    folders: Vec<(String, bool)>,
    /// Other applications' and virtual directories' folders: left out.
    skips: Vec<Skip>,
    demo: bool,
    elevated: bool,
    /// An unfinished in-place deploy of this application.
    blocked: bool,
    running: bool,
    error: Option<String>,
}

impl ConvertDialog {
    fn convert(&mut self, cx: &mut Context<Self>) {
        if self.running || self.demo || !self.elevated || self.blocked {
            return;
        }
        self.running = true;
        self.error = None;
        cx.notify();
        let site = self.site.clone();
        let data: Vec<String> = self.folders.iter().filter(|(_, d)| *d).map(|(n, _)| n.clone()).collect();
        let skip: Vec<String> = self.skips.iter().map(|s| s.rel.clone()).collect();
        let change = Change::PhysicalPath {
            app: self.app_id.clone(),
            path: format!("{}\\{CURRENT}", self.iis_path.trim_end_matches(['\\', '/'])),
        };
        let (source, mut server) = (self.source.clone(), self.server.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    release::convert(&site, &data, &skip)?;
                    // IIS at once: until it serves `current`, the app would
                    // also answer under /current/.
                    if let Err((_, e)) = np_iis_manager::run::apply(&source, &mut server, &[change]) {
                        let undo = release::unconvert(&site).err().map(|u| format!(" Removing the release folders failed too: {u}")).unwrap_or_default();
                        return Err(format!("IIS could not be pointed at the release folder: {}. Nothing changed.{undo}", crate::deploy_ui::clause(&e, true)));
                    }
                    Ok(())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                match result {
                    Ok(()) => {
                        let _ = this.ws.update(cx, |ws, cx| ws.iis_reload(cx));
                        this.error = Some(String::new());
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for ConvertDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let done = self.error.as_deref() == Some("");
        // As IIS holds it (the same folder on the server).
        let iis = self.iis_path.trim_end_matches(['\\', '/']).to_string();
        let current = format!("{iis}\\{CURRENT}");
        let data: Vec<&str> = self.folders.iter().filter(|(_, d)| *d).map(|(n, _)| n.as_str()).collect();
        let line = |icon: IconName, text: String| {
            h_flex()
                .gap_2()
                .items_start()
                .child(Icon::new(icon).small().text_color(theme.muted_foreground).mt(px(2.)))
                .child(div().flex_1().min_w_0().text_sm().child(text))
        };
        let mut body = v_flex()
            .gap_3()
            .child(div().text_sm().text_color(theme.muted_foreground).child(format!("{} · {iis}", self.label)))
            .child(div().text_sm().child(
                "Each deploy builds the next version beside the live one while the site keeps serving, then switches to it with a pool recycle (about half a second: requests wait, none fail). Rolling back is switching back.",
            ));

        // What changes.
        body = body.child(
            v_flex()
                .gap_2()
                .p_3()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("What changes"))
                .child(line(
                    IconName::Network,
                    format!("IIS serves {current} instead of {iis}. The folder keeps its name; nothing is renamed or moved."),
                ))
                .child(line(
                    IconName::Folder,
                    "The first release is made of hard links to today's files: instant, no extra disk space. Configuration files are copied, so each release has its own.".into(),
                ))
                .child(line(
                    IconName::FileText,
                    format!("Settings are then edited in the live release ({}\\appsettings.json and so on). The files left in the folder itself are no longer served.", CURRENT),
                ))
                .when(!self.skips.is_empty(), |el| {
                    el.child(line(
                        IconName::Globe,
                        format!(
                            "Left as they are: {} (other applications; IIS serves them by their own paths).",
                            self.skips.iter().map(|s| format!("{}\\", s.rel)).collect::<Vec<_>>().join(", ")
                        ),
                    ))
                }),
        );

        // Data folders.
        let mut list = v_flex();
        for (i, (name, on)) in self.folders.iter().enumerate() {
            let n = name.clone();
            list = list.child(
                h_flex()
                    .px_3()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .when(i > 0, |el| el.border_t_1().border_color(theme.border))
                    .child(Icon::new(IconName::Folder).small().text_color(theme.muted_foreground))
                    .child(div().flex_1().min_w_0().text_sm().child(format!("{name}\\")))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(if *on {
                        "stays real, shared by every release"
                    } else {
                        "part of each release"
                    }))
                    .child(Switch::new(("rel-data", i)).checked(*on).small().on_click(cx.listener(move |this, v: &bool, _, cx| {
                        if let Some(f) = this.folders.iter_mut().find(|(x, _)| *x == n) {
                            f.1 = *v;
                        }
                        cx.notify();
                    }))),
            );
        }
        body = body.child(
            v_flex()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .overflow_hidden()
                .child(
                    v_flex()
                        .px_3()
                        .py_1p5()
                        .bg(theme.muted.opacity(0.5))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Folders the application writes to"))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            "These stay real folders at the same path (log watchers and security tools keep working); every release links to them. Turn on any folder the app writes into: uploads, App_Data, caches.",
                        )),
                )
                .child(if self.folders.is_empty() {
                    div().px_3().py_2().text_xs().text_color(theme.muted_foreground).child("No folders inside.").into_any_element()
                } else {
                    list.into_any_element()
                }),
        );
        if data.is_empty() && !self.folders.is_empty() {
            body = body.child(div().text_xs().text_color(theme.warning).child(
                "No data folders: anything the app writes (logs, uploads) would stay with the release it was written in.",
            ));
        }

        let reason = if self.demo {
            Some("Demo data: converting would write into the test folders, so it is off here.")
        } else if !self.elevated {
            Some("Changing IIS needs administrator rights: restart Sightframe as administrator.")
        } else if self.blocked {
            Some("An earlier deploy of this application did not finish: finish it or roll it back first.")
        } else {
            None
        };
        match self.error.as_deref() {
            Some("") => {
                body = body.child(div().text_sm().text_color(theme.success).child(format!(
                    "Done: IIS now serves {current}. Deploys of this application build and switch releases from now on."
                )))
            }
            Some(e) => body = body.child(div().text_sm().text_color(theme.danger).child(e.to_string())),
            None => {}
        }
        body.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().text_xs().text_color(theme.warning).children(reason))
                .child(Button::new("rel-close").label(if done { "Close" } else { "Cancel" }).small().on_click(|_, window, cx| window.close_dialog(cx)))
                .when(!done, |el| {
                    el.child(
                        Button::new("rel-go")
                            .label(if self.running { "Converting…" } else { "Use release folders" })
                            .small()
                            .primary()
                            .disabled(reason.is_some() || self.running)
                            .on_click(cx.listener(|this, _, _, cx| this.convert(cx))),
                    )
                }),
        )
    }
}

impl Workspace {
    /// Preview and switch an application to release folders.
    pub(crate) fn iis_use_releases(&mut self, app_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.iis_view_mut() else { return };
        let Some(server) = v.server.clone() else { return };
        let Some((ai, app)) = server.apps.iter().enumerate().find(|(_, a)| a.appcmd_id() == app_id) else { return };
        let Some(files) = v.files.get(ai).cloned() else { return };
        let skips = crate::deploy_ui::nested_skips(v, &server, ai);
        let skipped: Vec<String> = skips.iter().map(|s| s.rel.to_lowercase()).collect();
        let suggested: Vec<String> = release::suggest_data(&files.folder).iter().map(|s| s.to_lowercase()).collect();
        let folders = files
            .subfolders
            .iter()
            .map(|f| f.name.clone())
            .filter(|n| !n.starts_with('.') && !n.eq_ignore_ascii_case(CURRENT) && !skipped.contains(&n.to_lowercase()))
            .map(|n| {
                let l = n.to_lowercase();
                let on = suggested.contains(&l) || l.contains("log");
                (n, on)
            })
            .collect();
        let label = crate::iis_sites::address(server.site(&app.site), &app.path).unwrap_or_else(|| app.display_name());
        let blocked = crate::deploy_ui::deploys_root()
            .map(|r| np_deploy::run::unfinished(&r.join(crate::deploy_ui::folder_name(&label))))
            .unwrap_or_default()
            .iter()
            .any(|d| d.journal.target == files.folder);
        let ws = cx.entity().downgrade();
        let dialog = cx.new(|_| ConvertDialog {
            ws,
            app_id: app_id.clone(),
            label,
            site: files.folder.clone(),
            iis_path: app.physical_path.clone(),
            source: v.source.clone(),
            demo: v.source.is_demo(),
            elevated: v.elevated,
            server: server.clone(),
            folders,
            skips,
            blocked,
            running: false,
            error: None,
        });
        window.open_dialog(cx, move |d, _, _| d.title("Deploy by release folders").w(px(680.)).child(dialog.clone()));
    }
}

/// Seconds between pointing IIS back at the folder and removing `current`.
const GRACE_S: u64 = 10;

/// The worker's current step and, when done, its result.
type Progress = std::sync::Arc<std::sync::Mutex<(String, Option<Result<String, String>>)>>;

/// Going back from release folders to the plain folder.
pub struct RevertDialog {
    ws: WeakEntity<Workspace>,
    app_id: String,
    label: String,
    /// The site's own folder on this machine.
    site: PathBuf,
    /// IIS's folder for it after going back (`D:\sites\prod\Api`).
    iis_path: String,
    source: Source,
    server: Server,
    live: String,
    releases: usize,
    data: Vec<String>,
    demo: bool,
    elevated: bool,
    switching: bool,
    running: Option<String>,
    result: Option<Result<String, String>>,
}

impl RevertDialog {
    fn go(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() || self.demo || !self.elevated || self.switching {
            return;
        }
        self.running = Some("Putting the live release's files into the folder (the site keeps serving)".into());
        self.result = None;
        cx.notify();
        let (site, iis_path, source, mut server) = (self.site.clone(), self.iis_path.clone(), self.source.clone(), self.server.clone());
        let change = Change::PhysicalPath { app: self.app_id.clone(), path: iis_path.clone() };
        // (current step, result) shared with the worker thread.
        let shared: Progress = Default::default();
        let worker = shared.clone();
        std::thread::spawn(move || {
            let step = |t: &str| {
                if let Ok(mut s) = worker.lock() {
                    s.0 = t.to_string();
                }
            };
            let result = (|| {
                let r = release::Releases::of(&site.join(CURRENT)).ok_or("The release folders cannot be read")?;
                let n = r.copy_live_back(&std::sync::atomic::AtomicBool::new(false), |_, _| {})?;
                step("Pointing IIS back at the folder (the app restarts once)");
                if let Err((_, e)) = np_iis_manager::run::apply(&source, &mut server, &[change]) {
                    return Err(format!(
                        "IIS could not be pointed back: {}. Nothing else changed: the site still serves the live release (the files put into the folder are the same ones).",
                        crate::deploy_ui::clause(&e, true)
                    ));
                }
                // IIS takes the new folder a moment later, and requests
                // already running finish on the old one: removing `current`
                // at once answered them with 500.19 (path not found). A grace
                // period first (files written in it are still carried over).
                for left in (1..=GRACE_S).rev() {
                    step(&format!("Letting IIS finish with the release folder ({left} s)"));
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                step("Removing current and the release folders");
                release::finish_going_back(&site).map_err(|e| {
                    format!("IIS serves {iis_path} again, but removing the release folders failed: {}. Choose this again to finish.", crate::deploy_ui::clause(&e, true))
                })?;
                let moved = match n {
                    0 => "its files were already in place".to_string(),
                    1 => "1 file put back".to_string(),
                    n => format!("{n} files put back"),
                };
                Ok(format!("Done: IIS serves {iis_path} again ({moved}). Deploys replace files in place from now on."))
            })();
            if let Ok(mut s) = worker.lock() {
                s.1 = Some(result);
            }
        });
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            let (step, result) = shared.lock().map(|s| (s.0.clone(), s.1.clone())).unwrap_or_default();
            let finished = result.is_some();
            let alive = this
                .update(cx, |this, cx| {
                    match result {
                        Some(r) => {
                            this.running = None;
                            this.result = Some(r);
                            let _ = this.ws.update(cx, |ws, cx| ws.iis_reload(cx));
                        }
                        None if !step.is_empty() => this.running = Some(step),
                        None => {}
                    }
                    cx.notify();
                })
                .is_ok();
            if finished || !alive {
                break;
            }
        })
        .detach();
    }
}

impl Render for RevertDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let done = matches!(self.result, Some(Ok(_)));
        let line = |icon: IconName, text: String| {
            h_flex()
                .gap_2()
                .items_start()
                .child(Icon::new(icon).small().text_color(theme.muted_foreground).mt(px(2.)))
                .child(div().flex_1().min_w_0().text_sm().child(text))
        };
        let reason = if self.demo {
            Some("Demo data: this would write into the test folders, so it is off here.")
        } else if !self.elevated {
            Some("Changing IIS needs administrator rights: restart Sightframe as administrator.")
        } else if self.switching {
            Some("The last switch was not confirmed: recycle the pool or switch back first (the banner on the IIS tab).")
        } else {
            None
        };
        let mut body = v_flex()
            .gap_3()
            .child(div().text_sm().text_color(theme.muted_foreground).child(format!("{} · {}", self.label, self.iis_path)))
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("What happens"))
                    .child(line(
                        IconName::Folder,
                        format!(
                            "1. The live release ({}) is put into {} itself while the site keeps serving: hard links, instant. Settings edited in the live release come along.",
                            self.live, self.iis_path
                        ),
                    ))
                    .child(line(
                        IconName::Network,
                        format!("2. IIS serves {} again. The app restarts once, as after a web.config change.", self.iis_path),
                    ))
                    .child(line(
                        IconName::Close,
                        match self.releases {
                            1 => format!("3. Files the app wrote meanwhile are carried over, then {CURRENT} and the release folder are removed."),
                            n => format!("3. Files the app wrote meanwhile are carried over, then {CURRENT} and the {n} releases are removed."),
                        },
                    ))
                    .when(!self.data.is_empty(), |el| {
                        el.child(line(
                            IconName::FolderOpen,
                            format!("{} stayed real folders all along: nothing moves.", self.data.iter().map(|d| format!("{d}\\")).collect::<Vec<_>>().join(", ")),
                        ))
                    })
                    .child(div().text_xs().text_color(theme.muted_foreground).child(
                        "Rolling back to an older release is no longer possible afterwards; deploys replace files in place, with backups.",
                    )),
            );
        if let Some(step) = &self.running {
            body = body.child(div().text_sm().child(format!("{step}…")));
        }
        match &self.result {
            Some(Ok(m)) => body = body.child(div().text_sm().text_color(theme.success).child(m.clone())),
            Some(Err(e)) => body = body.child(div().text_sm().text_color(theme.danger).child(e.clone())),
            None => {}
        }
        body.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().text_xs().text_color(theme.warning).children(reason))
                .child(Button::new("rev-close").label(if done { "Close" } else { "Cancel" }).small().on_click(|_, window, cx| window.close_dialog(cx)))
                .when(!done, |el| {
                    el.child(
                        Button::new("rev-go")
                            .label(if self.running.is_some() { "Working…" } else { "Stop using release folders" })
                            .small()
                            .primary()
                            .disabled(reason.is_some() || self.running.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.go(cx))),
                    )
                }),
        )
    }
}

impl Workspace {
    /// Preview and go back from release folders to the plain folder.
    pub(crate) fn iis_stop_releases(&mut self, app_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.iis_view_mut() else { return };
        let Some(server) = v.server.clone() else { return };
        let Some((ai, app)) = server.apps.iter().enumerate().find(|(_, a)| a.appcmd_id() == app_id) else { return };
        let Some(info) = v.files.get(ai).and_then(|f| f.releases.clone()) else { return };
        let data = release::Releases::of(&info.site.join(CURRENT)).map(|r| r.manifest.data).unwrap_or_default();
        // IIS's own spelling of the folder, without `\current`.
        let p = app.physical_path.trim_end_matches(['\\', '/']);
        let iis_path = match p.len().checked_sub(CURRENT.len() + 1) {
            Some(cut) if p[cut + 1..].eq_ignore_ascii_case(CURRENT) => p[..cut].to_string(),
            _ => p.to_string(),
        };
        let label = crate::iis_sites::address(server.site(&app.site), &app.path).unwrap_or_else(|| app.display_name());
        let ws = cx.entity().downgrade();
        let dialog = cx.new(|_| RevertDialog {
            ws,
            app_id: app_id.clone(),
            label,
            site: info.site.clone(),
            iis_path,
            source: v.source.clone(),
            server: server.clone(),
            live: info.current.clone(),
            releases: info.count,
            data,
            demo: v.source.is_demo(),
            elevated: v.elevated,
            switching: info.switching,
            running: None,
            result: None,
        });
        window.open_dialog(cx, move |d, _, _| d.title("Stop using release folders").w(px(640.)).child(dialog.clone()));
    }
}
