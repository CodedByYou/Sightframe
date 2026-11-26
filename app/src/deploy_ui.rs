//! Deploying a new version of an IIS application: pick the published
//! folder, see the plan (`np_deploy::plan`) before anything is touched.
//!
//! The plan says what is copied, which configuration files the server keeps
//! (and which settings the package adds to them), which folders belong to
//! other applications and are left alone, and where placeholders were left.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_deploy::release::Releases;
use np_deploy::run::Deploy;
use np_deploy::{Plan, Rules, Skip};

use crate::workspace::Workspace;

pub struct DeployDialog {
    ws: WeakEntity<Workspace>,
    /// `Api/v1`, for the title line.
    app: String,
    target: PathBuf,
    skips: Vec<Skip>,
    /// Other applications' folders to deploy anyway.
    include: Vec<String>,
    /// Settings files to take from the package although they would be kept.
    take: Vec<String>,
    package: Entity<InputState>,
    /// A zip chosen as the package and the folder it was unpacked into
    /// (next to the site): the plan reads it, the deploy swaps from it.
    unpacked: Option<(PathBuf, PathBuf)>,
    /// Unpacking a zip since, for the progress line.
    unpacking: Option<std::time::Instant>,
    unpack_cancel: Arc<AtomicBool>,
    plan: Option<Result<Plan, String>>,
    planning: bool,
    show_files: bool,
    /// Demo data: the folders are test fixtures, never written.
    demo: bool,
    /// Show app_offline.htm although no program file changes.
    page_anyway: bool,
    /// A deploy (or rollback) running or done in this dialog.
    run: Option<Arc<Mutex<RunState>>>,
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
    _run_task: Task<()>,
    _sub: Subscription,
    /// An earlier deploy of this folder did not finish: no new one until it
    /// is finished or rolled back (rolling it back later would undo this one).
    blocked: bool,
    /// The site deploys by release folders (`target` is `Site\current`).
    release: Option<ReleaseMode>,
}

/// Where a deploy stands, shared with its worker thread.
#[derive(Default)]
pub struct RunState {
    pub step: String,
    pub done: usize,
    pub total: usize,
    /// `Ok(summary)` / `Err(what went wrong, and what was done about it)`.
    pub finished: Option<Result<String, String>>,
    /// The deploy's folder (backup and journal), once made.
    pub dir: Option<PathBuf>,
    /// Where the replaced files were kept (next to the site, or `dir`).
    pub backup: Option<PathBuf>,
    pub rolled_back: bool,
}

/// What visitors see while the application is offline.
const OFFLINE_PAGE: &str = "<!doctype html><meta charset=\"utf-8\"><title>Updating</title><body style=\"font-family:sans-serif;margin:4em\"><h1>Updating</h1><p>A new version is being installed. Please try again in a minute.</p></body>";

/// Where deploys keep their backups and journals: the app's data folder
/// (never the web root, where IIS would serve them).
pub(crate) fn deploys_root() -> Option<PathBuf> {
    Some(np_core::app_dir(np_core::AppDir::Data)?.join("deploys"))
}

pub(crate) fn folder_name(label: &str) -> String {
    label.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect()
}

/// The whole deploy, on a worker thread: back up, offline, wait, copy,
/// online; rolled back automatically when a step after going offline fails.
#[allow(clippy::too_many_arguments)]
fn run_deploy(
    plan: Plan,
    label: String,
    package: PathBuf,
    target: PathBuf,
    root: PathBuf,
    offline: bool,
    st: Arc<Mutex<RunState>>,
    cancel: Arc<AtomicBool>,
) {
    let set = |f: &dyn Fn(&mut RunState)| {
        if let Ok(mut s) = st.lock() {
            f(&mut s)
        }
    };
    let progress = |done: usize, total: usize| {
        set(&|s| {
            s.done = done;
            s.total = total;
        })
    };
    let finish = |r: Result<String, String>| set(&|s| s.finished = Some(r.clone()));
    let step = |text: &str| {
        set(&|s| {
            s.step = text.to_string();
            s.done = 0;
            s.total = 0;
        })
    };
    step("Backing up the files that will be replaced");
    let mut d = match Deploy::start(&plan, &label, &package, &target, &root) {
        Ok(d) => d,
        Err(e) => return finish(Err(format!("{}. Nothing on the site was changed.", clause(&e, false)))),
    };
    let dir = d.dir.clone();
    let backup = d.journal.backup.clone();
    set(&|s| {
        s.dir = Some(dir.clone());
        s.backup = backup.clone();
    });
    // The slow part while the site is still up: copy the new files next to it.
    step("Preparing the new files next to the site (still online)");
    if let Err(e) = d.prepare(&cancel, progress) {
        let _ = d.rollback();
        return finish(Err(format!("{}. Nothing on the site was changed.", clause(&e, false))));
    }
    // New files the running version does not use go in while it is online.
    if offline {
        step("Adding the new files (still online)");
        if let Err(e) = d.copy_new_files(&cancel, progress) {
            let back = d.rollback().map_or_else(|r| format!(" Rolling back failed too: {r}"), |_| " Rolled back.".into());
            return finish(Err(format!("{}.{back}", clause(&e, false))));
        }
    }
    let mut down_since = None;
    if offline {
        step("Taking the application offline (app_offline.htm)");
        if let Err(e) = d.take_offline(OFFLINE_PAGE) {
            let _ = d.rollback();
            return finish(Err(e));
        }
        down_since = Some(std::time::Instant::now());
        step("Waiting for the application to let its files go");
        if let Err(e) = d.wait_unlocked(Duration::from_secs(60), &cancel) {
            let back = d.rollback().map_or_else(|r| format!(" Bringing it back failed: {r}"), |_| " It is back online.".into());
            return finish(Err(format!("{e}{back}")));
        }
    }
    step("Swapping in the new files");
    if let Err(e) = d.copy(&cancel, progress) {
        let back = d
            .rollback()
            .map_or_else(|r| format!(" Rolling back failed too: {r}"), |_| " Rolled back: the previous version is back online.".into());
        set(&|s| s.rolled_back = true);
        return finish(Err(format!("{}.{back}", clause(&e, false))));
    }
    step("Bringing the application back");
    let n = d.journal.files.len();
    match d.bring_online() {
        Ok(()) => finish(Ok({
            // A zip unpacked in the temp folder (next to the site it was the
            // preparation folder, removed with it).
            np_deploy::unpack::remove_unpacked(&package);
            match down_since {
            Some(t) => format!("Deployed {n} files. Offline for {:.1} s.", t.elapsed().as_secs_f64()),
            None => format!("Deployed {n} files with no downtime (no program files changed)."),
            }
        })),
        Err(e) => finish(Err(format!("Copied, but {e}: remove app_offline.htm from {} by hand.", target.display()))),
    }
}

/// Point `current` at `id` and recycle the pool; when the recycle fails,
/// point it straight back (else the next recycle, at idle timeout or on
/// schedule, would switch versions unannounced).
fn switch_and_recycle(r: &mut Releases, id: &str, mode: &ReleaseMode) -> Result<(), String> {
    r.switch(id)?;
    if let Err(e) = np_iis_manager::run::run_action(&mode.source, np_iis_manager::Action::RecyclePool, &mode.pool) {
        let back = r.switch_back().err().map(|b| format!(" Switching back failed too: {b}")).unwrap_or_default();
        return Err(format!("Recycling {} failed: {}. Switched back: the previous release is still live.{back}", mode.pool, clause(&e, true)));
    }
    r.confirm()
}

/// A deploy by release folders, on a worker thread: build beside the live
/// release (online), carry over what the app wrote meanwhile, switch and
/// recycle.
fn run_release(plan: Plan, package: PathBuf, target: PathBuf, mode: ReleaseMode, st: Arc<Mutex<RunState>>, cancel: Arc<AtomicBool>) {
    let set = |f: &dyn Fn(&mut RunState)| {
        if let Ok(mut s) = st.lock() {
            f(&mut s)
        }
    };
    let step = |text: &str| {
        set(&|s| {
            s.step = text.to_string();
            s.done = 0;
            s.total = 0;
        })
    };
    let finish = |r: Result<String, String>| set(&|s| s.finished = Some(r.clone()));
    let Some(mut r) = Releases::of(&target) else {
        return finish(Err("The release folders cannot be read.".into()));
    };
    step("Building the new release beside the live one (still online)");
    let id = match r.build(&plan, &package, &cancel, |done, total| {
        set(&|s| {
            s.done = done;
            s.total = total;
        })
    }) {
        Ok(id) => id,
        Err(e) => return finish(Err(format!("{}. The live release was not touched.", clause(&e, false)))),
    };
    step("Carrying over files the application wrote meanwhile");
    if let Err(e) = r.catch_up(&id) {
        return finish(Err(format!("{}. The live release was not touched.", clause(&e, false))));
    }
    step(&format!("Switching and recycling {}", mode.pool));
    let t = std::time::Instant::now();
    if let Err(e) = switch_and_recycle(&mut r, &id, &mode) {
        return finish(Err(e));
    }
    let took = t.elapsed().as_secs_f64();
    // Uploads etc. of the zip folder are moved into the release; keep 5.
    np_deploy::unpack::remove_unpacked(&package);
    let _ = r.prune(5);
    finish(Ok(format!(
        "Live on release {id} (switched in {took:.1} s). The previous one, {}, is kept: Roll back switches to it.",
        r.manifest.previous.clone().unwrap_or_default()
    )));
}

impl DeployDialog {
    fn new(ws: WeakEntity<Workspace>, app: String, target: PathBuf, skips: Vec<Skip>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let package = cx.new(|cx| InputState::new(window, cx).placeholder(r"The published folder or zip, e.g. C:\builds\Api\publish"));
        let sub = cx.subscribe_in(&package, window, |this: &mut Self, _, e: &InputEvent, _, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                this.check(cx);
            }
        });
        DeployDialog {
            ws,
            app,
            target,
            skips,
            include: Vec::new(),
            take: Vec::new(),
            package,
            unpacked: None,
            unpacking: None,
            unpack_cancel: Arc::new(AtomicBool::new(false)),
            plan: None,
            planning: false,
            show_files: false,
            demo: false,
            page_anyway: false,
            run: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _task: Task::ready(()),
            _run_task: Task::ready(()),
            _sub: sub,
            blocked: false,
            release: None,
        }
    }

    /// Take `rel` from the package (or keep the server's again), and re-plan.
    fn toggle_take(&mut self, rel: &str, cx: &mut Context<Self>) {
        if let Some(at) = self.take.iter().position(|t| t.eq_ignore_ascii_case(rel)) {
            self.take.remove(at);
        } else {
            self.take.push(rel.to_string());
        }
        self.check(cx);
    }

    /// Is an earlier deploy of this folder unfinished? (A few small files.)
    fn refresh_blocked(&mut self) {
        self.blocked = deploys_root()
            .map(|r| np_deploy::run::unfinished(&r.join(folder_name(&self.app))))
            .unwrap_or_default()
            .iter()
            .any(|d| d.journal.target == self.target);
    }

    /// The folder the plan reads: the one typed, or a zip's unpacked folder.
    fn package_dir(&self, cx: &App) -> PathBuf {
        let typed = PathBuf::from(self.package.read(cx).value().trim().to_string());
        match &self.unpacked {
            Some((zip, dir)) if *zip == typed => dir.clone(),
            _ => typed,
        }
    }

    /// Unpacked files nobody will deploy any more.
    fn drop_unpacked(&mut self) {
        if let Some((_, dir)) = self.unpacked.take() {
            np_deploy::unpack::remove_unpacked(&dir);
        }
    }

    /// Work out the plan (reads both folders; off the UI thread). A zip is
    /// unpacked first, next to the site, while it keeps serving.
    fn check(&mut self, cx: &mut Context<Self>) {
        self.refresh_blocked();
        if self.planning {
            return;
        }
        let package = PathBuf::from(self.package.read(cx).value().trim().to_string());
        if package.as_os_str().is_empty() {
            return;
        }
        if np_deploy::unpack::is_zip(&package) {
            return self.check_zip(package, cx);
        }
        if !package.is_dir() {
            self.plan = Some(Err(format!("Folder not found: {}", package.display())));
            cx.notify();
            return;
        }
        if package == self.target {
            self.plan = Some(Err("That is the site's own folder: pick the published package.".into()));
            cx.notify();
            return;
        }
        self.planning = true;
        let (target, skips, include) = (self.target.clone(), self.skips.clone(), self.include.clone());
        let rules = Rules { take: self.take.clone(), ..Rules::default() };
        cx.notify();
        self._task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    np_deploy::plan(&package, &target, &skips, &include, &rules).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.planning = false;
                this.plan = Some(result);
                cx.notify();
            });
        });
    }

    /// Unpack `zip` (unless done already and still there), then plan from it.
    fn check_zip(&mut self, zip: PathBuf, cx: &mut Context<Self>) {
        if !zip.is_file() {
            self.plan = Some(Err(format!("File not found: {}", zip.display())));
            cx.notify();
            return;
        }
        let ready = self.unpacked.as_ref().filter(|(z, d)| *z == zip && d.is_dir()).map(|(_, d)| d.clone());
        if ready.is_none() {
            self.drop_unpacked();
        }
        self.planning = true;
        self.unpacking = ready.is_none().then(std::time::Instant::now);
        self.unpack_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.unpack_cancel.clone();
        let (target, skips, include, demo) = (self.target.clone(), self.skips.clone(), self.include.clone(), self.demo);
        let rules = Rules { take: self.take.clone(), ..Rules::default() };
        // Folders still in use by an unfinished deploy of this application.
        let keep: Vec<PathBuf> = deploys_root()
            .map(|r| np_deploy::run::unfinished(&r.join(folder_name(&self.app))))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|d| d.journal.staged)
            .collect();
        // Close the dialog mid-way: the timer below notices and cleans up.
        self._task = cx.spawn(async move |this, cx| {
            let zip2 = zip.clone();
            let result = cx
                .background_spawn(async move {
                    let dir = match ready {
                        Some(d) => d,
                        None => {
                            // Demo folders are test fixtures: never write next to them.
                            let dir = np_deploy::unpack::unpack_dir(&target, !demo, &keep)?;
                            if let Err(e) = np_deploy::unpack::unpack_zip(&zip2, &dir, &target, &cancel) {
                                np_deploy::unpack::remove_unpacked(&dir);
                                return Err(e);
                            }
                            dir
                        }
                    };
                    let plan = np_deploy::plan(&dir, &target, &skips, &include, &rules).map_err(|e| e.to_string());
                    Ok((dir, plan))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.planning = false;
                this.unpacking = None;
                match result {
                    Ok((dir, plan)) => {
                        this.unpacked = Some((zip, dir));
                        this.plan = Some(plan);
                    }
                    Err(e) => this.plan = Some(Err(e)),
                }
                cx.notify();
            });
        });
        // Redraw the unpacking line each second.
        if self.unpacking.is_some() {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                match this.update(cx, |this, cx| {
                    cx.notify();
                    this.unpacking.is_some()
                }) {
                    Ok(true) => {}
                    _ => break,
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn browse(&mut self, zip: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: zip,
            directories: !zip,
            multiple: false,
            prompt: Some(if zip { "Deploy this zip" } else { "Deploy this folder" }.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let _ = this.update_in(cx, |this, window, cx| {
                this.package.update(cx, |s, cx| s.set_value(p.display().to_string(), window, cx));
                this.check(cx);
            });
        })
        .detach();
    }

    /// Start the deploy (the plan shown) on a worker thread.
    fn deploy(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(plan)) = &self.plan else { return };
        if self.demo || plan.is_empty() || self.run.is_some() {
            return;
        }
        let Some(root) = deploys_root().map(|r| r.join(folder_name(&self.app))) else {
            self.plan = Some(Err("No data folder for the backups.".into()));
            cx.notify();
            return;
        };
        let st = Arc::new(Mutex::new(RunState::default()));
        if let Some(mode) = self.release.clone() {
            if !mode.elevated {
                return;
            }
            let (plan, target, package) = (plan.clone(), self.target.clone(), self.package_dir(cx));
            let (worker_st, cancel) = (st.clone(), self.cancel.clone());
            std::thread::Builder::new()
                .name("release".into())
                .spawn(move || run_release(plan, package, target, mode, worker_st, cancel))
                .ok();
            self.watch(st, cx);
            return;
        }
        let offline = !plan.programs().is_empty() || self.page_anyway;
        let (plan, label, target) = (plan.clone(), self.app.clone(), self.target.clone());
        let package = self.package_dir(cx);
        let (worker_st, cancel) = (st.clone(), self.cancel.clone());
        std::thread::Builder::new()
            .name("deploy".into())
            .spawn(move || run_deploy(plan, label, package, target, root, offline, worker_st, cancel))
            .ok();
        self.watch(st, cx);
    }

    /// Redraw while the worker runs.
    fn watch(&mut self, st: Arc<Mutex<RunState>>, cx: &mut Context<Self>) {
        self.run = Some(st.clone());
        self._run_task = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let done = st.lock().map(|s| s.finished.is_some()).unwrap_or(true);
            if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                let _ = this.update(cx, |_, cx| cx.notify());
                break;
            }
        });
        cx.notify();
    }

    /// Undo a finished deploy from its backup.
    fn roll_back(&mut self, cx: &mut Context<Self>) {
        if let Some(mode) = self.release.clone() {
            let target = self.target.clone();
            let st = Arc::new(Mutex::new(RunState { step: "Switching back".into(), ..Default::default() }));
            let worker = st.clone();
            std::thread::spawn(move || {
                let r = (|| {
                    let mut r = Releases::of(&target).ok_or("The release folders cannot be read")?;
                    let prev = r.manifest.previous.clone().ok_or("No previous release to go back to")?;
                    switch_and_recycle(&mut r, &prev, &mode)?;
                    Ok::<_, String>(format!("Back on release {prev}."))
                })();
                if let Ok(mut s) = worker.lock() {
                    s.rolled_back = r.is_ok();
                    s.finished = Some(r);
                }
            });
            self.watch(st, cx);
            return;
        }
        let Some(dir) = self.run.as_ref().and_then(|r| r.lock().ok()?.dir.clone()) else { return };
        let st = Arc::new(Mutex::new(RunState { step: "Rolling back".into(), dir: Some(dir.clone()), ..Default::default() }));
        let worker = st.clone();
        std::thread::spawn(move || {
            let r = Deploy::open(&dir).and_then(|mut d| d.rollback());
            if let Ok(mut s) = worker.lock() {
                s.rolled_back = r.is_ok();
                s.finished = Some(r.map(|_| "Rolled back: the previous version is back online.".to_string()));
            }
        });
        self.watch(st, cx);
    }

    /// Server file next to the package's, in a Compare tab.
    fn compare(&mut self, rel: String, window: &mut Window, cx: &mut Context<Self>) {
        let package = self.package_dir(cx);
        let server = std::fs::read_to_string(self.target.join(&rel)).unwrap_or_default();
        let ours = std::fs::read_to_string(package.join(&rel)).unwrap_or_default();
        let kind = np_core::detect_kind(Some(std::path::Path::new(&rel)), &server);
        window.close_dialog(cx);
        let _ = self.ws.update(cx, |ws, cx| {
            ws.open_compare_as(
                crate::compare::Side { title: format!("{rel} on the server (kept)"), doc: None, text: server },
                crate::compare::Side { title: format!("{rel} in the package"), doc: None, text: ours },
                Some((rel.clone(), kind)),
                window,
                cx,
            )
        });
    }
}

impl Drop for DeployDialog {
    /// Closed: stop unpacking, and remove unpacked files no deploy is using.
    fn drop(&mut self) {
        self.unpack_cancel.store(true, Ordering::Relaxed);
        if self.run.is_none() {
            self.drop_unpacked();
        }
        // The plan, the main DLL read for settings names: give the pages back
        // (the dialog drops on the UI thread, where they were freed).
        crate::platform_memory::release_free_memory();
    }
}

impl Render for DeployDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut body = v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("{} · {}", self.app, self.target.display())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.package).small()))
                    .child(Button::new("dep-browse").label("Folder…").small().on_click(cx.listener(|this, _, window, cx| this.browse(false, window, cx))))
                    .child(Button::new("dep-zip").label("Zip…").small().on_click(cx.listener(|this, _, window, cx| this.browse(true, window, cx))))
                    .child(
                        Button::new("dep-check")
                            .label(if self.unpacking.is_some() { "Unpacking…" } else if self.planning { "Reading…" } else { "Check" })
                            .small()
                            .disabled(self.planning)
                            .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                    ),
            );

        if let Some(since) = self.unpacking {
            let zip = PathBuf::from(self.package.read(cx).value().trim().to_string());
            let mb = std::fs::metadata(&zip).map(|m| size(m.len())).unwrap_or_default();
            body = body.child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_xs().text_color(theme.muted_foreground).child(format!(
                        "Unpacking the zip ({mb}) next to the site, which keeps serving. {} s. The deploy then swaps from there: nothing is copied twice.",
                        since.elapsed().as_secs()
                    )))
                    .child(Button::new("dep-unpack-stop").label("Stop").small().on_click(cx.listener(|this, _, _, cx| {
                        this.unpack_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        cx.notify();
                    }))),
            );
        }
        match &self.plan {
            None => {
                body = body.child(div().text_xs().text_color(theme.muted_foreground).child(
                    "Nothing is changed by looking: the plan below shows what a deploy would copy, which configuration files the server keeps, and which folders are other applications'.",
                ));
            }
            Some(Err(e)) => body = body.child(div().text_sm().text_color(theme.danger).child(e.clone())),
            Some(Ok(plan)) => {
                let copies = plan.new_files.len() + plan.changed.len();
                let summary = if plan.is_empty() {
                    "Nothing to copy: the server already has these files.".to_string()
                } else {
                    format!(
                        "{copies} file{} to copy ({}): {} changed, {} new. {} unchanged. {} only on the server, left alone (nothing is deleted).",
                        if copies == 1 { "" } else { "s" },
                        size(plan.bytes),
                        plan.changed.len(),
                        plan.new_files.len(),
                        plan.unchanged,
                        plan.server_only
                    )
                };
                body = body.child(div().text_sm().child(summary));
                // A zip that could not be unpacked next to the site (no rights
                // to write there): it still deploys, by copying.
                if let Some((_, dir)) = &self.unpacked
                    && dir.parent() != self.target.parent()
                    && !self.demo
                {
                    body = body.child(div().text_xs().text_color(theme.warning).child(format!(
                        "Unpacked in the temp folder ({}): this account cannot write next to the site, so the files are copied in rather than renamed (slower). Running Sightframe as administrator avoids that.",
                        dir.display()
                    )));
                }
                if let (false, Some(mode)) = (plan.is_empty(), &self.release) {
                    body = body.child(
                        v_flex()
                            .gap_0p5()
                            .child(div().text_xs().text_color(theme.success).child(format!(
                                "Release folders: the new version is built beside the live one while the site keeps serving, then {} is recycled to switch (about half a second: requests wait, none fail).",
                                mode.pool
                            )))
                            .when(!mode.shares.is_empty(), |el| {
                                el.child(div().text_xs().text_color(theme.warning).child(format!(
                                    "Recycling {} also restarts {}.",
                                    mode.pool,
                                    mode.shares.join(", ")
                                )))
                            }),
                    );
                } else if !plan.is_empty() {
                    let programs = plan.programs();
                    body = body.child(if programs.is_empty() {
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(div().flex_1().min_w_0().text_xs().text_color(theme.success).child(
                                "No program files change: the site stays up, each file is swapped in one step.",
                            ))
                            .child(
                                gpui_kit::component::switch::Switch::new("dep-page")
                                    .checked(self.page_anyway)
                                    .small()
                                    .label("Show the Updating page anyway")
                                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                                        this.page_anyway = *on;
                                        cx.notify();
                                    })),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} program file{} change ({}), so the application stops briefly: the new files are prepared next to the site first, and it is offline only while they are swapped in.",
                                programs.len(),
                                if programs.len() == 1 { "" } else { "s" },
                                programs.iter().take(3).copied().collect::<Vec<_>>().join(", ")
                            ))
                            .into_any_element()
                    });
                }

                if plan.logs_skipped > 0 {
                    body = body.child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                        "{} log file{} in the package skipped: the server's logs are never written to.",
                        plan.logs_skipped,
                        if plan.logs_skipped == 1 { "" } else { "s" }
                    )));
                }

                // New configuration files: added, not kept (the server has none).
                let added = plan.new_configs();
                if !added.is_empty() {
                    body = body.child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                        "Adds {}.",
                        added.iter().map(|(f, when)| format!("{f} ({when})")).collect::<Vec<_>>().join(", ")
                    )));
                }

                // Kept configuration.
                if !plan.kept.is_empty() || !plan.taken.is_empty() {
                    let mut rows = Vec::new();
                    for (i, k) in plan.kept.iter().enumerate() {
                        let rel = k.rel.clone();
                        let rel2 = k.rel.clone();
                        let (status, color) = if !k.differs {
                            ("Same as the package".to_string(), theme.success)
                        } else if k.new_keys.is_empty() {
                            ("Differs, no new settings".to_string(), theme.muted_foreground)
                        } else {
                            let n = k.new_keys.len();
                            (format!("{n} new setting{}", if n == 1 { "" } else { "s" }), theme.warning)
                        };
                        let keys = k.new_keys.iter().map(|key| {
                            let ph = k.placeholder_keys.iter().find(|(p, _)| p == key).map(|(_, ph)| ph.clone());
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(chip(setting_label(key), theme.foreground, &theme).font_family(theme.mono_font_family.clone()))
                                .when_some(ph, |el, ph| {
                                    el.child(badge("placeholder", theme.warning)).child(
                                        div().text_size(px(11.)).font_family(theme.mono_font_family.clone()).text_color(theme.muted_foreground).child(ph),
                                    )
                                })
                        });
                        let row = h_flex()
                            .gap_3()
                            .items_start()
                            .child(Icon::new(IconName::FileText).small().text_color(theme.muted_foreground).mt(px(2.)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_center()
                                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(k.rel.clone()))
                                            .child(badge(status, color)),
                                    )
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(capitalize(&k.why)))
                                    .when(!k.new_keys.is_empty(), |el| {
                                        el.child(h_flex().flex_wrap().gap_x_3().gap_y_1().children(keys)).child(
                                            div().text_xs().text_color(theme.muted_foreground).child(
                                                "The server's copy is kept as it is: add these to it if the new version needs them.",
                                            ),
                                        )
                                    })
                                    .children(k.warnings.iter().map(|w| {
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .text_xs()
                                            .text_color(theme.danger)
                                            .child(Icon::new(IconName::TriangleAlert).xsmall())
                                            .child(w.clone())
                                    })),
                            )
                            .child(
                                v_flex()
                                    .gap_1p5()
                                    .items_end()
                                    .when(k.differs, |el| {
                                        el.child(
                                            Button::new(("dep-compare", i))
                                                .label("Compare")
                                                .xsmall()
                                                .outline()
                                                .on_click(cx.listener(move |this, _, window, cx| this.compare(rel.clone(), window, cx))),
                                        )
                                    })
                                    .when(k.differs, |el| {
                                        el.child(
                                            gpui_kit::component::switch::Switch::new(("dep-take", i))
                                                .checked(false)
                                                .xsmall()
                                                .label("Use the package's copy")
                                                .on_click(cx.listener(move |this, _: &bool, _, cx| this.toggle_take(&rel2, cx))),
                                        )
                                    }),
                            );
                        rows.push(row);
                    }
                    // Chosen to come from the package: listed, to undo.
                    for (i, (rel, why)) in plan.taken.iter().enumerate() {
                        let r = rel.clone();
                        rows.push(
                            h_flex()
                                .gap_3()
                                .items_start()
                                .child(Icon::new(IconName::FileText).small().text_color(theme.warning).mt(px(2.)))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(rel.clone()))
                                                .child(badge("Package's copy", theme.warning)),
                                        )
                                        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                                            "Would be kept ({why}). The server's copy is replaced; it stays in the backup."
                                        ))),
                                )
                                .child(
                                    gpui_kit::component::switch::Switch::new(("dep-taken", i))
                                        .checked(true)
                                        .xsmall()
                                        .label("Use the package's copy")
                                        .on_click(cx.listener(move |this, _: &bool, _, cx| this.toggle_take(&r, cx))),
                                ),
                        );
                    }
                    body = body.child(section(
                        "Kept from the server",
                        "Its real settings stay; the package's copies are not used.",
                        rows,
                        &theme,
                    ));
                }

                // Other applications' folders.
                let other: Vec<(String, String, Option<usize>)> = self
                    .skips
                    .iter()
                    .map(|s| {
                        let n = plan.skipped.iter().find(|(k, _)| k.rel == s.rel).map(|(_, n)| *n);
                        (s.rel.clone(), s.what.clone(), n)
                    })
                    .collect();
                if !other.is_empty() {
                    let mut rows = Vec::new();
                    for (i, (rel, what, n)) in other.into_iter().enumerate() {
                        let included = self.include.iter().any(|x| x.eq_ignore_ascii_case(&rel));
                        let r = rel.clone();
                        // `what` is "application /api" or "virtual directory /assets".
                        let (kind, url) = what.rsplit_once(' ').map_or((what.as_str(), ""), |(k, u)| (k, u));
                        let is_app = kind == "application";
                        let detail = match (n, included) {
                            (_, true) => "Deployed together with this one.".to_string(),
                            (Some(n), false) => format!(
                                "Left alone: the package has {n} file{} for it, which are skipped.",
                                if n == 1 { "" } else { "s" }
                            ),
                            (None, false) => "Left alone: not in the package.".to_string(),
                        };
                        rows.push(
                            h_flex()
                                .gap_3()
                                .items_start()
                                .child(
                                    Icon::new(if is_app { IconName::Globe } else { IconName::FolderOpen })
                                        .small()
                                        .text_color(theme.muted_foreground)
                                        .mt(px(2.)),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(format!("{rel}/")))
                                                .child(badge(
                                                    if is_app { "Application" } else { "Virtual directory" },
                                                    if is_app { theme.primary } else { theme.muted_foreground },
                                                ))
                                                .child(div().text_xs().font_family(theme.mono_font_family.clone()).text_color(theme.muted_foreground).child(url.to_string())),
                                        )
                                        .child(div().text_xs().text_color(if included { theme.warning } else { theme.muted_foreground }).child(detail)),
                                )
                                .when(n.is_some() || included, |el| {
                                    el.child(
                                        gpui_kit::component::switch::Switch::new(("dep-include", i))
                                            .checked(included)
                                            .small()
                                            .label("Deploy too")
                                            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                                if let Some(at) = this.include.iter().position(|x| x.eq_ignore_ascii_case(&r)) {
                                                    this.include.remove(at);
                                                } else {
                                                    this.include.push(r.clone());
                                                }
                                                this.check(cx);
                                            })),
                                    )
                                }),
                        );
                    }
                    body = body.child(section(
                        "Other applications in this folder",
                        "IIS runs these separately: their folders are left alone unless you include them.",
                        rows,
                        &theme,
                    ));
                }

                // Placeholders.
                if !plan.placeholders.is_empty() {
                    let mut list = v_flex().gap_0p5();
                    for p in plan.placeholders.iter().take(20) {
                        list = list.child(
                            div()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .child(format!("{}:{}  {}", p.rel, p.line, p.text)),
                        );
                    }
                    body = body.child(
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(4.))
                            .bg(theme.warning.opacity(0.1))
                            .child(div().text_sm().child(
                                "Placeholders left in configuration that will be in use: the app would run with these literal values.",
                            ))
                            .child(list),
                    );
                }

                // The files themselves, folded.
                if copies > 0 {
                    body = body.child(
                        h_flex().child(Button::new("dep-files")
                            .label(if self.show_files { "Hide the files" } else { "Show the files to copy" })
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_files = !this.show_files;
                                cx.notify();
                            }))),
                    );
                    if self.show_files {
                        let mut list = v_flex().gap_0p5();
                        for f in plan.changed.iter().take(300) {
                            list = list.child(div().text_xs().font_family(theme.mono_font_family.clone()).child(format!("changed  {f}")));
                        }
                        for f in plan.new_files.iter().take(300) {
                            list = list.child(div().text_xs().font_family(theme.mono_font_family.clone()).child(format!("new      {f}")));
                        }
                        body = body.child(div().id("dep-file-list").max_h(px(180.)).overflow_y_scroll().child(list));
                    }
                }
            }
        }

        // A deploy running or done: its steps instead of the buttons.
        if let Some(run) = self.run.clone() {
            let s = run.lock().map(|s| (s.step.clone(), s.done, s.total, s.finished.clone(), s.dir.clone(), s.rolled_back, s.backup.clone()));
            let Ok((step, done, total, finished, dir, rolled_back, backup)) = s else { return body };
            let running = finished.is_none();
            return body
                .child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded(px(4.))
                        .bg(theme.muted)
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(match &finished {
                            None if total > 0 => format!("{step}: {done} of {total}"),
                            None => format!("{step}…"),
                            Some(Ok(m)) => m.clone(),
                            Some(Err(_)) => "The deploy did not finish.".into(),
                        }))
                        .when_some(finished.clone().and_then(|r| r.err()), |el, e| el.child(div().text_sm().text_color(theme.danger).child(e)))
                        .when_some(dir.filter(|_| !running), |el, d| {
                            let backup = backup.filter(|b| !b.starts_with(&d));
                            el.child(div().text_xs().text_color(theme.muted_foreground).child(match backup {
                                Some(b) => format!("Backup: {}\nJournal: {}", b.display(), d.display()),
                                None => format!("Backup and journal: {}", d.display()),
                            }))
                        }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .when(running, |el| {
                            el.child(Button::new("dep-stop").label("Stop").small().on_click(cx.listener(|this, _, _, cx| {
                                this.cancel.store(true, Ordering::Relaxed);
                                cx.notify();
                            })))
                        })
                        .when(matches!(finished, Some(Ok(_))) && !rolled_back, |el| {
                            el.child(Button::new("dep-rollback").label("Roll back").small().on_click(cx.listener(|this, _, _, cx| this.roll_back(cx))))
                        })
                        .when(!running, |el| {
                            el.child(Button::new("dep-close").label("Close").small().on_click(|_, window, cx| window.close_dialog(cx)))
                        }),
                );
        }

        let needs_admin = self.release.as_ref().is_some_and(|m| !m.elevated);
        let can = matches!(&self.plan, Some(Ok(p)) if !p.is_empty()) && !self.demo && !self.planning && !self.blocked && !needs_admin;
        let count = match &self.plan {
            Some(Ok(p)) => p.new_files.len() + p.changed.len(),
            _ => 0,
        };
        body.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().text_xs().text_color(if self.blocked { theme.warning } else { theme.muted_foreground }).child(if self.demo {
                    "Demo data: deploying would write into the test folders, so it is off here."
                } else if needs_admin {
                    "Switching releases recycles the pool, which needs administrator rights: restart Sightframe as administrator."
                } else if self.release.is_some() {
                    "Builds a new release (the live one is never written to), switches with a recycle, and can be switched back."
                } else if self.blocked {
                    "An earlier deploy of this application did not finish. Finish it or roll it back first (the banner on the IIS tab): rolling it back later would undo this deploy too."
                } else {
                    "Deploying backs up what it replaces, shows app_offline.htm only while program files are swapped, and can be rolled back."
                }))
                .child(Button::new("dep-close").label("Close").small().on_click(|_, window, cx| window.close_dialog(cx)))
                .child(
                    Button::new("dep-go")
                        .label(if count > 0 { format!("Deploy {count} file{}", if count == 1 { "" } else { "s" }) } else { "Deploy".into() })
                        .small()
                        .primary()
                        .disabled(!can)
                        .on_click(cx.listener(|this, _, _, cx| this.deploy(cx))),
                ),
        )
    }
}

/// An error message (often appcmd's) ready to sit inside a sentence: one
/// line, no closing period (nor `.)`), and, after a colon (`mid`), starting
/// in lower case ("…failed: nothing was changed").
pub(crate) fn clause(e: &str, mid: bool) -> String {
    let one = e.split_whitespace().collect::<Vec<_>>().join(" ").replace(".)", ")");
    let one = one.trim_end_matches('.').to_string();
    let mut c = one.chars();
    match (mid, c.next(), c.clone().next()) {
        // "Nothing" → "nothing", but "IIS" and "C:\" stay as they are.
        (true, Some(f), Some(n)) if f.is_uppercase() && n.is_lowercase() => f.to_lowercase().chain(c).collect(),
        _ => one,
    }
}

/// A small coloured label.
fn badge(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().px_1p5().rounded(px(4.)).text_size(px(11.)).bg(color.opacity(0.12)).text_color(color).child(text.into())
}

/// A setting name, as a chip.
fn chip(text: String, color: Hsla, theme: &gpui_kit::component::theme::Theme) -> Div {
    div().px_1p5().rounded(px(4.)).text_size(px(11.)).border_1().border_color(theme.border).text_color(color).child(text)
}

/// A titled, bordered group of rows.
fn section(title: &str, subtitle: &str, rows: Vec<Div>, theme: &gpui_kit::component::theme::Theme) -> Div {
    let mut list = v_flex();
    for (i, row) in rows.into_iter().enumerate() {
        list = list.child(row.px_3().py_2().when(i > 0, |el| el.border_t_1().border_color(theme.border)));
    }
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
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title.to_string()))
                .child(div().text_xs().text_color(theme.muted_foreground).child(subtitle.to_string())),
        )
        .child(list)
}

/// `configuration/appSettings/add[@key=AdminKey]/@value` → `appSettings › AdminKey`;
/// JSON paths (`FeatureFlags:NewCheckout`) as they are.
fn setting_label(key: &str) -> String {
    if !key.contains('/') {
        return key.to_string();
    }
    let parts: Vec<String> = key
        .trim_start_matches("configuration/")
        .split('/')
        .filter(|p| !p.starts_with('@'))
        .map(|p| match p.split_once("[@") {
            // `add[@key=X]` / `add[@name=X]`: the name is what matters.
            Some((_, rest)) => rest.split_once('=').map_or(p, |(_, v)| v.trim_end_matches(']')).to_string(),
            None => p.to_string(),
        })
        .collect();
    parts.join(" › ")
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

/// Other applications' and virtual directories' folders inside app `ai`'s.
pub(crate) fn nested_skips(v: &crate::iis_ui::IisView, server: &np_iis_manager::Server, ai: usize) -> Vec<Skip> {
    let Some(app) = server.apps.get(ai) else { return Vec::new() };
    let target = v.files.get(ai).map(|f| f.folder.clone()).unwrap_or_default();
    // A release-folder site: the others sit next to `current`, in the site's folder.
    let base = v.files.get(ai).and_then(|f| f.releases.as_ref()).map_or(target, |r| r.site.clone());
    let mut others: Vec<(PathBuf, String)> = server
        .apps
        .iter()
        .enumerate()
        .filter(|(i, a)| *i != ai && a.site == app.site)
        .filter_map(|(i, a)| Some((v.files.get(i)?.folder.clone(), format!("application {}", a.path))))
        .collect();
    for vd in &server.vdirs {
        if let Some(owner) = server.app_by_id(&vd.app).filter(|o| o.site == app.site) {
            let path = format!("{}{}", owner.path.trim_end_matches('/'), vd.path);
            others.push((np_iis_manager::local_path(&v.source, &vd.physical_path), format!("virtual directory {path}")));
        }
    }
    np_deploy::nested(&base, &others)
}

/// A deploy by release folders: what switching needs.
#[derive(Clone)]
pub(crate) struct ReleaseMode {
    pub pool: String,
    /// Other applications in the pool (recycling restarts them too).
    pub shares: Vec<String>,
    pub source: np_iis_manager::run::Source,
    pub elevated: bool,
}

impl Workspace {
    /// Deploy a new version of the application `app_id` (`Api/`, `Api/v1`).
    pub(crate) fn iis_deploy(&mut self, app_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only_refuses(window, cx) {
            return;
        }
        let Some(v) = self.iis_view_mut() else { return };
        let Some(server) = v.server.clone() else { return };
        let Some((ai, app)) = server.apps.iter().enumerate().find(|(_, a)| a.appcmd_id() == app_id) else { return };
        let target = v.files.get(ai).map(|f| f.folder.clone()).unwrap_or_default();
        let skips = nested_skips(v, &server, ai);
        // Deployed by release folders: build, switch, recycle its pool.
        let release = v.files.get(ai).and_then(|f| f.releases.as_ref()).map(|_| ReleaseMode {
            pool: app.pool.clone(),
            shares: server
                .apps_in_pool(&app.pool)
                .filter(|a| a.appcmd_id() != app_id)
                .map(|a| crate::iis_sites::address(server.site(&a.site), &a.path).unwrap_or_else(|| a.display_name()))
                .collect(),
            source: v.source.clone(),
            elevated: v.elevated,
        });
        let label = crate::iis_sites::address(server.site(&app.site), &app.path).unwrap_or_else(|| app.display_name());
        let ws = cx.entity().downgrade();
        let demo = v.source.is_demo();
        let dialog = cx.new(|cx| {
            let mut d = DeployDialog::new(ws, label, target, skips, window, cx);
            d.demo = demo;
            d.release = release;
            d.refresh_blocked();
            d
        });
        PROBE_DEPLOY.with(|p| *p.borrow_mut() = Some(dialog.downgrade()));
        window.open_dialog(cx, move |d, _, _| d.title("Deploy a new version").w(px(720.)).child(dialog.clone()));
    }
}

thread_local! {
    /// The open deploy dialog, for probes (`NOTEPADPRO_PROBE_DEPLOY`).
    pub(crate) static PROBE_DEPLOY: std::cell::RefCell<Option<WeakEntity<DeployDialog>>> = const { std::cell::RefCell::new(None) };
}

/// Probe: fill in the package folder and check it, as Browse would.
pub(crate) fn probe_package(folder: String, window: &mut Window, cx: &mut App) {
    if let Some(d) = PROBE_DEPLOY.with(|p| p.borrow().clone()).and_then(|w| w.upgrade()) {
        d.update(cx, |d, cx| {
            d.package.update(cx, |s, cx| s.set_value(folder, window, cx));
            d.check(cx);
        });
        // NOTEPADPRO_PROBE_DEPLOY_CLOSE=N: once the plan is shown, wait 2 s,
        // close the dialog, wait 6 s and print `deploy_closed cycle=…`; then
        // 2 s later open it again, N times in all (for memory readings).
        if let Some(cycles) = std::env::var("NOTEPADPRO_PROBE_DEPLOY_CLOSE").ok().and_then(|v| v.parse::<usize>().ok()) {
            static DONE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let weak = d.downgrade();
            let ws = d.read(cx).ws.clone();
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                let timer = cx.background_executor().clone();
                loop {
                    timer.timer(Duration::from_millis(100)).await;
                    let ready = cx.update(|cx| weak.upgrade().is_none_or(|d| d.read(cx).plan.is_some()));
                    if ready {
                        break;
                    }
                }
                timer.timer(Duration::from_secs(2)).await;
                let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                timer.timer(Duration::from_secs(6)).await;
                let n = DONE.fetch_add(1, Ordering::Relaxed) + 1;
                println!("deploy_closed cycle={n} pid={} alive={}", std::process::id(), weak.upgrade().is_some());
                if n < cycles {
                    // Not while the reading above is taken.
                    timer.timer(Duration::from_secs(2)).await;
                    let what = std::env::var("NOTEPADPRO_PROBE_IIS_EDIT").unwrap_or_default();
                    let pool = std::env::var("NOTEPADPRO_PROBE_IIS").unwrap_or_default();
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = ws.update(cx, |ws, cx| ws.probe_iis_edit(&what, &pool, window, cx));
                    });
                }
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod clause_tests {
    #[test]
    fn errors_read_inside_a_sentence() {
        let appcmd = "Nothing was changed: the IIS backup failed (Command execution failed.\r\nThe function attempted to use a name.).";
        assert_eq!(
            super::clause(appcmd, true),
            "nothing was changed: the IIS backup failed (Command execution failed. The function attempted to use a name)"
        );
        assert_eq!(super::clause("IIS needs administrator rights.", true), "IIS needs administrator rights");
        assert_eq!(super::clause("Stopped.", false), "Stopped");
    }
}
