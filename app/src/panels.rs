//! Side panels (Health, Keys, History, IIS) and the compare tab layout.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_core::FileKind;
use np_diff::Change;
use np_formats::Severity;
use np_iis::{AppPool, LogTarget, Verdict};
use serde::{Deserialize, Serialize};

use crate::compare::CompareView;
use crate::workspace::{Workspace, fmt_time};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Panel {
    Health,
    Keys,
    History,
    Iis,
    Changes,
    /// The file's keys or elements as a tree (`tree_ui`).
    Tree,
    /// The Markdown file rendered, with its diagrams (`md_preview`).
    Preview,
}

impl Panel {
    fn title(self) -> &'static str {
        match self {
            Panel::Health => "Health",
            Panel::Keys => "Keys",
            Panel::History => "History",
            Panel::Iis => "IIS check",
            Panel::Changes => "Changes",
            Panel::Tree => "Tree",
            Panel::Preview => "Preview",
        }
    }
}

/// Most rows the Keys panel builds (per frame) for very large files.
const KEYS_LIMIT: usize = 20_000;

pub fn render_panel(
    ws: &Workspace,
    panel: Panel,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let header = h_flex()
        .h(px(32.))
        .px_3()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex_1()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(panel.title()),
        )
        .when(panel == Panel::Preview, |el| {
            let full = ws.preview_full;
            el.child(
                Button::new("p-full")
                    .label(if full { "Side by side" } else { "Preview only" })
                    .ghost()
                    .xsmall()
                    .tooltip(if full { "Show the editor again" } else { "The preview alone, full width" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.preview_full = !this.preview_full;
                        cx.notify();
                    })),
            )
        })
        .child(
            Button::new("p-close")
                .icon(IconName::Close)
                .ghost()
                .xsmall()
                .tooltip("Hide panel (the switches are in the status bar)")
                .on_click(cx.listener(|this, _, _, cx| this.set_panel(None, cx))),
        );

    let body: AnyElement = match panel {
        Panel::Health => render_health(ws, cx),
        Panel::Keys => render_keys(ws, window, cx),
        Panel::History => render_history(ws, cx),
        Panel::Iis => render_iis(ws, cx),
        Panel::Changes => crate::track_ui::render_changes_panel(ws, cx),
        Panel::Tree => crate::tree_ui::render(ws, cx),
        Panel::Preview => crate::md_preview::render(ws, window, cx),
    };

    let full = panel == Panel::Preview && ws.preview_full;
    v_flex()
        .relative()
        .when(full, |el| el.flex_1().min_w_0())
        .when(!full, |el| el.w(px(ws.settings.panel_width)))
        .h_full()
        .flex_shrink_0()
        .border_l_1()
        .border_color(theme.border)
        .bg(theme.sidebar)
        .text_color(theme.sidebar_foreground)
        .child(header)
        .child(div().flex_1().min_h_0().child(body))
        .child(
            gpui_kit::component::resizable::resize_handle::<_, crate::extras::ResizePanel>(
                "panel-edge",
                Axis::Horizontal,
            )
            .inside(gpui_kit::component::resizable::HandleEdge::Leading)
            .on_drag(crate::extras::ResizePanel, |drag, _, _, cx| {
                cx.new(|_| drag.clone())
            }),
        )
        .into_any_element()
}

fn empty(text: &str, cx: &App) -> Div {
    div()
        .p_4()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.to_string())
}

/// Long key paths keep their meaningful end: `…/aspNetCore/@stdoutLogFile`
/// rather than `configuration/location[@path=.]/system.we…`.
fn short_key(path: &str) -> String {
    const MAX: usize = 46;
    let n = path.chars().count();
    if n <= MAX {
        return path.to_string();
    }
    let tail: String = path.chars().skip(n - MAX).collect();
    // Start at a segment boundary when one is close.
    match tail.find(['/', ':']) {
        Some(i) if i < 16 => format!("…{}", &tail[i..]),
        _ => format!("…{tail}"),
    }
}

pub(crate) fn section_title(text: &str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.to_string())
}

// ----- Health -------------------------------------------------------------------

fn render_health(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(doc) = ws.active_doc() else {
        return empty("No file.", cx).into_any_element();
    };
    let Some(report) = &doc.report else {
        return empty(
            "Health checks run on JSON and XML files (appsettings*.json, web.config, *.csproj, NLog.config …).",
            cx,
        )
        .into_any_element();
    };
    let kind = doc.kind.label();
    let (title, color) = if report.errors() > 0 {
        (
            format!("{} error(s): this file will not load", report.errors()),
            theme.danger,
        )
    } else if report.warnings() > 0 {
        (
            format!("Valid {kind}, {} warning(s)", report.warnings()),
            theme.warning,
        )
    } else {
        (format!("Healthy {kind}"), theme.success)
    };

    let actions = h_flex()
        .gap_1()
        .child(
            Button::new("h-format")
                .label("Format")
                .small()
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::FormatDocument), cx)
                }),
        )
        // NLog.config: its targets' fields.
        .when(
            doc.kind == FileKind::Xml
                && doc.path.as_deref().and_then(|p| p.file_name()).is_some_and(|n| {
                    let n = n.to_string_lossy().to_ascii_lowercase();
                    n.starts_with("nlog") && n.ends_with(".config")
                }),
            |el| {
                el.child(
                    Button::new("h-nlog")
                        .label("NLog targets…")
                        .small()
                        .ghost()
                        .tooltip("See what each target writes and add missing fields (exception, request, server…)")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(crate::actions::EditNlogTargets), cx)
                        }),
                )
            },
        )
        .when(doc.kind == FileKind::Json, |el| {
            el.child(
                Button::new("h-minify")
                    .label("Minify")
                    .small()
                    .ghost()
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::MinifyDocument), cx)
                    }),
            )
        })
        .child(
            Button::new("h-compare")
                .label("Compare with saved")
                .small()
                .ghost()
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::CompareWithSaved), cx)
                }),
        );

    let mut list = v_flex().gap_0p5();
    for (i, issue) in report.issues.iter().enumerate().take(500) {
        let (icon, c) = match issue.severity {
            Severity::Error => (IconName::CircleX, theme.danger),
            Severity::Warning => (IconName::TriangleAlert, theme.warning),
            Severity::Info => (IconName::Info, theme.info),
        };
        let (line, col) = (issue.line, issue.column);
        list = list.child(
            h_flex()
                .id(("issue", i))
                .gap_2()
                .items_start()
                .px_2()
                .py_1()
                .rounded(theme.radius)
                .cursor_pointer()
                .hover(|s| s.bg(theme.sidebar_accent))
                .on_click(cx.listener(move |this, _, window, cx| this.go_to(line, col, window, cx)))
                .child(Icon::new(icon).small().text_color(c).flex_shrink_0())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().child(issue.message.clone()))
                        // Where: the key path or element path, then the line.
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_wrap()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .when_some(issue.path.clone(), |el, p| {
                                    el.child(
                                        div()
                                            .px_1()
                                            .rounded(px(3.))
                                            .bg(theme.muted)
                                            .font_family(theme.mono_font_family.clone())
                                            .child(short_key(&p)),
                                    )
                                })
                                .child(format!("line {}, column {}", line + 1, col + 1)),
                        )
                        // A quick fix: what it does, and a button that does it.
                        .when_some(issue.fix.clone(), |el, fix| {
                            let message = issue.message.clone();
                            el.child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new(("issue-fix", i))
                                            .label("Apply fix")
                                            .xsmall()
                                            .primary()
                                            .tooltip(crate::actions::keys("Quick Fix at the cursor: ⌘."))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.apply_quick_fix(Some(message.clone()), window, cx)
                                            })),
                                    )
                                    .child(div().flex_1().min_w_0().text_xs().text_color(theme.muted_foreground).child(fix.label.clone())),
                            )
                        })
                        // The second place (where an unclosed `{` or tag opened).
                        .when_some(issue.related.clone(), |el, r| {
                            let (rl, rc) = (r.line, r.column);
                            el.child(
                                div()
                                    .id(("issue-related", i))
                                    .text_xs()
                                    .text_color(theme.link)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child(format!("→ line {}: {}", rl + 1, r.message))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.go_to(rl, rc, window, cx)
                                    })),
                            )
                        }),
                ),
        );
    }

    v_flex()
        .id("health")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().size(px(10.)).rounded_full().bg(color))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title)),
        )
        .child(actions)
        .when(report.issues.is_empty(), |el| {
            el.child(empty(
                "No problems found. Comments and trailing commas are fine: .NET accepts them.",
                cx,
            ))
        })
        .child(list)
        .into_any_element()
}

// ----- Keys -----------------------------------------------------------------------

struct KeyRow {
    path: String,
    value: String,
    /// Line in `file` (None = the active file).
    line: usize,
    file: Option<PathBuf>,
    secret: bool,
    /// Effective view: which layer supplied it, and what it replaced.
    source: Option<String>,
    overrides: Option<String>,
    new_in_override: bool,
}

fn render_keys(ws: &Workspace, _window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(doc) = ws.active_doc() else {
        return empty("No file.", cx).into_any_element();
    };
    if doc.kind == FileKind::Other {
        return empty("Keys are listed for JSON and XML files.", cx).into_any_element();
    }
    // "Across files": where values come from, instead of this file's keys.
    if ws.keys_sources && ws.sources_view.as_ref().is_some_and(|v| !v.rows.is_empty()) {
        return v_flex()
            .size_full()
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .children(crate::sources_ui::toggle(ws, cx))
                    .child(div().flex_1())
                    .child(
                        Button::new("mask-src")
                            .label(if ws.settings.mask_secrets { "Show secrets" } else { "Hide secrets" })
                            .ghost()
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_mask(cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(crate::sources_ui::render(ws, cx)))
            .into_any_element();
    }
    if doc.keys != crate::document::Keys::Built && !ws.keys_effective {
        return empty("Reading keys…", cx).into_any_element();
    }
    let filter = ws.keys_filter.read(cx).value().to_lowercase();
    let mask = ws.masking();
    let is_json = doc.kind == FileKind::Json;
    let active_path = doc.path.clone();
    let effective = ws.keys_effective && ws.layers.is_some();

    let mut rows: Vec<KeyRow> = Vec::new();
    let mut layer_note = None;
    if let (true, Some(view)) = (effective, &ws.layers) {
        if let Some(err) = &view.error {
            layer_note = Some(err.clone());
        }
        for r in &view.rows {
            let file = view.layer_paths.get(r.source).cloned();
            let overrides = r.overrides.last().map(|(ix, old)| {
                let who = view.layer_names.get(*ix).cloned().unwrap_or_default();
                let old = if mask && np_diff::looks_secret(&r.path, old) {
                    np_diff::mask_value(&r.path, old)
                } else {
                    old.clone()
                };
                format!("{who}: {old}")
            });
            rows.push(KeyRow {
                path: r.path.clone(),
                value: r.value.clone(),
                line: r.line,
                file: file.filter(|f| Some(f) != active_path.as_ref()),
                secret: np_diff::looks_secret(&r.path, &r.value),
                source: view.layer_names.get(r.source).cloned(),
                overrides,
                new_in_override: r.only_in_override,
            });
        }
    } else {
        // Huge files: filter first and stop at a sane number of rows; this
        // runs every frame while the panel is open.
        let matches = |p: &str, v: &str| {
            filter.is_empty()
                || p.to_lowercase().contains(&filter)
                || v.to_lowercase().contains(&filter)
        };
        for e in doc
            .entries
            .iter()
            .filter(|e| matches(&e.path, &e.value))
            .take(KEYS_LIMIT)
        {
            rows.push(KeyRow {
                path: e.path.clone(),
                value: e.value.clone(),
                line: e.line,
                file: None,
                secret: np_diff::looks_secret(&e.path, &e.value),
                source: None,
                overrides: None,
                new_in_override: false,
            });
        }
    }
    rows.retain(|r| {
        filter.is_empty()
            || r.path.to_lowercase().contains(&filter)
            || r.value.to_lowercase().contains(&filter)
    });
    let truncated =
        !ws.keys_effective && doc.entries.len() > KEYS_LIMIT && rows.len() == KEYS_LIMIT;
    let count = rows.len();
    let env_all = rows
        .iter()
        .map(|r| format!("{}={}", r.path.replace(':', "__"), r.value))
        .collect::<Vec<_>>()
        .join("\n");
    let rows = Rc::new(rows);

    let list =
        {
            let rows = rows.clone();
            let theme = theme.clone();
            let view = cx.entity();
            let row_h = if effective { 58. } else { 42. };
            uniform_list("keys", count, move |range, _, _| {
                range
                    .map(|i| {
                        let r = &rows[i];
                        let shown = if r.secret && mask {
                            np_diff::mask_value(&r.path, &r.value)
                        } else {
                            r.value.clone()
                        };
                        let copy_text = if is_json {
                            format!("{}={}", r.path.replace(':', "__"), r.value)
                        } else {
                            format!("{} = {}", r.path, r.value)
                        };
                        let (line, file) = (r.line, r.file.clone());
                        let conn = (r.file.is_none()
                            && np_formats::connstr::looks_like(&r.path, &r.value))
                        .then(|| r.path.clone());
                        let view = view.clone();
                        let view_edit = view.clone();
                        let conn_row = conn.clone();
                        h_flex()
                            .id(("key", i))
                            .w_full()
                            .h(px(row_h))
                            .px_2()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.sidebar_accent))
                            // Go to the key; a connection string also opens its editor.
                            .on_click(move |_, window, cx| {
                                let file = file.clone();
                                let conn = conn_row.clone();
                                view.update(cx, |this, cx| match file {
                                    Some(f) => this.open_at(f, line, window, cx),
                                    None => {
                                        this.go_to(line, 0, window, cx);
                                        if let Some(path) = conn {
                                            this.edit_connection_string(Some(path), window, cx);
                                        }
                                    }
                                });
                            })
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .whitespace_nowrap()
                                                    .child(short_key(&r.path)),
                                            )
                                            .when_some(r.source.clone(), |el, s| {
                                                el.child(
                                                    div()
                                                        .px_1()
                                                        .rounded(px(3.))
                                                        .text_size(px(10.))
                                                        .bg(theme.muted)
                                                        .text_color(theme.muted_foreground)
                                                        .child(s),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .when(r.secret, |d| d.text_color(theme.warning))
                                            .child(if shown.is_empty() {
                                                "(empty)".to_string()
                                            } else {
                                                shown
                                            }),
                                    )
                                    .when_some(r.overrides.clone(), |el, o| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .line_through()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .child(o),
                                        )
                                    })
                                    .when(r.new_in_override, |el| {
                                        el.child(div().text_xs().text_color(theme.info).child(
                                            "Only in this environment (new key, or a typo?)",
                                        ))
                                    }),
                            )
                            .when_some(conn, |el, path| {
                                el.child(
                                    Button::new(("edit-conn", i))
                                        .icon(IconName::Settings)
                                        .label("Edit")
                                        .ghost()
                                        .xsmall()
                                        .tooltip("Edit connection string (or click the row)")
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            let path = path.clone();
                                            view_edit.update(cx, |this, cx| {
                                                this.edit_connection_string(Some(path), window, cx)
                                            });
                                        }),
                                )
                            })
                            .child(
                                Button::new(("copy-key", i))
                                    .icon(IconName::Copy)
                                    .ghost()
                                    .xsmall()
                                    .tooltip(if is_json {
                                        "Copy as environment variable"
                                    } else {
                                        "Copy"
                                    })
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_text.clone(),
                                        ));
                                    }),
                            )
                    })
                    .collect::<Vec<_>>()
            })
            .size_full()
        };

    // Layer switcher: This file | Effective, and which environment.
    let layer_bar = ws.layers.as_ref().map(|view| {
        let mut chips = h_flex().gap_1().flex_wrap().child(
            Button::new("mode-file")
                .label("This file")
                .xsmall()
                .ghost()
                .selected(!ws.keys_effective)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.keys_effective = false;
                    cx.notify();
                })),
        );
        chips = chips.child(
            Button::new("mode-eff")
                .label("Effective")
                .xsmall()
                .ghost()
                .selected(ws.keys_effective)
                .tooltip(
                    "What the app actually reads: the base file with an environment file on top",
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.keys_effective = true;
                    cx.notify();
                })),
        );
        let base_name = view.layer_names.first().cloned().unwrap_or_default();
        let mut envs = h_flex().gap_1().flex_wrap().items_center().child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!("{base_name} +")),
        );
        let on_env_file = active_path
            .as_deref()
            .and_then(np_formats::layers::layer_name)
            .is_some_and(|(_, e)| e.is_some());
        envs = envs.child(
            Button::new("env-none")
                .label("nothing")
                .xsmall()
                .ghost()
                .disabled(on_env_file)
                .selected(view.selected.is_none())
                .on_click(cx.listener(|this, _, _, cx| this.select_layer(None, cx))),
        );
        for (i, (name, _)) in view.envs.iter().enumerate() {
            let n = name.clone();
            envs = envs.child(
                Button::new(("env", i))
                    .label(name.clone())
                    .xsmall()
                    .ghost()
                    .disabled(on_env_file)
                    .selected(view.selected.as_deref() == Some(name.as_str()))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.select_layer(Some(n.clone()), cx)),
                    ),
            );
        }
        v_flex()
            .gap_1()
            .child(chips)
            .when(ws.keys_effective, |el| el.child(envs))
    });

    v_flex()
        .size_full()
        .child(
            v_flex()
                .p_2()
                .gap_1p5()
                .border_b_1()
                .border_color(theme.border)
                .children(layer_bar)
                .children(crate::sources_ui::toggle(ws, cx))
                .when_some(layer_note, |el, n| el.child(div().text_xs().text_color(theme.danger).child(n)))
                .child(Input::new(&ws.keys_filter).small().cleanable(true))
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(div().text_xs().text_color(theme.muted_foreground).child(if truncated { format!("first {count} keys (filter to narrow)") } else { format!("{count} keys") }))
                        .child(div().flex_1())
                        .child(
                            Button::new("mask")
                                .label(if mask { "Show secrets" } else { "Hide secrets" })
                                .ghost()
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_mask(cx))),
                        )
                        .when(is_json, |el| {
                            el.child(
                                Button::new("copy-env")
                                    .label("Copy as env vars")
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Logging__LogLevel__Default=… lines, for IIS environmentVariables or Docker")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(env_all.clone()))
                                    }),
                            )
                        }),
                ),
        )
        .child(div().flex_1().min_h_0().child(list))
        .into_any_element()
}

// ----- History ---------------------------------------------------------------------

fn render_history(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(doc) = ws.active_doc() else {
        return empty("No file.", cx).into_any_element();
    };
    if doc.path.is_none() {
        return empty("Save the file to start its history.", cx).into_any_element();
    }
    let store_root = ws
        .history
        .as_ref()
        .map(|s| np_core::display_path(s.root()))
        .unwrap_or_else(|| "unavailable".into());

    let mut list = v_flex().gap_1();
    for (i, snap) in ws.history_list.iter().enumerate() {
        let (s1, s2) = (snap.clone(), snap.clone());
        list = list.child(
            v_flex()
                .px_2()
                .py_1p5()
                .gap_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(fmt_time(snap.time_ms)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .px_1()
                                .rounded(px(4.))
                                .bg(match snap.reason {
                                    np_history::Reason::ChangedOnDisk => theme.warning.opacity(0.2),
                                    np_history::Reason::Manual => theme.info.opacity(0.2),
                                    _ => theme.muted,
                                })
                                .child(snap.reason.label()),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(human_size(snap.size)),
                        ),
                )
                .when_some(snap.label.clone(), |el, label| {
                    el.child(div().text_sm().text_color(theme.info).child(label))
                })
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new(("h-cmp", i))
                                .label("Compare with current")
                                .xsmall()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.compare_snapshot(&s1, window, cx)
                                })),
                        )
                        .child(
                            Button::new(("h-restore", i))
                                .label("Restore")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.restore_snapshot(&s2, window, cx)
                                })),
                        ),
                ),
        );
    }

    v_flex()
        .id("history")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .child(
            v_flex()
                .gap_1p5()
                .child(section_title("Take a snapshot"))
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().child(Input::new(&ws.snapshot_label).small()))
                        .child(
                            Button::new("snap")
                                .label("Snapshot")
                                .small()
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| this.take_snapshot(window, cx))),
                        ),
                ),
        )
        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
            "Versions are kept automatically when this file is opened, saved, or changed on disk by another program. Stored offline in {store_root}."
        )))
        .when(ws.history_list.is_empty(), |el| el.child(empty("No versions yet.", cx)))
        .child(list)
        .into_any_element()
}

fn human_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.)
    } else {
        format!("{:.1} MB", n as f64 / 1024. / 1024.)
    }
}

// ----- IIS ------------------------------------------------------------------------------

pub struct TargetStatus {
    pub target: LogTarget,
    pub exists: bool,
    pub verdict: Option<Verdict>,
    pub note: Option<String>,
}

pub struct IisState {
    pub site_root: PathBuf,
    pub pool_note: String,
    pub account: String,
    pub targets: Vec<TargetStatus>,
}

impl IisState {
    pub fn check(site_root: PathBuf, account_override: Option<String>) -> Self {
        let read = |name: &str| {
            std::fs::read(site_root.join(name))
                .ok()
                .map(|b| np_core::decode(&b).text)
        };
        let web_config = read("web.config");
        let nlog = read("NLog.config").or_else(|| read("nlog.config"));
        let mut appsettings: Vec<(String, String)> = Vec::new();
        if let Ok(dir) = std::fs::read_dir(&site_root) {
            for entry in dir.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let lower = name.to_ascii_lowercase();
                if lower.starts_with("appsettings")
                    && lower.ends_with(".json")
                    && let Ok(bytes) = std::fs::read(entry.path())
                {
                    appsettings.push((name, np_core::decode(&bytes).text));
                }
            }
        }
        let refs: Vec<(&str, &str)> = appsettings
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let targets =
            np_iis::log_targets(&site_root, web_config.as_deref(), &refs, nlog.as_deref());

        let (pool, pool_note): (Option<AppPool>, String) = match std::fs::read_to_string(np_iis::APPLICATION_HOST_CONFIG) {
            Ok(apphost) => match np_iis::app_pool_for_site(&apphost, &site_root) {
                Some(p) => {
                    let note = format!("Site \"{}\" runs in app pool \"{}\".", p.site, p.name);
                    (Some(p), note)
                }
                None => (None, "This folder is not the physical path of any IIS site or application.".into()),
            },
            Err(_) if cfg!(windows) => (
                None,
                "Could not read applicationHost.config (run as administrator to detect the app pool). Type the identity below.".into(),
            ),
            Err(_) => (
                None,
                "Not on the IIS server: type the app pool identity, and copy the fix commands to the server.".into(),
            ),
        };
        let account = account_override
            .or_else(|| pool.as_ref().map(AppPool::account))
            .unwrap_or_else(|| r"IIS AppPool\DefaultAppPool".into());

        let targets = targets
            .into_iter()
            .map(|t| {
                let exists = t.folder.is_dir();
                let (verdict, note) = if !exists {
                    (None, None)
                } else {
                    match np_iis::run_icacls(&t.folder) {
                        Ok(out) => (
                            Some(np_iis::write_access(
                                &np_iis::parse_icacls(&out, &t.folder),
                                &account,
                            )),
                            None,
                        ),
                        Err(e) => (None, Some(e.to_string())),
                    }
                };
                TargetStatus {
                    target: t,
                    exists,
                    verdict,
                    note,
                }
            })
            .collect();
        Self {
            site_root,
            pool_note,
            account,
            targets,
        }
    }
}

fn render_iis(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(state) = &ws.iis else {
        return empty("Open a site's web.config (or drop its folder here) to check log folders and permissions.", cx)
            .into_any_element();
    };
    let mut targets = v_flex().gap_2();
    if state.targets.is_empty() {
        targets = targets.child(empty(
            "No log folders found for this site. Looked for: the ASP.NET Core module's stdoutLogFile in web.config, Serilog file sinks in appsettings*.json, and file targets in NLog.config. If the app logs elsewhere (Windows Event Log, a database, a service), there is no folder to check.",
            cx,
        ));
    }
    for (i, t) in state.targets.iter().enumerate() {
        let (badge, color) = match (&t.verdict, t.exists) {
            (_, false) => ("Folder missing", theme.danger),
            (Some(Verdict::Writable { .. }), _) => ("Writable", theme.success),
            (Some(Verdict::Denied { .. }), _) => ("Write denied", theme.danger),
            (Some(Verdict::NotWritable), _) => ("Not writable", theme.danger),
            (None, true) => ("Exists · permissions not checked", theme.warning),
        };
        let detail = match &t.verdict {
            Some(Verdict::Writable { via }) => format!("{} can write (via {via}).", state.account),
            Some(Verdict::Denied { via }) => format!("An explicit DENY for {via} blocks writing."),
            Some(Verdict::NotWritable) => {
                format!("No ACL entry gives {} write access.", state.account)
            }
            None => t.note.clone().unwrap_or_default(),
        };
        let needs_fix = !matches!(t.verdict, Some(Verdict::Writable { .. }));
        let fix = np_iis::fix_commands(&t.target.folder, &state.account);
        targets = targets.child(
            v_flex()
                .p_2()
                .gap_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().size(px(9.)).rounded_full().bg(color))
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(badge))
                        .when(!t.target.enabled, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("(logging disabled)"),
                            )
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .font_family(theme.mono_font_family.clone())
                        .child(t.target.folder.display().to_string()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("From {}", t.target.source)),
                )
                .when(!detail.is_empty(), |el| {
                    el.child(div().text_xs().child(detail))
                })
                .when(needs_fix, |el| {
                    el.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .p_1p5()
                                    .rounded(px(4.))
                                    .bg(theme.muted)
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(fix.replace("\r\n", "\n")),
                            )
                            .child(
                                Button::new(("fix-copy", i))
                                    .label("Copy fix (run as admin on the server)")
                                    .xsmall()
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            fix.clone(),
                                        ))
                                    }),
                            ),
                    )
                }),
        );
    }

    v_flex()
        .id("iis")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .gap_3()
        .child(
            v_flex().gap_1().child(section_title("Site folder")).child(
                div()
                    .text_sm()
                    .font_family(theme.mono_font_family.clone())
                    .child(display(&state.site_root)),
            ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(section_title("Runs as"))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(state.pool_note.clone()),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().child(Input::new(&ws.iis_account).small()))
                        .child(
                            Button::new("iis-recheck")
                                .label("Check")
                                .small()
                                .primary()
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.run_iis_check(None, cx)),
                                ),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("Checking as: {}", state.account)),
                ),
        )
        .child(section_title("Log folders"))
        .child(targets)
        .into_any_element()
}

fn display(p: &Path) -> String {
    np_core::display_path(p)
}

// ----- Compare tab -------------------------------------------------------------------------

pub fn render_compare(
    ws: &Workspace,
    c: &CompareView,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let theme = cx.theme().clone();
    let id = c.id;
    let mask = ws.masking();

    let side_header = |label: &'static str, side: &crate::compare::Side, color: Hsla| {
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .text_color(color)
                    .font_weight(FontWeight::BOLD)
                    .child(label),
            )
            .when_some(
                np_core::detect_environment(Path::new(&side.title)),
                |el, e| el.child(crate::chrome::env_badge(e, &theme)),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(side.title.clone()),
            )
            .when(side.doc.is_none(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("(read-only)"),
                )
            })
    };

    let titles = h_flex()
        .px_3()
        .py_1p5()
        .gap_4()
        .text_xs()
        .border_b_1()
        .border_color(theme.border)
        .bg(theme.tab_bar)
        .child(side_header("−", &c.left, theme.danger))
        .child(side_header("+", &c.right, theme.success));

    // Sections: compare everything, or just one block.
    let mut sections = h_flex()
        .id("sections")
        .gap_1()
        .items_center()
        .overflow_x_scroll()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .pr_1()
                .child("Section"),
        )
        .child(
            Button::new("sec-all")
                .label("Whole file")
                .xsmall()
                .ghost()
                .selected(c.section.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.with_compare(id, cx, |c, s, cx| {
                        c.section = None;
                        c.recompute(s, cx);
                    })
                })),
        );
    // A nested section (from Compare Section With…) is not among the
    // top-level ones: show it as its own selected chip, full path.
    if let Some(cur) = c.section.as_deref().filter(|cur| !c.sections.iter().any(|s| s.eq_ignore_ascii_case(cur))) {
        sections = sections.child(
            Button::new("sec-nested")
                // Without the root element, like the top-level chips.
                .label(match c.kind {
                    np_core::FileKind::Xml => cur.split_once('/').map_or(cur, |(_, rest)| rest).to_string(),
                    _ => cur.to_string(),
                })
                .xsmall()
                .ghost()
                .selected(true),
        );
    }
    for (i, s) in c.sections.iter().enumerate() {
        let name = s.clone();
        let label = s.rsplit('/').next().unwrap_or(s).to_string();
        sections = sections.child(
            Button::new(("sec", i))
                .label(label)
                .xsmall()
                .ghost()
                .selected(c.section.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(s)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let name = name.clone();
                    this.with_compare(id, cx, move |c, s, cx| {
                        c.section = Some(name);
                        c.recompute(s, cx);
                    })
                })),
        );
    }

    let toolbar = v_flex()
        .px_3()
        .py_1p5()
        .gap_1p5()
        .border_b_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .text_sm()
                .child(
                    div()
                        .text_color(theme.success)
                        .child(format!("+{}", c.added)),
                )
                .child(
                    div()
                        .text_color(theme.danger)
                        .child(format!("−{}", c.removed)),
                )
                .child(div().text_color(theme.muted_foreground).child("lines"))
                .when(c.hidden_lines > 0, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} ignored", c.hidden_lines)),
                    )
                })
                .child(div().flex_1().min_w_0().child(sections))
                .child(
                    Button::new("cmp-mask")
                        .label(if mask { "Show secrets" } else { "Hide secrets" })
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_mask(cx))),
                )
                .child(
                    Button::new("cmp-wrap")
                        .label("Wrap")
                        .xsmall()
                        .ghost()
                        .selected(c.wrap)
                        .tooltip("Wrap long lines instead of scrolling sideways")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.with_compare(id, cx, |c, _, _| c.wrap = !c.wrap)
                        })),
                )
                .child(
                    Button::new("cmp-split")
                        .label("Side by side")
                        .xsmall()
                        .ghost()
                        .selected(c.split)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.with_compare(id, cx, |c, _, cx| c.set_split(true, cx))
                        })),
                )
                .child(
                    Button::new("cmp-unified")
                        .label("Unified")
                        .xsmall()
                        .ghost()
                        .selected(!c.split)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.with_compare(id, cx, |c, _, cx| c.set_split(false, cx))
                        })),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&ws.ignore_keys_input).xsmall()),
                )
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(&ws.ignore_lines_input).xsmall()),
                ),
        );

    let keys = render_changes(ws, c, mask, cx);

    let body: AnyElement = if let Some(missing) = &c.missing {
        empty(missing, cx).into_any_element()
    } else if c.identical {
        empty(
            if c.section.is_some() {
                "This section is identical on both sides."
            } else {
                "The two sides are identical."
            },
            cx,
        )
        .into_any_element()
    } else if let Some(err) = &c.parse_error {
        empty(&format!("Could not build the diff view: {err}"), cx).into_any_element()
    } else if let Some(diff) = c.diff_element(cx) {
        diff.into_any_element()
    } else {
        div().into_any_element()
    };

    v_flex()
        .size_full()
        .child(titles)
        .child(toolbar)
        .children(keys)
        .child(div().flex_1().min_h_0().child(body))
}

fn render_changes(
    ws: &Workspace,
    c: &CompareView,
    mask: bool,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let theme = cx.theme().clone();
    if let Some(err) = &c.structure_error {
        return Some(
            div()
                .px_3()
                .py_1p5()
                .text_xs()
                .text_color(theme.warning)
                .border_b_1()
                .border_color(theme.border)
                .child(format!("Key comparison unavailable. {err}"))
                .into_any_element(),
        );
    }
    let changes = c.changes.as_ref()?;
    let id = c.id;
    let can_right = c.right.doc.is_some();
    let can_left = c.left.doc.is_some();
    let show = |path: &str, v: &str| {
        if mask && np_diff::looks_secret(path, v) {
            np_diff::mask_value(path, v)
        } else {
            v.to_string()
        }
    };
    let (visible, ignored): (Vec<&Change>, Vec<&Change>) = changes
        .iter()
        .partition(|ch| !ws.settings.ignores_key(ch.path()));

    // Which paths can move in each direction (for "apply all").
    let to_right: Vec<String> = visible
        .iter()
        .filter(|ch| !matches!(ch, Change::Added { .. }))
        .map(|ch| ch.path().to_string())
        .collect();
    let to_left: Vec<String> = visible
        .iter()
        .filter(|ch| !matches!(ch, Change::Removed { .. }))
        .map(|ch| ch.path().to_string())
        .collect();

    // A value, with the words that changed marked (`db-a` → `db-b`: `a`, `b`).
    let cell = |text: String, color: Option<Hsla>, runs: Vec<std::ops::Range<usize>>| {
        let mark = color.map(|c| c.opacity(0.28));
        let runs = if mark.is_some() { runs } else { Vec::new() };
        let styled = StyledText::new(text).with_highlights(runs.into_iter().map(|r| {
            (
                r,
                HighlightStyle {
                    background_color: mark,
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                },
            )
        }));
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .whitespace_nowrap()
            .font_family(theme.mono_font_family.clone())
            .when_some(color, |d, c| d.text_color(c))
            .child(styled)
    };

    let mut rows = v_flex().gap_0p5();
    let list: Vec<&Change> = if c.show_ignored {
        visible.iter().chain(ignored.iter()).copied().collect()
    } else {
        visible.clone()
    };
    for (i, ch) in list.iter().enumerate().take(400) {
        let path = ch.path().to_string();
        let is_ignored = ws.settings.ignores_key(&path);
        let (sign, color, left, right) = match ch {
            Change::Added { path, new, .. } => {
                ("+", theme.success, String::from("—"), show(path, new))
            }
            Change::Removed { path, old, .. } => {
                ("−", theme.danger, show(path, old), String::from("—"))
            }
            Change::Changed { path, old, new, .. } => {
                ("~", theme.warning, show(path, old), show(path, new))
            }
        };
        // Word marks were worked out with the changes; a masked value shows
        // none (its text is not the value's).
        let (left_runs, right_runs) = match ch {
            Change::Changed { path, old, new, .. } if left == *old && right == *new => {
                c.value_runs.get(path).cloned().unwrap_or_default()
            }
            _ => (Vec::new(), Vec::new()),
        };
        let (p1, p2, p3) = (path.clone(), path.clone(), path.clone());
        rows = rows.child(
            h_flex()
                .id(("chg", i))
                .group("chg")
                .gap_2()
                .px_1()
                .py_0p5()
                .rounded(px(4.))
                .items_center()
                .text_xs()
                .when(is_ignored, |el| el.opacity(0.45))
                .hover(|s| s.bg(theme.secondary_hover))
                .child(
                    div()
                        .w(px(12.))
                        .text_color(color)
                        .font_weight(FontWeight::BOLD)
                        .child(sign),
                )
                .child(
                    div()
                        .w(px(260.))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(theme.muted_foreground)
                        .child(short_key(&path)),
                )
                .child(cell(
                    left,
                    matches!(ch, Change::Removed { .. } | Change::Changed { .. })
                        .then_some(theme.danger),
                    left_runs,
                ))
                .child(
                    h_flex()
                        .gap_0p5()
                        .flex_shrink_0()
                        .child(
                            Button::new(("to-right", i))
                                .label("→")
                                .xsmall()
                                .ghost()
                                .disabled(!can_right || matches!(ch, Change::Added { .. }))
                                .tooltip("Copy the left value into the right file")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_compare(id, vec![p1.clone()], true, window, cx)
                                })),
                        )
                        .child(
                            Button::new(("to-left", i))
                                .label("←")
                                .xsmall()
                                .ghost()
                                .disabled(!can_left || matches!(ch, Change::Removed { .. }))
                                .tooltip("Copy the right value into the left file")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_compare(id, vec![p2.clone()], false, window, cx)
                                })),
                        ),
                )
                .child(cell(
                    right,
                    matches!(ch, Change::Added { .. } | Change::Changed { .. })
                        .then_some(theme.success),
                    right_runs,
                ))
                .child(
                    div().invisible().group_hover("chg", |s| s.visible()).child(
                        Button::new(("ignore", i))
                            .icon(IconName::EyeOff)
                            .xsmall()
                            .ghost()
                            .tooltip("Ignore this key in comparisons")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ignore_key(p3.clone(), window, cx)
                            })),
                    ),
                ),
        );
    }

    let title = if changes.is_empty() {
        "Same settings: only formatting, order or comments differ.".to_string()
    } else {
        format!("{} setting(s) differ", visible.len())
    };
    Some(
        v_flex()
            .id("changes")
            .max_h(px(260.))
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.tab_bar)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(section_title(&title))
                    .when(!ignored.is_empty(), |el| {
                        el.child(
                            Button::new("show-ignored")
                                .label(format!("{} ignored", ignored.len()))
                                .xsmall()
                                .ghost()
                                .selected(c.show_ignored)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.with_compare(id, cx, |c, _, _| c.show_ignored = !c.show_ignored)
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .when(can_right && !to_right.is_empty(), |el| {
                        let paths = to_right.clone();
                        el.child(
                            Button::new("all-right")
                                .label(format!("Copy all → ({})", paths.len()))
                                .xsmall()
                                .tooltip("Copy every listed left value into the right file (one undo step)")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_compare(id, paths.clone(), true, window, cx)
                                })),
                        )
                    })
                    .when(can_left && !to_left.is_empty(), |el| {
                        let paths = to_left.clone();
                        el.child(
                            Button::new("all-left")
                                .label(format!("← Copy all ({})", paths.len()))
                                .xsmall()
                                .tooltip("Copy every listed right value into the left file (one undo step)")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_compare(id, paths.clone(), false, window, cx)
                                })),
                        )
                    }),
            )
            .child(rows)
            .into_any_element(),
    )
}
