//! Tracked folders in the UI: the Changes panel (status since the last
//! checkpoint, checkpoints, restore, blame, rules).

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{
    ActiveTheme as _, IconName, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_track::{ChangeKind, FileChange, RestoreAction, Rules, Tracker};

use crate::compare::Side;
use crate::panels::Panel;
use crate::workspace::{Workspace, fmt_time};

/// Consecutive lines with the same blame: (first line, last line, checkpoint).
pub type BlameRun = (usize, usize, Option<u64>);

pub struct TrackView {
    pub tracker: Tracker,
    pub changes: Vec<FileChange>,
    /// Checkpoint whose file list is expanded.
    pub expanded: Option<u64>,
    pub rules_open: bool,
    /// Blame of one file: (relative path, runs of `(first line, last line, checkpoint)`).
    pub blame: Option<(String, Vec<BlameRun>)>,
    pub scanning: bool,
    /// Deleted-file count already announced, so each new loss is reported once.
    pub deleted_alerted: usize,
}

pub struct TrackInputs {
    pub note: Entity<InputState>,
    pub exts: Entity<InputState>,
    pub dirs: Entity<InputState>,
}

impl TrackInputs {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            note: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Describe this checkpoint, e.g. v2.5 deployed")
            }),
            exts: cx
                .new(|cx| InputState::new(window, cx).placeholder("json, xml, config, yaml, txt…")),
            dirs: cx.new(|cx| {
                InputState::new(window, cx).placeholder("bin, obj, logs, uploads, temp…")
            }),
        }
    }
}

fn kind_color(kind: ChangeKind, theme: &gpui_kit::component::Theme) -> Hsla {
    match kind {
        ChangeKind::Added => theme.success,
        ChangeKind::Modified => theme.warning,
        ChangeKind::Deleted => theme.danger,
    }
}

impl Workspace {
    /// The tracked folder containing `path`, the deepest one if nested.
    fn tracked_root_for(&self, path: &Path) -> Option<PathBuf> {
        let store = self.track_store.as_ref()?;
        Tracker::tracked_roots(store)
            .into_iter()
            .filter(|r| path.starts_with(r))
            .max_by_key(|r| r.components().count())
    }

    /// Switch to the tracker of the active file's folder, if it is tracked.
    pub(crate) fn sync_tracker(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.active_doc().and_then(|d| d.path.clone()) else {
            return;
        };
        let Some(root) = self.tracked_root_for(&path) else {
            return;
        };
        if self
            .track
            .as_ref()
            .is_some_and(|t| t.tracker.root() == root)
        {
            return;
        }
        let Some(store) = self.track_store.clone() else {
            return;
        };
        if let Ok(Some(tracker)) = Tracker::open_with(&store, &root, np_core::vault::user()) {
            self.set_tracker(tracker, cx);
        }
    }

    /// Open the tracker for `root` explicitly (e.g. a folder whose files
    /// were all deleted, so no open file points at it).
    pub(crate) fn open_tracker(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(store) = self.track_store.clone() else {
            return;
        };
        if let Ok(Some(tracker)) = Tracker::open_with(&store, &root, np_core::vault::user()) {
            self.set_tracker(tracker, cx);
        }
        cx.notify();
    }

    /// Announce newly deleted tracked files once (called while rendering,
    /// where a window is available).
    pub(crate) fn alert_deletions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &mut self.track else { return };
        let n = view
            .changes
            .iter()
            .filter(|c| c.kind == ChangeKind::Deleted)
            .count();
        if n > view.deleted_alerted {
            let folder = np_core::display_path(view.tracker.root());
            view.deleted_alerted = n;
            self.notify_error(
                format!(
                    "{n} tracked file(s) were deleted in {folder}. Open Changes ({}) to restore them.",
                    crate::actions::keys("⌘⇧K")
                ),
                window,
                cx,
            );
        } else if n < view.deleted_alerted {
            view.deleted_alerted = n;
        }
    }

    fn set_tracker(&mut self, tracker: Tracker, cx: &mut Context<Self>) {
        self.track = Some(TrackView {
            tracker,
            changes: Vec::new(),
            expanded: None,
            rules_open: false,
            blame: None,
            scanning: false,
            deleted_alerted: 0,
        });
        self.refresh_track_status(cx);
    }

    /// Rescan the tracked folder off the UI thread.
    pub(crate) fn refresh_track_status(&mut self, cx: &mut Context<Self>) {
        let Some(view) = &mut self.track else { return };
        if view.scanning {
            return;
        }
        view.scanning = true;
        let root = view.tracker.root().to_path_buf();
        let rules = view.tracker.rules().clone();
        let cache = view.tracker.cache().clone();
        cx.spawn(async move |this, cx| {
            let scan_root = root.clone();
            let (map, cache) = cx
                .background_spawn(async move { np_track::scan(&scan_root, &rules, &cache) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(view) = &mut this.track {
                    view.scanning = false;
                    if view.tracker.root() == root {
                        view.tracker.set_cache(cache);
                        let changes = view.tracker.status_of(&map);
                        // Redraw only for news (this runs every 1.5 s).
                        if changes != view.changes {
                            view.changes = changes;
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn track_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Track this folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.start_tracking(folder, window, cx)
            });
        })
        .detach();
    }

    pub(crate) fn start_tracking(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.track_store.clone() else {
            self.notify_error("No data folder available for tracking.", window, cx);
            return;
        };
        let folder = np_core::clean_path(&folder);
        cx.spawn_in(window, async move |this, cx| {
            // Guard against tracking a whole drive or home folder by mistake.
            const LIMIT: usize = 2000;
            let probe = folder.clone();
            let n = cx
                .background_spawn(async move { np_track::count(&probe, &Rules::default(), LIMIT) })
                .await;
            if n >= LIMIT {
                let Ok(answer) = this.update_in(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        &format!("This folder has more than {LIMIT} text files."),
                        Some("Tracking copies every one of them and rescans the folder every few seconds. Usually you want a single site folder (the one with web.config). Track it anyway?"),
                        &["Track anyway", "Cancel"],
                        cx,
                    )
                }) else {
                    return;
                };
                if answer.await != Ok(0) {
                    return;
                }
            }
            let root = folder.clone();
            let result = cx
                .background_spawn(async move {
                    Tracker::init_with(&store, &root, Rules::default(), "Initial", np_core::vault::user())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(tracker) => {
                    let n = tracker.latest().map(|c| c.files.len()).unwrap_or(0);
                    this.notify_info(
                        format!(
                            "Tracking {n} text/config file(s) in {}. Binaries, logs, uploads and build folders are skipped.",
                            np_core::display_path(&folder)
                        ),
                        window,
                        cx,
                    );
                    this.set_tracker(tracker, cx);
                    this.set_panel(Some(Panel::Changes), cx);
                }
                Err(e) => this.notify_error(format!("Could not track the folder: {e}"), window, cx),
            });
        })
        .detach();
    }

    pub(crate) fn take_track_checkpoint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.track_inputs.note.read(cx).value().trim().to_string();
        let note = if note.is_empty() {
            "Checkpoint".to_string()
        } else {
            note
        };
        let Some(view) = &mut self.track else { return };
        match view.tracker.checkpoint(&note, false) {
            Ok(cp) => {
                view.changes.clear();
                view.blame = None;
                view.deleted_alerted = 0;
                let skipped = view.tracker.last_skipped().to_vec();
                let n = cp.files.len();
                if !skipped.is_empty() {
                    self.notify_error(
                        format!(
                            "Could not read {} file(s) (locked?); kept their previous version: {}",
                            skipped.len(),
                            skipped.join(", ")
                        ),
                        window,
                        cx,
                    );
                }
                self.track_inputs
                    .note
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.notify_info(
                    format!("Checkpoint “{note}” saved ({n} files)."),
                    window,
                    cx,
                );
                self.refresh_track_status(cx);
            }
            Err(e) => self.notify_error(format!("Checkpoint failed: {e}"), window, cx),
        }
        cx.notify();
    }

    /// Compare a tracked file at checkpoint `cp` (default: latest) with the
    /// file as it is now (opened in a tab so it stays editable).
    pub(crate) fn compare_tracked(
        &mut self,
        rel: String,
        cp: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = &self.track else { return };
        let Some(cp) = cp
            .and_then(|id| view.tracker.checkpoint_by_id(id))
            .or(view.tracker.baseline())
        else {
            return;
        };
        let (cp_id, cp_title) = (
            cp.id,
            format!("{} · {}", cp.description, fmt_time(cp.time_ms)),
        );
        let old = view
            .tracker
            .read_at(cp_id, &rel)
            .ok()
            .flatten()
            .map(|b| np_core::decode(&b).text);
        let abs = view.tracker.root().join(&rel);
        let left = Side {
            title: match old {
                Some(_) => cp_title,
                None => format!("(not in “{}”)", cp_title),
            },
            doc: None,
            text: old.unwrap_or_default(),
        };
        let right = if abs.is_file() {
            let Some(id) = self.open_path(abs, window, cx) else {
                return;
            };
            let Some(d) = self.doc(id) else { return };
            Side {
                title: d
                    .path
                    .as_deref()
                    .map(np_core::display_path)
                    .unwrap_or_default(),
                doc: Some(id),
                text: d.text(cx),
            }
        } else {
            Side {
                title: format!("{rel} (deleted)"),
                doc: None,
                text: String::new(),
            }
        };
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        let kind = np_core::detect_kind(Some(Path::new(&name)), &left.text);
        self.open_compare_as(left, right, Some((name, kind)), window, cx);
    }

    /// Restore files from checkpoint `cp` after showing what will happen.
    pub(crate) fn restore_tracked(
        &mut self,
        cp: u64,
        paths: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = &mut self.track else { return };
        let plan = match view.tracker.restore_plan(cp, paths.as_deref()) {
            Ok(p) => p,
            Err(e) => {
                self.notify_error(e.to_string(), window, cx);
                return;
            }
        };
        let count = |a: RestoreAction| plan.iter().filter(|i| i.action == a).count();
        let (over, recreate, kept) = (
            count(RestoreAction::Overwrite),
            count(RestoreAction::Recreate),
            count(RestoreAction::KeepAdded),
        );
        if over + recreate == 0 {
            self.notify_info(
                "Nothing to restore: those files already match the checkpoint.",
                window,
                cx,
            );
            return;
        }
        let desc = view
            .tracker
            .checkpoint_by_id(cp)
            .map(|c| c.description.clone())
            .unwrap_or_default();
        let mut detail = Vec::new();
        for i in plan
            .iter()
            .filter(|i| matches!(i.action, RestoreAction::Overwrite | RestoreAction::Recreate))
            .take(12)
        {
            let verb = if i.action == RestoreAction::Overwrite {
                "overwrite"
            } else {
                "recreate"
            };
            detail.push(format!("• {verb} {}", i.path));
        }
        if over + recreate > 12 {
            detail.push(format!("• …and {} more", over + recreate - 12));
        }
        if kept > 0 {
            detail.push(format!(
                "{kept} file(s) added since are kept (restore never deletes)."
            ));
        }
        detail
            .push("A checkpoint of the current state is taken first, so you can undo this.".into());
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Restore {} file(s) from “{desc}”?", over + recreate),
            Some(&detail.join("\n")),
            &["Restore", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(view) = &mut this.track else { return };
                match view.tracker.restore(cp, paths.as_deref()) {
                    Ok(n) => {
                        view.blame = None;
                        this.notify_info(
                            format!(
                                "Restored {n} file(s). Open tabs reload; unsaved tabs ask first."
                            ),
                            window,
                            cx,
                        );
                    }
                    Err(e) => this.notify_error(format!("Restore failed: {e}"), window, cx),
                }
                this.refresh_track_status(cx);
            });
        })
        .detach();
    }

    pub(crate) fn blame_active(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        let Some(path) = doc.path.clone() else { return };
        let text = doc.text(cx);
        let Some(view) = &mut self.track else { return };
        let Some(rel) = view.tracker.rel(&path) else {
            return;
        };
        let owners = view
            .tracker
            .blame_with(&rel, &text, |b| np_core::decode(b).text);
        let mut runs: Vec<BlameRun> = Vec::new();
        for (i, owner) in owners.into_iter().enumerate() {
            match runs.last_mut() {
                Some(last) if last.2 == owner && last.1 + 1 == i => last.1 = i,
                _ => runs.push((i, i, owner)),
            }
        }
        view.blame = Some((rel, runs));
        cx.notify();
    }

    pub(crate) fn save_track_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let split = |s: String| -> Vec<String> {
            s.split([',', ' '])
                .map(|x| x.trim().trim_start_matches('.').to_string())
                .filter(|x| !x.is_empty())
                .collect()
        };
        let exts = split(self.track_inputs.exts.read(cx).value().to_string());
        let dirs = split(self.track_inputs.dirs.read(cx).value().to_string());
        let Some(view) = &mut self.track else { return };
        let mut rules = view.tracker.rules().clone();
        rules.extensions = exts;
        rules.exclude_dirs = dirs;
        if let Err(e) = view.tracker.set_rules(rules) {
            self.notify_error(e.to_string(), window, cx);
        }
        if let Some(v) = &mut self.track {
            v.rules_open = false;
        }
        self.refresh_track_status(cx);
    }

    pub(crate) fn open_track_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &mut self.track else { return };
        view.rules_open = !view.rules_open;
        let rules = view.tracker.rules().clone();
        self.track_inputs.exts.update(cx, |s, cx| {
            s.set_value(rules.extensions.join(", "), window, cx)
        });
        self.track_inputs.dirs.update(cx, |s, cx| {
            s.set_value(rules.exclude_dirs.join(", "), window, cx)
        });
        cx.notify();
    }

    pub(crate) fn stop_tracking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.track else { return };
        let folder = np_core::display_path(view.tracker.root());
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Stop tracking {folder}?"),
            Some("Its checkpoints are deleted from Sightframe's data folder. The folder's own files are not touched."),
            &["Stop tracking", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if let Some(view) = this.track.take() {
                    let _ = view.tracker.forget();
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Every tracked folder, so one whose files (or the folder itself) were
/// deleted can still be opened and restored.
fn known_folders(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<Div> {
    let store = ws.track_store.as_ref()?;
    let roots = Tracker::tracked_roots(store);
    if roots.is_empty() {
        return None;
    }
    let theme = cx.theme().clone();
    let mut list = v_flex()
        .gap_1()
        .pt_2()
        .child(crate::panels::section_title("Tracked folders"));
    for (i, root) in roots.into_iter().enumerate() {
        let missing = !root.is_dir();
        let r = root.clone();
        list =
            list.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(np_core::display_path(&root)),
                    )
                    .when(missing, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child("folder missing"),
                        )
                    })
                    .child(Button::new(("known", i)).label("Open").xsmall().on_click(
                        cx.listener(move |this, _, _, cx| this.open_tracker(r.clone(), cx)),
                    )),
            );
    }
    Some(list)
}

pub fn render_changes_panel(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let muted = theme.muted_foreground;

    let Some(view) = &ws.track else {
        let suggestion = ws
            .active_doc()
            .and_then(|d| d.path.as_deref()?.parent().map(Path::to_path_buf));
        return v_flex()
            .p_3()
            .gap_3()
            .child(div().text_sm().child(
                "Track a site folder to keep checkpoints of its text and config files, see what changed (by you or a deployment), restore files and find which checkpoint introduced a line.",
            ))
            .child(div().text_xs().text_color(muted).child(
                "Only text files are tracked (.json .xml .config .yaml .txt …). bin, obj, logs, uploads, temp and binaries are skipped. Stored offline.",
            ))
            .when_some(suggestion, |el, folder| {
                let label = format!("Track {}", np_core::display_path(&folder));
                el.child(
                    Button::new("track-here")
                        .label(label)
                        .small()
                        .primary()
                        .on_click(cx.listener(move |this, _, window, cx| this.start_tracking(folder.clone(), window, cx))),
                )
            })
            .child(
                Button::new("track-choose")
                    .label("Choose folder…")
                    .small()
                    .on_click(cx.listener(|this, _, window, cx| this.track_folder_dialog(window, cx))),
            )
            .children(known_folders(ws, cx))
            .into_any_element();
    };

    let tracker = &view.tracker;
    let root = tracker.root().to_path_buf();
    let env = np_core::detect_environment(&root.join("x"));
    let latest = tracker.baseline();

    // Folder header and rules.
    let rules = tracker.rules();
    let header = v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .when_some(env, |el, e| el.child(crate::chrome::env_badge(e, &theme)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(np_core::display_path(&root)),
                )
                .child(
                    Button::new("track-rules")
                        .label("Rules")
                        .xsmall()
                        .ghost()
                        .selected(view.rules_open)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_track_rules(window, cx)),
                        ),
                )
                .child(
                    Button::new("track-stop")
                        .label("Stop")
                        .xsmall()
                        .ghost()
                        .tooltip("Stop tracking this folder")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.stop_tracking(window, cx)),
                        ),
                ),
        )
        .child(div().text_xs().text_color(muted).child(format!(
            "Tracking .{} · skipping {}",
            rules.extensions.join(" ."),
            rules.exclude_dirs.join(", ")
        )))
        .when(view.rules_open, |el| {
            el.child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Track files with these extensions"),
                    )
                    .child(Input::new(&ws.track_inputs.exts).small())
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Skip folders with these names (any depth)"),
                    )
                    .child(Input::new(&ws.track_inputs.dirs).small())
                    .child(
                        h_flex().gap_1().child(
                            Button::new("rules-save")
                                .label("Save rules")
                                .xsmall()
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_track_rules(window, cx)
                                })),
                        ),
                    ),
            )
        });

    // New checkpoint.
    let checkpoint_row = h_flex()
        .gap_1()
        .child(
            div()
                .flex_1()
                .child(Input::new(&ws.track_inputs.note).small()),
        )
        .child(
            Button::new("track-checkpoint")
                .label("Checkpoint")
                .small()
                .primary()
                .on_click(
                    cx.listener(|this, _, window, cx| this.take_track_checkpoint(window, cx)),
                ),
        );

    // Changes since the last checkpoint the user made.
    let since = latest
        .map(|c| format!("Changes since “{}”", c.description))
        .unwrap_or_else(|| "Changes".into());
    let latest_id = latest.map(|c| c.id);
    let deleted: Vec<String> = view
        .changes
        .iter()
        .filter(|c| c.kind == ChangeKind::Deleted)
        .map(|c| c.path.clone())
        .collect();
    let rescue = (!deleted.is_empty()).then(|| {
        let n = deleted.len();
        h_flex()
            .p_2()
            .gap_2()
            .items_center()
            .rounded(px(6.))
            .bg(theme.danger.opacity(0.08))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(format!("{n} tracked file(s) deleted since the checkpoint.")),
            )
            .child(
                Button::new("restore-deleted")
                    .label(format!("Restore {n}"))
                    .small()
                    .primary()
                    .flex_shrink_0()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(id) = latest_id {
                            this.restore_tracked(id, Some(deleted.clone()), window, cx);
                        }
                    })),
            )
    });
    let mut changes = v_flex().gap_0p5();
    if view.changes.is_empty() {
        changes = changes.child(
            div()
                .text_xs()
                .text_color(muted)
                .child("No changes since the last checkpoint."),
        );
    }
    for (i, ch) in view.changes.iter().enumerate().take(300) {
        let (p1, p2) = (ch.path.clone(), ch.path.clone());
        let kind = ch.kind;
        changes = changes.child(
            h_flex()
                .id(("tchg", i))
                .group("tchg")
                .gap_1p5()
                .px_1()
                .py_0p5()
                .rounded(px(4.))
                .items_center()
                .text_sm()
                .hover(|s| s.bg(theme.sidebar_accent))
                .child(
                    div()
                        .w(px(14.))
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(kind_color(kind, &theme))
                        .child(kind.letter()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(ch.path.clone()),
                )
                .child(
                    Button::new(("tchg-cmp", i))
                        .label(if kind == ChangeKind::Added {
                            "Open"
                        } else {
                            "Compare"
                        })
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if kind == ChangeKind::Added {
                                let abs = this.track.as_ref().map(|t| t.tracker.root().join(&p1));
                                if let Some(abs) = abs {
                                    this.open_path(abs, window, cx);
                                }
                            } else {
                                this.compare_tracked(p1.clone(), None, window, cx);
                            }
                        })),
                )
                .when(kind != ChangeKind::Added, |el| {
                    el.child(
                        Button::new(("tchg-rev", i))
                            .label(if kind == ChangeKind::Deleted {
                                "Restore"
                            } else {
                                "Revert"
                            })
                            .xsmall()
                            .ghost()
                            .tooltip("Put back the version from the last checkpoint")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(id) = latest_id {
                                    this.restore_tracked(id, Some(vec![p2.clone()]), window, cx);
                                }
                            })),
                    )
                }),
        );
    }

    // Blame for the active file.
    let active_rel = ws
        .active_doc()
        .and_then(|d| d.path.as_deref())
        .filter(|p| tracker.tracks(p))
        .and_then(|p| tracker.rel(p));
    let blame = active_rel.map(|rel| {
        let mut col = v_flex().gap_1().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(crate::panels::section_title(&format!("Blame · {rel}")))
                .child(div().flex_1())
                .child(
                    Button::new("blame")
                        .label(if view.blame.as_ref().is_some_and(|(r, _)| *r == rel) {
                            "Refresh"
                        } else {
                            "Show"
                        })
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| this.blame_active(cx))),
                ),
        );
        if let Some((brel, runs)) = &view.blame
            && *brel == rel
        {
            for (i, (from, to, owner)) in runs.iter().enumerate().take(200) {
                let (line, label) = (
                    *from,
                    match owner.and_then(|id| tracker.checkpoint_by_id(id)) {
                        Some(cp) => format!("{} · {}", cp.description, fmt_time(cp.time_ms)),
                        None => "Not checkpointed yet".to_string(),
                    },
                );
                let lines = if from == to {
                    format!("Line {}", from + 1)
                } else {
                    format!("Lines {}–{}", from + 1, to + 1)
                };
                col = col.child(
                    h_flex()
                        .id(("blame-run", i))
                        .gap_2()
                        .px_1()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.sidebar_accent))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.go_to(line, 0, window, cx)),
                        )
                        .text_xs()
                        .child(
                            div()
                                .w(px(84.))
                                .flex_shrink_0()
                                .text_color(muted)
                                .child(lines),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .when(owner.is_none(), |d| d.text_color(theme.warning))
                                .child(label),
                        ),
                );
            }
        }
        col
    });

    // Checkpoints, newest first.
    let mut cps = v_flex().gap_1();
    for (i, cp) in tracker.checkpoints().into_iter().enumerate().take(100) {
        let id = cp.id;
        let expanded = view.expanded == Some(id);
        let in_cp = tracker.changes_in(id);
        let mut card = v_flex()
            .p_2()
            .gap_1()
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .id(("cp", i))
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(v) = &mut this.track {
                            v.expanded = if v.expanded == Some(id) {
                                None
                            } else {
                                Some(id)
                            };
                        }
                        cx.notify();
                    }))
                    .child(
                        gpui_kit::component::Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall()
                        .text_color(muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(cp.description.clone()),
                    )
                    .when(cp.automatic, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .px_1()
                                .rounded(px(3.))
                                .bg(theme.muted)
                                .child("auto"),
                        )
                    }),
            )
            .child(div().text_xs().text_color(muted).child(format!(
                "{} · {} file(s) changed · {} tracked",
                fmt_time(cp.time_ms),
                in_cp.len(),
                cp.files.len()
            )));
        if expanded {
            for (j, ch) in in_cp.iter().enumerate().take(200) {
                let (p1, p2) = (ch.path.clone(), ch.path.clone());
                let deleted = ch.kind == ChangeKind::Deleted;
                card = card.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .text_xs()
                        .child(
                            div()
                                .w(px(12.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(kind_color(ch.kind, &theme))
                                .child(ch.kind.letter()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(ch.path.clone()),
                        )
                        .when(!deleted, |el| {
                            el.child(
                                Button::new(("cp-cmp", i * 1000 + j))
                                    .label("Compare")
                                    .xsmall()
                                    .ghost()
                                    .tooltip("This checkpoint's version vs the file now")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.compare_tracked(p1.clone(), Some(id), window, cx)
                                    })),
                            )
                            .child(
                                Button::new(("cp-rst", i * 1000 + j))
                                    .label("Restore")
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.restore_tracked(id, Some(vec![p2.clone()]), window, cx)
                                    })),
                            )
                        }),
                );
            }
            card = card.child(
                h_flex().pt_1().child(
                    Button::new(("cp-restore-all", i))
                        .label("Restore whole checkpoint…")
                        .xsmall()
                        .tooltip("Put every tracked file back as it was here (files added later are kept)")
                        .on_click(cx.listener(move |this, _, window, cx| this.restore_tracked(id, None, window, cx))),
                ),
            );
        }
        cps = cps.child(card);
    }

    v_flex()
        .id("changes-panel")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .child(header)
        .children(rescue)
        .child(checkpoint_row)
        .child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .child(crate::panels::section_title(&since))
                        .when(view.scanning, |el| {
                            el.child(div().text_xs().text_color(muted).child("scanning…"))
                        }),
                )
                .child(changes),
        )
        .children(blame)
        .child(crate::panels::section_title("Checkpoints"))
        .child(cps)
        .into_any_element()
}
