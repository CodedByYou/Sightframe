//! Where values come from, across an app's config files (Keys panel →
//! "Across files"), and what NLog.config's layouts read (hover notes).
//!
//! The logic is in `np_formats::config_sources` and `np_formats::nlog`; this
//! builds the rows for the active file's folder and draws them. Values are
//! masked here, never in `np_formats` (hover notes always, the panel when
//! "Hide secrets" is on).

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_core::FileKind;
use np_formats::config_sources::{Lookup, Resolution, Sources, same_lookup};
use np_formats::nlog;

use crate::panels::Panel;
use crate::workspace::Workspace;

/// Something that reads a value: an NLog layout, for now.
#[derive(Clone, Debug)]
pub(crate) struct Use {
    pub file: PathBuf,
    pub line: usize,
    /// `${configsetting:item=ConnectionStrings.Logs}`.
    pub text: String,
    /// `target "database" › connectionString`.
    pub context: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub lookup: Lookup,
    /// The running environment first, then every other one with a file.
    pub per_env: Vec<Resolution>,
    pub uses: Vec<Use>,
    /// The NLog layout has a `default=`.
    pub has_default: bool,
}

pub(crate) struct SourcesView {
    pub sources: Sources,
    pub rows: Vec<Row>,
    /// The NLog.config whose references are listed, if any.
    pub nlog: Option<PathBuf>,
    /// The folder the view was built for.
    pub dir: PathBuf,
}

/// The NLog.config of the app `dir` belongs to: in `dir`, its `config\`
/// folder, or its parent.
fn find_nlog(dir: &Path) -> Option<PathBuf> {
    let mut dirs = vec![dir.to_path_buf(), dir.join("config")];
    if let Some(p) = dir.parent() {
        dirs.push(p.to_path_buf());
    }
    // `NLog.config` itself first, then `nlog.*.config` (sorted).
    dirs.into_iter().find_map(|d| {
        let mut found: Vec<PathBuf> = std::fs::read_dir(&d)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy().to_ascii_lowercase();
                        n.starts_with("nlog") && n.ends_with(".config")
                    })
            })
            .collect();
        found.sort_by_key(|p| {
            let n = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            (n != "nlog.config", n)
        });
        found.into_iter().next()
    })
}

/// A web.config, an `appsettings.json` or a runtimeconfig in `dir` or its
/// parent (a `config\` folder).
fn looks_like_app(dir: &Path) -> bool {
    let has = |d: &Path| {
        d.join("web.config").is_file()
            || d.join("appsettings.json").is_file()
            || std::fs::read_dir(d)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .ends_with(".runtimeconfig.json")
                })
    };
    has(dir) || dir.parent().is_some_and(has)
}

/// `Server=sql01;…;Password=••••••`: the value with its secrets hidden.
pub(crate) fn masked(path: &str, value: &str, mask: bool) -> String {
    if mask && np_diff::looks_secret(path, value) {
        np_diff::mask_value(path, value)
    } else {
        value.to_string()
    }
}

impl Workspace {
    /// Rebuild the cross-file view for the active file (while the Keys panel
    /// is open, or for an NLog.config, whose hover notes need it).
    pub(crate) fn refresh_sources(&mut self, cx: &mut Context<Self>) {
        let Some((path, kind, text)) = self
            .active_doc()
            .and_then(|d| Some((d.path.clone()?, d.kind, d)))
            .map(|(p, k, d)| (p, k, (k == FileKind::Xml).then(|| d.text(cx))))
        else {
            self.sources_view = None;
            return;
        };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let active_is_nlog = text
            .as_deref()
            .is_some_and(|t| nlog::is_nlog(name.as_deref(), t));
        let panel_open = self.settings.panel == Some(Panel::Keys);
        if !(active_is_nlog || panel_open) || !matches!(kind, FileKind::Json | FileKind::Xml) {
            self.sources_view = None;
            return;
        }
        let Some(dir) = path.parent().map(Path::to_path_buf) else {
            return;
        };
        // Only for an app's folder: reading and flattening every JSON file
        // of, say, Downloads after each pause in typing is not worth it.
        let nlog_found = if active_is_nlog {
            None
        } else {
            find_nlog(&dir)
        };
        if !active_is_nlog && nlog_found.is_none() && !looks_like_app(&dir) {
            self.sources_view = None;
            return;
        }
        let nlog_path = if active_is_nlog {
            Some(path.clone())
        } else {
            nlog_found
        };
        let sources_dir = nlog_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.clone());
        let sources = Sources::load_with(&sources_dir, |p| Some(self.text_of(p, cx)));
        let nlog_text = nlog_path.as_deref().map(|p| self.text_of(p, cx));
        let cfg = nlog_text.as_deref().and_then(nlog::parse);
        let envs = sources.environments_to_check();

        let mut rows: Vec<Row> = Vec::new();
        let mut hints: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        if let (Some(cfg), Some(np), Some(nt)) = (&cfg, &nlog_path, &nlog_text) {
            let index = np_formats::LineIndex::new(nt);
            for r in &cfg.references {
                let Some(lookup) = &r.lookup else { continue };
                let per_env: Vec<Resolution> =
                    envs.iter().map(|e| sources.resolve(lookup, e)).collect();
                hints.push((
                    r.range.clone(),
                    hint(&sources, lookup, &per_env, r.has_default),
                ));
                let use_ = Use {
                    file: np.clone(),
                    line: index.line(r.range.start),
                    text: r.text.clone(),
                    context: r.context.clone(),
                };
                match rows.iter_mut().find(|row| same_lookup(&row.lookup, lookup)) {
                    Some(row) => row.uses.push(use_),
                    None => rows.push(Row {
                        lookup: lookup.clone(),
                        per_env,
                        uses: vec![use_],
                        has_default: r.has_default,
                    }),
                }
            }
        }
        for lookup in sources.connection_strings() {
            if !rows.iter().any(|r| same_lookup(&r.lookup, &lookup)) {
                let per_env = envs.iter().map(|e| sources.resolve(&lookup, e)).collect();
                rows.push(Row {
                    lookup,
                    per_env,
                    uses: Vec::new(),
                    has_default: false,
                });
            }
        }
        if active_is_nlog
            && let Some(doc) = self.active_doc_mut()
            && doc.hints != hints
        {
            doc.hints = hints;
            doc.apply_diagnostics(cx);
        }
        self.sources_view = Some(SourcesView {
            sources,
            rows,
            nlog: nlog_path,
            dir,
        });
    }
}

/// The hover note on an NLog reference: what it reads, from where, masked.
fn hint(sources: &Sources, lookup: &Lookup, per_env: &[Resolution], has_default: bool) -> String {
    let run = &per_env[0];
    let (env, from_web) = sources.running_environment();
    let env = if from_web {
        env
    } else {
        format!("{env}, assumed")
    };
    let mut out = format!("Reads {}", lookup.label());
    match run.winner {
        Some(w) => {
            let d = &sources.defs[w];
            let v = masked(&d.path, &d.value, true);
            out.push_str(&format!(
                "\n= {}\nfrom {} line {} ({env})",
                if v.is_empty() {
                    "(empty)".to_string()
                } else {
                    v
                },
                sources.file_label(w),
                d.line + 1
            ));
        }
        None if run.ambiguous => {
            out.push_str(&format!("\nset in several files ({env}):"));
            for &c in &run.candidates {
                out.push_str(&format!("\n· {}", nlog::place(sources, c)));
            }
        }
        None if run.only_in_web_config => out.push_str(
            "\nonly in web.config, which ConfigurationManager does not read in a .NET (Core) app (it reads App.dll.config): empty",
        ),
        None if has_default => out.push_str(&format!("\nnot set ({env}): its default= applies")),
        None => out.push_str(&format!("\nnot set ({env}): empty")),
    }
    // Only IConfiguration keys change with the environment.
    let layered = matches!(lookup, Lookup::Config(_));
    for r in per_env.iter().skip(1).filter(|_| layered) {
        let what = match r.winner {
            Some(w) => sources.file_label(w).to_string(),
            None if r.ambiguous => "several files".into(),
            None => "not set".into(),
        };
        out.push_str(&format!("\n{}: {what}", r.environment));
    }
    out
}

/// The "Across files" switch in the Keys panel's header.
pub(crate) fn toggle(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let view = ws.sources_view.as_ref()?;
    if view.rows.is_empty() {
        return None;
    }
    let label = format!("Across files ({})", view.rows.len());
    Some(
        Button::new("keys-sources")
            .label(label)
            .xsmall()
            .ghost()
            .selected(ws.keys_sources)
            .tooltip("Where each connection string and setting NLog reads is defined, which file wins per environment, and who uses it")
            .on_click(cx.listener(|this, _, _, cx| {
                this.keys_sources = !this.keys_sources;
                cx.notify();
            }))
            .into_any_element(),
    )
}

/// The cross-file list (instead of the key list).
pub(crate) fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    let Some(view) = &ws.sources_view else {
        return div().into_any_element();
    };
    let mask = ws.settings.mask_secrets;
    let s = &view.sources;
    let (env, from_web) = s.running_environment();
    let env_line = if from_web {
        format!("Runs as {env} (ASPNETCORE_ENVIRONMENT in web.config).")
    } else {
        format!(
            "Runs as {env}: assumed, web.config sets no ASPNETCORE_ENVIRONMENT (the server may)."
        )
    };
    let order = "Order: appsettings.json, appsettings.{Env}.json, then environment variables. Files the app adds itself (auth.json …) have no known place in it.";
    let mut list = v_flex().gap_2();
    for (i, row) in view.rows.iter().enumerate() {
        let mut envs = v_flex().gap_0p5();
        let layered = matches!(row.lookup, Lookup::Config(_));
        for (j, r) in row
            .per_env
            .iter()
            .enumerate()
            .filter(|(j, _)| layered || *j == 0)
        {
            let place = r
                .winner
                .map(|w| (s.files[s.defs[w].file].path.clone(), s.defs[w].line));
            let (status, color) = match r.winner {
                Some(w) => {
                    let d = &s.defs[w];
                    let v = masked(&d.path, &d.value, mask);
                    let v = if v.is_empty() {
                        "(empty)".to_string()
                    } else {
                        v
                    };
                    (
                        format!("{} line {}: {v}", s.file_label(w), d.line + 1),
                        if d.value.trim().is_empty() {
                            theme.warning
                        } else {
                            theme.foreground
                        },
                    )
                }
                None if r.ambiguous => (
                    format!(
                        "several files: {}",
                        r.candidates
                            .iter()
                            .map(|&c| nlog::place(s, c))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    theme.info,
                ),
                None if r.only_in_web_config => (
                    "only in web.config, which a .NET (Core) app does not read here".into(),
                    theme.warning,
                ),
                None if r.section => ("a section, not a value".into(), theme.warning),
                None if row.has_default => (
                    "not set (its default= applies)".into(),
                    theme.muted_foreground,
                ),
                None => (
                    "not set".into(),
                    if j == 0 { theme.danger } else { theme.warning },
                ),
            };
            envs = envs.child(
                h_flex()
                    .id(("src-env", i * 64 + j))
                    .gap_2()
                    .items_start()
                    .text_xs()
                    .when(place.is_some(), |el| {
                        el.cursor_pointer().hover(|s| s.bg(theme.sidebar_accent))
                    })
                    .when_some(place, |el, (file, line)| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.open_at(file.clone(), line, window, cx)
                        }))
                    })
                    .child(
                        div()
                            .w(px(84.))
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .child(if j == 0 {
                                format!("{} ▸", r.environment)
                            } else {
                                r.environment.clone()
                            }),
                    )
                    .child(div().flex_1().min_w_0().text_color(color).child(status)),
            );
        }
        let mut uses = v_flex().gap_0p5();
        for (k, u) in row.uses.iter().enumerate() {
            let (file, line) = (u.file.clone(), u.line);
            let name = u
                .file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            uses = uses.child(
                div()
                    .id(("src-use", i * 64 + k))
                    .text_xs()
                    .text_color(theme.link)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(format!(
                        "used by {name} line {}: {} · {}",
                        line + 1,
                        u.context,
                        u.text
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_at(file.clone(), line, window, cx)
                    })),
            );
        }
        list = list.child(
            v_flex()
                .gap_1()
                .p_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_sm()
                        .font_family(theme.mono_font_family.clone())
                        .child(row.lookup.label()),
                )
                .child(envs)
                .when(!row.uses.is_empty(), |el| el.child(uses)),
        );
    }
    let broken = s
        .broken
        .iter()
        .map(|(f, m)| {
            format!(
                "{} does not parse ({m}): its values are missing here.",
                s.files[*f].label
            )
        })
        .collect::<Vec<_>>();
    v_flex()
        .id("sources")
        .size_full()
        .overflow_y_scroll()
        .p_2()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(env_line),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(order),
        )
        .children(
            broken
                .into_iter()
                .map(|b| div().text_xs().text_color(theme.danger).child(b)),
        )
        .when_some(view.nlog.clone(), |el, p| {
            el.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!(
                        "NLog: {}",
                        p.strip_prefix(&view.dir).unwrap_or(&p).display()
                    )),
            )
        })
        .child(list)
        .into_any_element()
}

/// Probe output (`NOTEPADPRO_PROBE_PRINT_SOURCES`): the active file's
/// problems, hover notes and cross-file rows, values masked.
pub(crate) fn probe_print(ws: &Workspace) {
    let Some(doc) = ws.active_doc() else { return };
    println!("file={}", doc.file_name());
    for i in doc.report.iter().flat_map(|r| &r.issues) {
        println!("issue {:?} line {}: {}", i.severity, i.line + 1, i.message);
    }
    for (r, h) in &doc.hints {
        println!("hint @{}: {}", r.start, h.replace('\n', " | "));
    }
    if let Some(v) = &ws.sources_view {
        for row in &v.rows {
            let envs: Vec<String> = row
                .per_env
                .iter()
                .map(|r| {
                    let w = r.winner.map(|w| v.sources.file_label(w).to_string());
                    format!("{}={}", r.environment, w.unwrap_or_else(|| "-".into()))
                })
                .collect();
            println!(
                "row {} [{}] uses={}",
                row.lookup.label(),
                envs.join(" "),
                row.uses.len()
            );
        }
    }
}
