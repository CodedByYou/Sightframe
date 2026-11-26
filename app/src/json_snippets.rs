//! Quick typing.
//!
//! * JSON: Tab after a `,` or `{` that ends a line in an object starts the
//!   next key (`"|": `), and Tab inside a key jumps to its value
//!   (`np_formats::json_tab`). A grey hint shows the new key line first.
//! * web.config: `.put`, `.https`, `.spa`, … on a line of its own
//!   (`np_formats::webconfig_cmd`). Typing the `.` opens the list; Tab or
//!   picking one writes what IIS needs and removes the line.
//!
//! Small files only: each use reads the whole text.

use std::rc::Rc;

use gpui_base::input::TabEdit;
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt as _};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit, Documentation,
    InlineCompletionContext, InlineCompletionItem, InlineCompletionResponse, TextEdit,
};
use np_core::FileKind;

use crate::workspace::Workspace;

/// Larger files keep the plain Tab.
pub const MAX_BYTES: usize = 1024 * 1024;

/// What the editor of a document has on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    Json,
    WebConfig,
}

fn json_action(rope: &Rope, selection: std::ops::Range<usize>) -> Option<np_formats::json_tab::TabEdit> {
    if rope.len() > MAX_BYTES {
        return None;
    }
    np_formats::json_tab::tab_action(&rope.to_string(), selection)
}

/// Tab in a web.config: in an empty file, `!core` (or `!webconfig`, which
/// picks from what is in the folder) writes a template; on a command line,
/// run the command it names (a whole name, or the start of exactly one).
fn webconfig_tab(dir: Option<&std::path::Path>, rope: &Rope, selection: std::ops::Range<usize>) -> Option<TabEdit> {
    use np_formats::webconfig_cmd as cmd;
    if rope.len() > MAX_BYTES || !selection.is_empty() {
        return None;
    }
    let text = rope.to_string();
    if let Some((all, typed)) = cmd::template_typed(&text) {
        let found = cmd::template_choices(&typed);
        let (template, app) = match found.iter().find(|t| t.name == typed).or(if found.len() == 1 { found.first() } else { None }) {
            Some(t) => (t.template, guess(dir).1),
            None if !found.is_empty() => guess(dir),
            None => return None,
        };
        let body = cmd::template(template, app.as_deref(), newline(&text));
        let caret = body.len();
        return Some(TabEdit { range: all, text: body, caret });
    }
    let (line, typed) = cmd::typed_at(&text, selection.end)?;
    let found = cmd::choices(&typed);
    let choice = found.iter().find(|c| c.label[1..] == *typed).or(if found.len() == 1 { found.first() } else { None })?;
    let a = cmd::run(&text, &choice.key, line).ok()?;
    Some(TabEdit { range: a.range, text: a.replacement, caret: a.caret })
}

/// The line ending a template gets: the file's, or the platform's.
fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") || (!text.contains('\n') && cfg!(windows)) { "\r\n" } else { "\n" }
}

/// Which template fits the folder a web.config is in, and the ASP.NET Core
/// app's name: a `*.runtimeconfig.json` is ASP.NET Core (`Contoso.Api`), a
/// `bin` folder classic ASP.NET, an `index.html` next to script bundles a
/// single-page app, any other `index.html` a static site.
pub fn guess(dir: Option<&std::path::Path>) -> (np_formats::webconfig_cmd::Template, Option<String>) {
    use np_formats::webconfig_cmd::Template;
    let Some(entries) = dir.and_then(|d| std::fs::read_dir(d).ok()) else {
        return (Template::Core, None);
    };
    let names: Vec<String> = entries.flatten().take(5000).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let lower = |n: &String| n.to_ascii_lowercase();
    if let Some(app) = names.iter().find_map(|n| n.strip_suffix(".runtimeconfig.json").map(str::to_string)) {
        return (Template::Core, Some(app));
    }
    if names.iter().any(|n| lower(n) == "bin") {
        return (Template::Framework, None);
    }
    if names.iter().any(|n| lower(n) == "index.html") {
        let bundles = names.iter().any(|n| {
            let n = lower(n);
            n.ends_with(".js") && (n.starts_with("main") || n.starts_with("index") || n.starts_with("polyfills"))
        });
        return (if bundles { Template::Spa } else { Template::Static }, None);
    }
    (Template::Core, None)
}

/// Turn the snippets on for the active document, or off. Runs every frame;
/// only acts on a change.
pub fn sync(ws: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let (json_on, web_on) = (ws.settings.json_snippets, ws.settings.webconfig_commands);
    let Some(doc) = ws.active_doc_mut() else { return };
    let small = doc.editor.read(cx).text().len() <= MAX_BYTES;
    let web_config = doc
        .path
        .as_deref()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("web.config"));
    let want = match doc.kind {
        FileKind::Json if json_on && small => Mode::Json,
        FileKind::Xml if web_on && small && web_config => Mode::WebConfig,
        _ => Mode::Off,
    };
    if want == doc.snippets {
        return;
    }
    doc.snippets = want;
    let dir = doc.path.as_deref().and_then(|p| p.parent()).map(|p| p.to_path_buf());
    doc.editor.update(cx, |state, cx| {
        // An empty web.config says how to start one.
        let placeholder = if want == Mode::WebConfig {
            "Type ! for a web.config template"
        } else {
            ""
        };
        state.set_placeholder(placeholder, window, cx);
        match want {
        Mode::Json => {
            state.set_tab_handler(Some(Rc::new(|rope: &Rope, selection| {
                json_action(rope, selection).map(|e| TabEdit { range: e.range, text: e.text, caret: e.caret })
            })));
            state.lsp_mut().completion_provider = Some(Rc::new(KeyHint));
        }
        Mode::WebConfig => {
            let d = dir.clone();
            state.set_tab_handler(Some(Rc::new(move |rope: &Rope, selection| webconfig_tab(d.as_deref(), rope, selection))));
            state.lsp_mut().completion_provider = Some(Rc::new(WebConfigCommands { dir }));
        }
        Mode::Off => {
            state.set_tab_handler(None);
            state.lsp_mut().completion_provider = None;
        }
        }
    });
}

/// One cheat-sheet row: what to type, what it is, what to know.
type CheatRow = (String, String, String);

impl Workspace {
    /// *web.config Commands…*: every command and template, with what it
    /// does, and how to type them.
    pub(crate) fn webconfig_cheatsheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
        use np_formats::webconfig_cmd as cmd;
        // (heading, rows of (typed, title, note)).
        let mut sections: Vec<(&'static str, Vec<CheatRow>)> = Vec::new();
        let mut commands: Vec<CheatRow> =
            cmd::COMMANDS.iter().map(|c| (format!(".{}", c.name), c.title.to_string(), c.note.to_string())).collect();
        commands.push((
            ".mp4.mime".into(),
            "MIME type for any file type".into(),
            "Extensions, then .mime: .mp4.mime, .mp4.webm.mime, .apk.mime. Known types get theirs (video/mp4); others get application/octet-stream.".into(),
        ));
        commands.push((
            ".exclude.swagger".into(),
            "Single-page app: leave a path to the app".into(),
            "After .spa: /swagger (and everything under it) is not answered with index.html. Any path: .exclude.hangfire, .exclude.api/v2. /api/ is left alone already.".into(),
        ));
        sections.push(("Commands", commands));
        let mut templates = vec![(
            "!webconfig".to_string(),
            "The template that fits the folder".to_string(),
            "*.runtimeconfig.json: ASP.NET Core with its .dll; bin: .NET Framework; index.html: static site or single-page app.".to_string(),
        )];
        templates.extend(cmd::TEMPLATES.iter().map(|t| (format!("!{}", t.name), t.title.to_string(), t.note.to_string())));
        sections.push(("New file (an empty web.config)", templates));
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = cx.theme();
            let mut list = v_flex().gap_0p5().child(div().text_sm().text_color(theme.muted_foreground).child(
                "In a web.config: type . on a line of its own for the list, or the whole command and Tab. A command adds only what is missing and removes its line; Undo takes it back.",
            ));
            for (heading, rows) in &sections {
                list = list.child(
                    div().pt_2().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted_foreground).child(*heading),
                );
                for (name, title, note) in rows {
                    list = list.child(
                        h_flex()
                            .gap_3()
                            .items_start()
                            .py_1()
                            .child(
                                div()
                                    .w(px(130.))
                                    .flex_shrink_0()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_color(theme.primary)
                                    .child(name.clone()),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().child(title.clone()))
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(note.clone())),
                            ),
                    );
                }
            }
            dialog
                .title("web.config commands")
                .w(px(640.))
                .child(div().id("wc-cheats").max_h(px(560.)).overflow_y_scroll().child(list))
        });
    }
}

/// Offers no completion list; its inline suggestion is the key line Tab
/// would insert, so the shortcut can be seen.
struct KeyHint;

impl CompletionProvider for KeyHint {
    fn completions(
        &self,
        _text: &Rope,
        _offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        Task::ready(Ok(CompletionResponse::Array(Vec::new())))
    }

    fn inline_completion(
        &self,
        rope: &Rope,
        offset: usize,
        _trigger: InlineCompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<InlineCompletionResponse>> {
        let items = json_action(rope, offset..offset)
            .filter(|e| e.range == (offset..offset) && e.text.ends_with("\"\": "))
            .map(|e| InlineCompletionItem {
                insert_text: e.text,
                filter_text: None,
                range: None,
                command: None,
                insert_text_format: None,
            })
            .into_iter()
            .collect();
        Task::ready(Ok(InlineCompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, _new_text: &str, _cx: &mut App) -> bool {
        false
    }
}

/// The web.config commands, as a completion list opened by `.` on a line
/// of its own. Picking one replaces the changed span of the file (the
/// command line's removal included) in one edit.
struct WebConfigCommands {
    /// The folder of the web.config, for `!webconfig`'s guess.
    dir: Option<std::path::PathBuf>,
}

impl CompletionProvider for WebConfigCommands {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        use np_formats::webconfig_cmd as cmd;
        let mut items = Vec::new();
        let edit = |range: std::ops::Range<usize>, new_text: String| {
            let range = lsp_types::Range { start: rope.offset_to_position(range.start), end: rope.offset_to_position(range.end) };
            Some(CompletionTextEdit::Edit(TextEdit { range, new_text }))
        };
        if rope.len() <= MAX_BYTES {
            let text = rope.to_string();
            if let Some((all, typed)) = cmd::template_typed(&text) {
                // An empty file: the templates, the folder's best guess first.
                let (best, app) = guess(self.dir.as_deref());
                let mut list = cmd::template_choices(&typed);
                list.sort_by_key(|t| t.template != best);
                for t in list {
                    let body = cmd::template(t.template, app.as_deref(), newline(&text));
                    let hint = if t.template == best && self.dir.is_some() { " (fits this folder)" } else { "" };
                    items.push(CompletionItem {
                        label: format!("!{}", t.name),
                        kind: Some(CompletionItemKind::SNIPPET),
                        detail: Some(format!("{}{hint}", t.title)),
                        documentation: Some(Documentation::String(t.note.to_string())),
                        filter_text: Some(format!("!{}", t.name)),
                        text_edit: edit(all.clone(), body),
                        ..Default::default()
                    });
                }
            } else if let Some((line, typed)) = cmd::typed_at(&text, offset) {
                for c in cmd::choices(&typed) {
                    let Ok(a) = cmd::run(&text, &c.key, line.clone()) else { continue };
                    let detail = if a.changed { c.title.clone() } else { format!("{} (already done)", c.title) };
                    items.push(CompletionItem {
                        label: c.label.clone(),
                        kind: Some(CompletionItemKind::SNIPPET),
                        detail: Some(detail),
                        documentation: Some(Documentation::String(c.note.clone())),
                        filter_text: Some(c.label.clone()),
                        text_edit: edit(a.range, a.replacement),
                        ..Default::default()
                    });
                }
                // How to write the open-ended ones, at the end of the list:
                // picking one types an example to change.
                let line_text = &text[line.clone()];
                let indent: String = line_text.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                let end = if line_text.ends_with('\n') { line.end - 1 } else { line.end };
                if typed.is_empty() || (!typed.contains('.') && "exclude".starts_with(&typed)) {
                    items.push(CompletionItem {
                        label: ".exclude.<path>".into(),
                        kind: Some(CompletionItemKind::TEXT),
                        detail: Some("Single-page app: leave a path to the app, e.g. .exclude.swagger".into()),
                        documentation: Some(Documentation::String(
                            "After .spa: .exclude.swagger adds a condition so /swagger (and everything under it) is not answered with index.html. Nested paths too: .exclude.api/v2. /api/ is left alone already. Picking this row types .exclude.swagger to start from.".into(),
                        )),
                        filter_text: Some(".exclude".into()),
                        text_edit: edit(line.start..end, format!("{indent}.exclude.swagger")),
                        ..Default::default()
                    });
                }
                if typed.is_empty() {
                    items.push(CompletionItem {
                        label: ".<ext>.mime".into(),
                        kind: Some(CompletionItemKind::TEXT),
                        detail: Some("MIME type for any file type: .mp4.mime, .mp4.webm.mime".into()),
                        documentation: Some(Documentation::String(
                            "Type the extensions, then .mime, then Tab: .mp4.mime adds <remove fileExtension=\".mp4\" /> and <mimeMap fileExtension=\".mp4\" mimeType=\"video/mp4\" />. Several at once: .mp4.webm.mime. Picking this row types .mp4.mime to start from.".into(),
                        )),
                        filter_text: Some(".mime".into()),
                        text_edit: edit(line.start..end, format!("{indent}.mp4.mime")),
                        ..Default::default()
                    });
                }
            }
        }
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text == "." || new_text == "!"
    }
}
