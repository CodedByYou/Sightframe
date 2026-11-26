//! Connection strings: an editor with one row per setting (quoted only
//! when needed, escaped for the file it goes into, problems explained as
//! you type), and a small library of saved connections to reuse across
//! projects. Saved connections never keep passwords or keys.

use std::ops::Range;
use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_core::FileKind;
use np_formats::Severity;
use np_formats::connstr;
use serde::{Deserialize, Serialize};

use crate::workspace::Workspace;

// ----- Saved connections ------------------------------------------------------------

/// A connection kept for reuse. Secrets are stored empty (`Password=""`)
/// and filled in from the file, or by hand, when it is used.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub name: String,
    pub text: String,
}

fn library_path() -> Option<PathBuf> {
    np_core::app_dir(np_core::AppDir::Config).map(|d| d.join("connections.json"))
}

pub fn load_library() -> Vec<Saved> {
    library_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_library(items: &[Saved]) -> Result<(), String> {
    // Probe runs leave the user's files alone (a portable folder next to
    // the test build is fine: it is the probe's own).
    if crate::workspace::probe_mode() && np_core::portable_root().is_none() {
        return Ok(());
    }
    let path = library_path().ok_or("No folder for app settings")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(items).map_err(|e| e.to_string())?;
    np_core::save_atomic(
        &path,
        &text,
        np_core::TextEncoding::Utf8,
        np_core::LineEnding::Lf,
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// ----- The editor -------------------------------------------------------------------

/// Where the edited string goes.
#[derive(Clone)]
enum Target {
    /// An existing value: replace `raw` at `span` (checked before writing).
    Existing {
        doc: u64,
        path: String,
        span: Range<usize>,
        raw: String,
    },
    /// A new `ConnectionStrings` entry in the file.
    New { doc: u64 },
}

struct Row {
    input: Entity<InputState>,
}

pub struct ConnEditor {
    ws: WeakEntity<Workspace>,
    target: Target,
    container: FileKind,
    /// The whole string as it will be written (before the file's escaping).
    text: String,
    original: String,
    /// Entity Framework: the part holding the SQL connection, whose
    /// settings are the rows.
    inner: Option<usize>,
    rows: Vec<Row>,
    new_key: Entity<InputState>,
    name: Entity<InputState>,
    save_name: Entity<InputState>,
    saving: bool,
    mask: bool,
    note: Option<(bool, String)>,
    library: Vec<Saved>,
    /// The reachability test: not run (`None`), running (`Some(None)`), done.
    test: Option<Option<Vec<Reached>>>,
    _subs: Vec<Subscription>,
}

/// One result of *Test connection* (a few per test: size does not matter).
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
enum Reached {
    /// Nothing to reach over the network, and why (local, a DSN, …).
    Note(String),
    Endpoint {
        ep: np_formats::endpoints::Endpoint,
        check: np_services::net::Check,
        tls: Option<np_services::net::Tls>,
    },
}

/// Where the string connects, checked from this machine: names resolved,
/// ports tried (a few seconds at most each, all at once), certificates of
/// TLS ports looked at. Never logs in: no password is sent anywhere.
fn reach_test(text: &str) -> Vec<Reached> {
    use np_formats::endpoints::{Reach, reach};
    match reach(text) {
        Reach::Local(why) => vec![Reached::Note(format!("{why}: nothing to reach over the network."))],
        Reach::Unknown(why) => vec![Reached::Note(why)],
        Reach::Network(eps) => std::thread::scope(|scope| {
            let handles: Vec<_> = eps
                .into_iter()
                .map(|ep| {
                    scope.spawn(move || {
                        let check = np_services::net::check(&ep.host, ep.port, std::time::Duration::from_secs(4));
                        let open = check.tcp.as_ref().is_some_and(|t| t.is_open());
                        let tls = match (ep.tls && open, ep.port) {
                            (true, Some(port)) => np_services::net::tls(&ep.host, port),
                            _ => None,
                        };
                        Reached::Endpoint { ep, check, tls }
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        }),
    }
}

/// The connection's name from its key path: `ConnectionStrings:Main`,
/// `…/add[@name=Main]/@connectionString` → `Main`.
pub fn display_name(path: &str) -> String {
    if let Some(i) = path.find("[@name=") {
        let rest = &path[i + 7..];
        return rest[..rest.find(']').unwrap_or(rest.len())].to_string();
    }
    path.rsplit([':', '/']).next().unwrap_or(path).trim_start_matches('@').to_string()
}

fn encode(container: FileKind, s: &str) -> String {
    match container {
        FileKind::Xml => format!("\"{}\"", connstr::xml_attr(s)),
        _ => connstr::json_string(s),
    }
}

const SQL_SUGGESTIONS: &[&str] = &[
    "Server",
    "Database",
    "User ID",
    "Password",
    "Integrated Security",
    "Encrypt",
    "Trust Server Certificate",
    "Application Name",
    "Connect Timeout",
    "Multiple Active Result Sets",
];

impl ConnEditor {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ws: WeakEntity<Workspace>,
        target: Target,
        container: FileKind,
        text: String,
        name: String,
        mask: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let new_key = cx.new(|cx| InputState::new(window, cx).placeholder("Other setting"));
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name, e.g. Main"));
        name_input.update(cx, |s, cx| s.set_value(name, window, cx));
        let save_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Save as, e.g. Reports (prod)"));
        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&new_key, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.add_other(window, cx);
            }
        }));
        subs.push(cx.subscribe_in(&save_name, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.save_to_library(window, cx);
            }
        }));
        subs.push(cx.subscribe(&name_input, |_, _, _: &InputEvent, cx| cx.notify()));
        let mut this = Self {
            ws,
            target,
            container,
            original: text.clone(),
            text,
            inner: None,
            rows: Vec::new(),
            new_key,
            name: name_input,
            save_name,
            saving: false,
            mask,
            note: None,
            library: load_library(),
            test: None,
            _subs: subs,
        };
        this.rebuild(window, cx);
        this
    }

    /// The settings shown as rows (the inner SQL connection for EF).
    fn fields(&self) -> String {
        match self.inner {
            Some(i) => connstr::parse(&self.text)
                .parts
                .get(i)
                .map(|p| p.value.clone())
                .unwrap_or_default(),
            None => self.text.clone(),
        }
    }

    fn set_fields(&mut self, f: String) {
        match self.inner {
            Some(i) => {
                if let Some(t) = connstr::set_value(&self.text, i, &f) {
                    self.text = t;
                }
            }
            None => self.text = f,
        }
    }

    /// New inputs for the current settings (after a change of shape).
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let outer = connstr::parse(&self.text);
        self.inner = (connstr::kind(&outer) == connstr::Kind::EntityFramework)
            .then(|| {
                outer
                    .parts
                    .iter()
                    .position(|p| connstr::norm(&p.key) == "providerconnectionstring")
            })
            .flatten();
        let fields = connstr::parse(&self.fields());
        self.rows.clear();
        self._subs.truncate(3);
        for (i, p) in fields.parts.iter().enumerate() {
            let secret = connstr::is_secret_key(&p.key);
            let mask = self.mask;
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(secret && mask)
                    .placeholder(if secret { "Not set" } else { "" })
            });
            input.update(cx, |s, cx| s.set_value(p.value.clone(), window, cx));
            self._subs.push(cx.subscribe_in(
                &input,
                window,
                move |this, input, ev: &InputEvent, _, cx| {
                    if let InputEvent::Change = ev {
                        let v = input.read(cx).value().to_string();
                        let f = this.fields();
                        let current = connstr::parse(&f).parts.get(i).map(|p| p.value.clone());
                        if current.as_deref() != Some(v.as_str())
                            && let Some(t) = connstr::set_value(&f, i, &v)
                        {
                            this.set_fields(t);
                            cx.notify();
                        }
                    }
                },
            ));
            self.rows.push(Row { input });
        }
        cx.notify();
    }

    fn add(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(problem) = connstr::key_problem(key) {
            self.note = Some((true, problem.to_string()));
            cx.notify();
            return;
        }
        let f = connstr::append(&self.fields(), key, "");
        self.set_fields(f);
        self.note = None;
        self.rebuild(window, cx);
        if let Some(r) = self.rows.last() {
            r.input.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    fn add_other(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.new_key.read(cx).value().trim().to_string();
        if key.is_empty() {
            return;
        }
        self.new_key.update(cx, |s, cx| s.set_value("", window, cx));
        self.add(&key, window, cx);
    }

    fn remove(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = connstr::remove(&self.fields(), i) {
            self.set_fields(f);
            self.rebuild(window, cx);
        }
    }

    fn fix_stray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((f, _)) = connstr::join_stray(&self.fields()) {
            self.set_fields(f);
            self.rebuild(window, cx);
        }
    }

    fn load(&mut self, saved: &Saved, window: &mut Window, cx: &mut Context<Self>) {
        self.text = connstr::fill_secrets(&saved.text, &self.text);
        self.note = Some((
            false,
            format!("Loaded “{}”. Passwords and keys are never saved: fill in any that are empty.", saved.name),
        ));
        self.rebuild(window, cx);
    }

    fn save_to_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.save_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.note = Some((true, "Give the saved connection a name".into()));
            cx.notify();
            return;
        }
        let Some(text) = connstr::strip_secrets(&self.text) else {
            self.note = Some((true, "Fix the problems first: it can't be read safely yet".into()));
            cx.notify();
            return;
        };
        let mut items = load_library();
        items.retain(|s| !s.name.eq_ignore_ascii_case(&name));
        items.push(Saved { name: name.clone(), text });
        items.sort_by_key(|s| s.name.to_lowercase());
        self.note = Some(match save_library(&items) {
            Ok(()) => (false, format!("Saved “{name}” (without passwords or keys).")),
            Err(e) => (true, format!("Could not save: {e}")),
        });
        self.library = items;
        self.saving = false;
        self.save_name.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.ws.upgrade() else { return };
        let result = ws.update(cx, |ws, cx| -> Result<String, String> {
            let (doc_id, new_text, done) = match &self.target {
                Target::Existing { doc, path, span, raw } => {
                    let d = ws.doc(*doc).ok_or("The file was closed")?;
                    let text = d.text(cx);
                    if text.get(span.clone()) != Some(raw.as_str()) {
                        return Err(
                            "The file changed while this was open. Close this and open it again.".into(),
                        );
                    }
                    let new = format!(
                        "{}{}{}",
                        &text[..span.start],
                        match self.container {
                            FileKind::Xml => connstr::xml_attr(&self.text),
                            _ => connstr::json_string(&self.text),
                        },
                        &text[span.end..]
                    );
                    (*doc, new, format!("Updated {}", display_name(path)))
                }
                Target::New { doc } => {
                    let name = self.name.read(cx).value().trim().to_string();
                    if name.is_empty() {
                        return Err("Give the connection string a name".into());
                    }
                    let d = ws.doc(*doc).ok_or("The file was closed")?;
                    let text = d.text(cx);
                    let new = match self.container {
                        FileKind::Xml => connstr::xml_add(&text, &name, &self.text)?,
                        _ => connstr::json_add(&text, &name, &self.text)?,
                    };
                    (*doc, new, format!("Added {name}"))
                }
            };
            let d = ws.doc(doc_id).ok_or("The file was closed")?;
            crate::find::replace_whole_text(d, new_text, window, cx);
            Ok(format!("{done}. Save to keep it, or Undo."))
        });
        match result {
            Ok(msg) => {
                window.close_dialog(cx);
                ws.update(cx, |ws, cx| ws.notify_info(msg, window, cx));
            }
            Err(e) => {
                self.note = Some((true, e));
                cx.notify();
            }
        }
    }

    fn copy_menu_items(&self, name: String) -> Vec<(&'static str, String)> {
        let s = self.text.clone();
        vec![
            ("Connection string", s.clone()),
            ("As a JSON value", connstr::json_string(&s)),
            ("As an XML attribute value", connstr::xml_attr(&s)),
            (
                "As an environment variable (ConnectionStrings__Name)",
                format!("ConnectionStrings__{name}={s}"),
            ),
        ]
    }
}

impl ConnEditor {
    fn run_test(&mut self, cx: &mut Context<Self>) {
        self.test = Some(None);
        let text = self.text.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let results = cx.background_spawn(async move { reach_test(&text) }).await;
            let _ = this.update(cx, |this, cx| {
                this.test = Some(Some(results));
                cx.notify();
            });
        })
        .detach();
    }

    /// The results of *Test connection*.
    fn test_section(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use np_services::net::{Level, Tcp};
        let theme = cx.theme().clone();
        let results = self.test.as_ref()?;
        let line = |color: Hsla, icon: IconName, text: String| {
            h_flex()
                .gap_1p5()
                .items_start()
                .text_xs()
                .child(div().pt(px(2.)).child(Icon::new(icon).xsmall().text_color(color)))
                .child(div().min_w_0().child(text))
        };
        let ok = |good: bool| if good { (theme.success, IconName::CircleCheck) } else { (theme.danger, IconName::CircleX) };
        let mut list = v_flex().gap_2();
        match results {
            None => list = list.child(div().text_xs().text_color(theme.muted_foreground).child("Testing\u{2026}")),
            Some(results) => {
                for r in results {
                    match r {
                        Reached::Note(n) => list = list.child(div().text_xs().text_color(theme.muted_foreground).child(n.clone())),
                        Reached::Endpoint { ep, check, tls } => {
                            let mut block = v_flex().gap_0p5().child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(match ep.port {
                                        Some(p) => format!("{}:{p} \u{b7} {}", ep.host, ep.what),
                                        None => format!("{} \u{b7} {}", ep.host, ep.what),
                                    }),
                            );
                            block = match &check.addresses {
                                Ok(ips) => {
                                    let (c, i) = ok(true);
                                    let shown: Vec<String> = ips.iter().take(4).map(|a| a.to_string()).collect();
                                    block.child(line(c, i, format!("Resolves to {}", shown.join(", "))))
                                }
                                Err(e) => {
                                    let (c, i) = ok(false);
                                    block.child(line(c, i, format!("{} {e}: check the name, and this server's DNS (or hosts file)", ep.host)))
                                }
                            };
                            if let (Some(t), Some(port)) = (&check.tcp, ep.port) {
                                let (c, i) = match t {
                                    Tcp::Open { .. } => ok(true),
                                    Tcp::TimedOut { .. } => (theme.warning, IconName::TriangleAlert),
                                    _ => ok(false),
                                };
                                block = block.child(line(c, i, t.describe(port)));
                            }
                            if let Some(n) = &ep.note {
                                block = block.child(div().text_xs().text_color(theme.muted_foreground).child(n.clone()));
                            }
                            match tls {
                                Some(t) => {
                                    for (level, text) in np_services::net::explain(t, &ep.host) {
                                        let (c, i) = match level {
                                            Level::Ok => ok(true),
                                            Level::Warning => (theme.warning, IconName::TriangleAlert),
                                            Level::Error => ok(false),
                                        };
                                        block = block.child(line(c, i, text));
                                    }
                                }
                                None if ep.tls && check.tcp.as_ref().is_some_and(|t| t.is_open()) && !cfg!(windows) => {
                                    block = block.child(div().text_xs().text_color(theme.muted_foreground).child(
                                        "The certificate check runs on Windows: it uses .NET, as the apps do.",
                                    ));
                                }
                                None => {}
                            }
                            list = list.child(block);
                        }
                    }
                }
            }
        }
        Some(
            v_flex()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("From this machine"))
                .child(div().text_xs().text_color(theme.muted_foreground).child(
                    "Names resolved and ports tried from here (no ping: it is often blocked), TLS certificates checked as .NET would. Nothing logs in: no password is sent.",
                ))
                .child(list)
                .into_any_element(),
        )
    }
}

impl Render for ConnEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let fields = self.fields();
        let parsed = connstr::parse(&fields);
        let kind = connstr::kind(&connstr::parse(&self.text));
        let test_section = self.test_section(cx);
        let findings = connstr::lint(&fields);
        let stray = connstr::join_stray(&fields).map(|(_, k)| k);
        let is_new = matches!(self.target, Target::New { .. });
        let yaml = self.container == FileKind::Yaml;
        let changed = is_new || self.text != self.original;
        let name = if is_new {
            self.name.read(cx).value().to_string()
        } else if let Target::Existing { path, .. } = &self.target {
            display_name(path)
        } else {
            String::new()
        };

        // Which rows are overridden by a later one with the same setting.
        let ignored: Vec<bool> = parsed
            .parts
            .iter()
            .enumerate()
            .map(|(i, p)| {
                p.empty
                    || parsed.parts[i + 1..]
                        .iter()
                        .any(|q| connstr::same_key(&q.key, &p.key))
            })
            .collect();

        let mut rows = v_flex().gap_1();
        for (i, (p, row)) in parsed.parts.iter().zip(&self.rows).enumerate() {
            let secret = connstr::is_secret_key(&p.key);
            let label = match connstr::sql_server_key(&p.key) {
                Some(main) if matches!(kind, connstr::Kind::SqlServer | connstr::Kind::EntityFramework)
                    && connstr::norm(main) != connstr::norm(&p.key) =>
                {
                    format!("{} ({main})", p.key)
                }
                _ => p.key.clone(),
            };
            rows = rows.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(190.))
                            .flex_none()
                            .text_sm()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .when(ignored[i], |d| d.text_color(theme.muted_foreground).line_through())
                            .child(label),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.input)
                                .small()
                                .when(secret, |i| i.mask_toggle()),
                        ),
                    )
                    .child(
                        Button::new(("cs-remove", i))
                            .icon(IconName::Close)
                            .ghost()
                            .xsmall()
                            .tooltip("Remove this setting")
                            .on_click(cx.listener(move |this, _, window, cx| this.remove(i, window, cx))),
                    ),
            );
        }
        if parsed.parts.is_empty() {
            rows = rows.child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No settings yet: add them below, or load a saved connection."),
            );
        }

        // Suggestions for settings not there yet.
        let sqlish = matches!(kind, connstr::Kind::SqlServer | connstr::Kind::EntityFramework)
            || parsed.parts.is_empty();
        let mut chips = h_flex().gap_1().flex_wrap().items_center();
        if sqlish {
            for (i, k) in SQL_SUGGESTIONS
                .iter()
                .filter(|k| !parsed.parts.iter().any(|p| connstr::same_key(&p.key, k)))
                .enumerate()
            {
                let key = *k;
                chips = chips.child(
                    Button::new(("cs-add", i))
                        .label(key)
                        .icon(IconName::Plus)
                        .ghost()
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| this.add(key, window, cx))),
                );
            }
        }
        chips = chips.child(
            div()
                .w(px(170.))
                .child(Input::new(&self.new_key).small()),
        );

        // Problems, as you type.
        let mut problems = v_flex().gap_1();
        for f in &findings {
            let color = if f.severity == Severity::Error {
                theme.danger
            } else {
                theme.warning
            };
            problems = problems.child(
                h_flex()
                    .gap_1p5()
                    .items_start()
                    .child(
                        Icon::new(if f.severity == Severity::Error {
                            IconName::CircleX
                        } else {
                            IconName::TriangleAlert
                        })
                        .small()
                        .text_color(color),
                    )
                    .child(div().flex_1().min_w_0().text_xs().child(f.message.clone())),
            );
        }
        if let Some(key) = &stray {
            problems = problems.child(
                h_flex().child(
                    Button::new("cs-fix")
                        .label(format!("Put the {key} value in quotes"))
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.fix_stray(window, cx))),
                ),
            );
        }

        // What goes into the file.
        let shown = if self.mask {
            connstr::mask(&self.text).unwrap_or_else(|| self.text.clone())
        } else {
            self.text.clone()
        };
        let preview_label = match self.container {
            FileKind::Xml => "In web.config (XML)",
            FileKind::Yaml => "In YAML (copy it from here)",
            _ => "In the JSON file",
        };
        let preview = v_flex()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if self.mask {
                        format!("{preview_label}, passwords hidden:")
                    } else {
                        format!("{preview_label}:")
                    }),
            )
            .child(
                div()
                    .p_2()
                    .rounded(px(4.))
                    .bg(theme.muted)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .child(encode(self.container, &shown)),
            );

        // Saved connections and copy.
        let library = self.library.clone();
        let editor = cx.entity().downgrade();
        let saved_menu = Button::new("cs-saved")
            .label("Saved connections")
            .icon(IconName::ChevronDown)
            .ghost()
            .small()
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                if library.is_empty() {
                    menu = menu.label("Nothing saved yet");
                } else {
                    menu = menu.label("Use the settings of…");
                }
                for s in &library {
                    let (s, editor) = (s.clone(), editor.clone());
                    let summary = connstr::mask(&s.text).unwrap_or_default();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{}  —  {}", s.name, ellipsis(&summary, 60)))
                            .on_click(move |_, window, cx| {
                                let _ = editor.update(cx, |this, cx| this.load(&s, window, cx));
                            }),
                    );
                }
                let editor = editor.clone();
                menu.separator().item(
                    PopupMenuItem::new("Save this connection (without passwords)…").on_click(
                        move |_, window, cx| {
                            let _ = editor.update(cx, |this, cx| {
                                this.saving = true;
                                this.save_name.update(cx, |s, cx| s.focus(window, cx));
                                cx.notify();
                            });
                        },
                    ),
                )
            });
        let copies = self.copy_menu_items(if name.is_empty() { "Name".into() } else { name.clone() });
        let copy_menu = Button::new("cs-copy")
            .label("Copy")
            .icon(IconName::Copy)
            .ghost()
            .small()
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for (label, text) in &copies {
                    let text = text.clone();
                    menu = menu.item(PopupMenuItem::new(*label).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                    }));
                }
                menu
            });

        let heading = |t: &str| {
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted_foreground)
                .child(t.to_string())
        };

        v_flex()
            .gap_3()
            .w_full()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .px_1p5()
                            .rounded(px(3.))
                            .text_xs()
                            .bg(theme.muted)
                            .text_color(theme.muted_foreground)
                            .child(kind.label()),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cs-test")
                            .icon(IconName::Globe)
                            .label("Test connection")
                            .small()
                            .tooltip("Does the name resolve, is the port open, is the certificate accepted: from this machine, without logging in")
                            .disabled(matches!(self.test, Some(None)))
                            .on_click(cx.listener(|this, _, _, cx| this.run_test(cx))),
                    )
                    .child(saved_menu)
                    .child(copy_menu),
            )
            .when(is_new, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().w(px(190.)).text_sm().child("Name"))
                        .child(div().flex_1().child(Input::new(&self.name).small())),
                )
            })
            .when(self.saving, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().child(Input::new(&self.save_name).small()))
                        .child(
                            Button::new("cs-save")
                                .label("Save")
                                .small()
                                .on_click(cx.listener(|this, _, window, cx| this.save_to_library(window, cx))),
                        )
                        .child(
                            Button::new("cs-save-cancel")
                                .label("Cancel")
                                .ghost()
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.saving = false;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(v_flex().gap_1().child(heading("Settings")).child(rows))
            .child(chips)
            .when(!findings.is_empty() || stray.is_some(), |el| el.child(problems))
            .child(preview)
            .children(test_section)
            .when_some(self.note.clone(), |el, (error, text)| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(if error { theme.danger } else { theme.muted_foreground })
                        .child(text),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("cs-cancel")
                            .label("Cancel")
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .when(!yaml, |el| {
                        el.child(
                            Button::new("cs-apply")
                                .label(if is_new { "Add to file" } else { "Apply" })
                                .primary()
                                .disabled(!changed)
                                .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                        )
                    }),
            )
    }
}

fn ellipsis(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

// ----- Opening it -------------------------------------------------------------------

thread_local! {
    /// The editor opened last (probe runs drive it without clicks).
    static PROBE_EDITOR: std::cell::RefCell<Option<WeakEntity<ConnEditor>>> =
        const { std::cell::RefCell::new(None) };
}

/// Probe (`NOTEPADPRO_PROBE_CONNSTR=<key path or empty>`): open the editor;
/// with `NOTEPADPRO_PROBE_CONNSTR_SET="<row>=<value>"` type that value
/// into the row's field, with `…_FIX=1` press the quote fix, with
/// `…_APPLY=1` press Apply. Prints the resulting string.
pub(crate) fn probe_type(window: &mut Window, cx: &mut App) {
    let Some(editor) = PROBE_EDITOR.with(|p| p.borrow().clone()).and_then(|e| e.upgrade()) else {
        return;
    };
    if let Ok(spec) = std::env::var("NOTEPADPRO_PROBE_CONNSTR_SET")
        && let Some((i, v)) = spec.split_once('=')
        && let Ok(i) = i.parse::<usize>()
        && let Some(input) = editor.read(cx).rows.get(i).map(|r| r.input.clone())
    {
        // Through the field, as typing would.
        input.update(cx, |s, cx| s.replace_all(v.to_string(), window, cx));
    }
}

pub(crate) fn probe_drive(window: &mut Window, cx: &mut App) -> Option<String> {
    let editor = PROBE_EDITOR.with(|p| p.borrow().clone())?.upgrade()?;
    if let Ok(name) = std::env::var("NOTEPADPRO_PROBE_CONNSTR_SAVE") {
        editor.update(cx, |e, cx| {
            e.save_name.update(cx, |s, cx| s.set_value(name, window, cx));
            e.save_to_library(window, cx);
        });
    }
    if std::env::var_os("NOTEPADPRO_PROBE_CONNSTR_FIX").is_some() {
        editor.update(cx, |e, cx| e.fix_stray(window, cx));
    }
    // _TEST=1: press Test connection.
    if std::env::var_os("NOTEPADPRO_PROBE_CONNSTR_TEST").is_some() {
        editor.update(cx, |e, cx| e.run_test(cx));
    }
    let text = editor.read(cx).text.clone();
    if std::env::var_os("NOTEPADPRO_PROBE_CONNSTR_APPLY").is_some() {
        editor.update(cx, |e, cx| e.apply(window, cx));
    }
    Some(text)
}

impl Workspace {
    fn open_conn_editor(
        &mut self,
        target: Target,
        container: FileKind,
        text: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws = cx.entity().downgrade();
        let mask = self.settings.mask_secrets;
        let title = match &target {
            Target::Existing { path, .. } => format!("Connection string: {}", display_name(path)),
            Target::New { .. } => "Add a connection string".to_string(),
        };
        let editor = cx.new(|cx| ConnEditor::new(ws, target, container, text, name, mask, window, cx));
        PROBE_EDITOR.with(|p| *p.borrow_mut() = Some(editor.downgrade()));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(title.clone()).w(px(680.)).child(editor.clone())
        });
    }

    /// Edit the connection string at `path`, or the one at the cursor; with
    /// several and none at the cursor, ask which.
    pub(crate) fn edit_connection_string(
        &mut self,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_doc() else { return };
        let kind = doc.kind;
        if !matches!(kind, FileKind::Json | FileKind::Xml | FileKind::Yaml) {
            self.notify_info(
                "Connection strings are edited in JSON, XML (web.config) and YAML files.",
                window,
                cx,
            );
            return;
        }
        let doc_id = doc.id;
        let text = doc.text(cx);
        let entries = if doc.entries.is_empty() {
            match kind {
                FileKind::Json => np_formats::json::flatten(&text).unwrap_or_default(),
                FileKind::Xml => np_formats::xml::flatten(&text).unwrap_or_default(),
                _ => np_formats::yaml::flatten(&text).unwrap_or_default(),
            }
        } else {
            doc.entries.clone()
        };
        let cursor = doc.editor.read(cx).cursor();
        let found: Vec<_> = entries
            .into_iter()
            .filter(|e| connstr::looks_like(&e.path, &e.value))
            .collect();
        let pick = match &path {
            Some(p) => found.iter().find(|e| &e.path == p).cloned(),
            None => found
                .iter()
                .find(|e| e.span.start <= cursor && cursor <= e.span.end)
                .or_else(|| {
                    let line = text[..cursor.min(text.len())].matches('\n').count();
                    found.iter().find(|e| e.line == line)
                })
                .or_else(|| (found.len() == 1).then(|| &found[0]))
                .cloned(),
        };
        let Some(e) = pick else {
            if found.is_empty() {
                self.notify_info(
                    "No connection strings in this file. Edit › Add Connection String adds one.",
                    window,
                    cx,
                );
                return;
            }
            // Several: ask which.
            let ws = cx.entity();
            let mask = self.settings.mask_secrets;
            window.open_dialog(cx, move |dialog, _, cx| {
                let theme = cx.theme().clone();
                let mut list = v_flex().gap_0p5();
                for (i, e) in found.iter().enumerate() {
                    let (ws, p) = (ws.clone(), e.path.clone());
                    let shown = if mask {
                        np_diff::mask_value(&e.path, &e.value)
                    } else {
                        e.value.clone()
                    };
                    list = list.child(
                        v_flex()
                            .id(("cs-pick", i))
                            .px_2()
                            .py_1()
                            .rounded(px(4.))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.secondary))
                            .child(div().text_sm().child(display_name(&e.path)))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(shown),
                            )
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let p = p.clone();
                                ws.update(cx, |this, cx| {
                                    this.edit_connection_string(Some(p), window, cx)
                                });
                            }),
                    );
                }
                dialog.title("Which connection string?").w(px(560.)).child(list)
            });
            return;
        };
        if e.span.end <= e.span.start {
            self.notify_info("This value has no text in the file to replace.", window, cx);
            return;
        }
        let name = display_name(&e.path);
        self.open_conn_editor(
            Target::Existing {
                doc: doc_id,
                path: e.path.clone(),
                span: e.span.clone(),
                raw: e.raw.clone(),
            },
            kind,
            e.value.clone(),
            name,
            window,
            cx,
        );
    }

    /// Add a connection string to the current file (appsettings.json or
    /// web.config), optionally starting from a saved one.
    pub(crate) fn add_connection_string(
        &mut self,
        from: Option<Saved>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.active_doc() else {
            self.notify_info("Open appsettings.json or web.config first.", window, cx);
            return;
        };
        if !matches!(doc.kind, FileKind::Json | FileKind::Xml) {
            self.notify_info(
                "Connection strings are added to JSON (appsettings.json) or web.config files.",
                window,
                cx,
            );
            return;
        }
        let (doc_id, kind) = (doc.id, doc.kind);
        let (text, name) = match from {
            Some(s) => (s.text, s.name.split([' ', '(']).next().unwrap_or("").to_string()),
            None => (String::new(), String::new()),
        };
        self.open_conn_editor(Target::New { doc: doc_id }, kind, text, name, window, cx);
    }

    /// The saved connections: add one to this file, copy, or forget it.
    pub(crate) fn saved_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity();
        let can_add = self
            .active_doc()
            .is_some_and(|d| matches!(d.kind, FileKind::Json | FileKind::Xml));
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme().clone();
            let items = load_library();
            let mut list = v_flex().gap_1();
            if items.is_empty() {
                list = list.child(div().text_sm().text_color(theme.muted_foreground).child(
                    "Nothing saved yet. In a connection string's editor, choose Saved connections › Save this connection.",
                ));
            }
            for (i, s) in items.iter().enumerate() {
                let summary = connstr::mask(&s.text).unwrap_or_else(|| s.text.clone());
                let kind = connstr::kind(&connstr::parse(&s.text)).label();
                let (ws_add, saved) = (ws.clone(), s.clone());
                let name = s.name.clone();
                let copy = s.text.clone();
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .child(div().text_sm().child(s.name.clone()))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(kind),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .child(summary),
                                ),
                        )
                        .when(can_add, |el| {
                            el.child(
                                Button::new(("lib-add", i))
                                    .label("Add to this file…")
                                    .ghost()
                                    .xsmall()
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        let s = saved.clone();
                                        ws_add.update(cx, |this, cx| {
                                            this.add_connection_string(Some(s), window, cx)
                                        });
                                    }),
                            )
                        })
                        .child(
                            Button::new(("lib-copy", i))
                                .icon(IconName::Copy)
                                .ghost()
                                .xsmall()
                                .tooltip("Copy (passwords are empty)")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                                }),
                        )
                        .child(
                            Button::new(("lib-del", i))
                                .icon(IconName::Close)
                                .ghost()
                                .xsmall()
                                .tooltip("Forget it")
                                .on_click(move |_, window, _cx| {
                                    let mut items = load_library();
                                    items.retain(|s| s.name != name);
                                    let _ = save_library(&items);
                                    window.refresh();
                                }),
                        ),
                );
            }
            dialog
                .title("Saved connection strings")
                .w(px(620.))
                .child(
                    v_flex()
                        .gap_3()
                        .child(list)
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            "Kept on this computer without passwords or keys. Adding one to a file fills in the settings; type the password there.",
                        )),
                )
        });
    }
}
