//! Edit ▸ NLog Targets…: see what each NLog target writes, switch a
//! column off and back on, and add the fields it leaves out (exception
//! details, call site, request URL, trace id, server…) or fields of your
//! own. For a database target the INSERT and the parameters change
//! together. The logic is `np_formats::nlog_edit`; Apply is one undo step.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use np_formats::nlog_edit::{self, Editable, FIELDS, NewField, Plan, Shape};

use crate::workspace::Workspace;

pub struct NlogEditor {
    ws: WeakEntity<Workspace>,
    doc: u64,
    /// The text the targets were read from (Apply refuses if it changed).
    text: String,
    targets: Vec<Editable>,
    /// Index into `targets`.
    selected: usize,
    /// Built-in fields to add.
    picked: Vec<&'static str>,
    /// Fields of the user's own to add.
    custom: Vec<NewField>,
    /// Columns to switch: (name, on).
    switches: Vec<(String, bool)>,
    custom_name: Entity<InputState>,
    custom_layout: Entity<InputState>,
    note: Option<String>,
    _subs: Vec<Subscription>,
}

impl NlogEditor {
    fn pending(&self) -> bool {
        !(self.picked.is_empty() && self.custom.is_empty() && self.switches.is_empty())
    }

    /// Switches first, then the new fields, each on the result of the last.
    fn plan(&self) -> Option<Result<Plan, String>> {
        if !self.pending() {
            return None;
        }
        let t = self.targets.get(self.selected)?.target;
        let run = || -> Result<Plan, String> {
            let mut out = Plan {
                text: self.text.clone(),
                ..Default::default()
            };
            for (name, on) in &self.switches {
                let p = nlog_edit::set_enabled(&out.text, t, name, *on)?;
                out.changes.extend(p.changes);
                out.notes.extend(p.notes);
                out.text = p.text;
            }
            let mut fields: Vec<NewField> = Vec::new();
            if !self.picked.is_empty() {
                let present = nlog_edit::editable(&out.text)
                    .into_iter()
                    .find(|e| e.target == t)
                    .map(|e| e.present)
                    .unwrap_or_default();
                fields.extend(
                    FIELDS
                        .iter()
                        .filter(|f| self.picked.contains(&f.id) && !present.contains(&f.id))
                        .map(NewField::from),
                );
            }
            fields.extend(self.custom.iter().cloned());
            if !fields.is_empty() {
                let p = nlog_edit::add(&out.text, t, &fields)?;
                out.changes.extend(p.changes);
                out.notes.extend(p.notes);
                out.text = p.text;
            }
            Ok(out)
        };
        Some(run())
    }

    fn toggle(&mut self, id: &'static str, cx: &mut Context<Self>) {
        match self.picked.iter().position(|p| *p == id) {
            Some(i) => {
                self.picked.remove(i);
            }
            None => self.picked.push(id),
        }
        self.note = None;
        cx.notify();
    }

    /// Flip a column's switch (a second flip cancels the first).
    fn switch(&mut self, name: &str, on: bool, cx: &mut Context<Self>) {
        match self
            .switches
            .iter()
            .position(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            Some(i) => {
                self.switches.remove(i);
            }
            None => self.switches.push((name.to_string(), on)),
        }
        self.note = None;
        cx.notify();
    }

    fn add_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.custom_name.read(cx).value().to_string();
        let layout = self.custom_layout.read(cx).value().to_string();
        match nlog_edit::custom_field(&name, &layout, None) {
            Ok(f) => {
                self.custom
                    .retain(|c| !c.column.eq_ignore_ascii_case(&f.column));
                self.custom.push(f);
                self.note = None;
                self.custom_name
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.custom_layout
                    .update(cx, |s, cx| s.set_value("", window, cx));
            }
            Err(e) => self.note = Some(e),
        }
        cx.notify();
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        self.selected = i;
        self.picked.clear();
        self.custom.clear();
        self.switches.clear();
        self.note = None;
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(plan)) = self.plan() else { return };
        let Some(ws) = self.ws.upgrade() else { return };
        let label = self
            .targets
            .get(self.selected)
            .map(|t| t.label.clone())
            .unwrap_or_default();
        let n = plan.changes.len();
        let doc = self.doc;
        let original = self.text.clone();
        let result = ws.update(cx, |ws, cx| -> Result<(), String> {
            let d = ws.doc(doc).ok_or("The file was closed")?;
            if d.text(cx) != original {
                return Err(
                    "The file changed while this was open. Close this and open it again.".into(),
                );
            }
            crate::find::replace_whole_text(d, plan.text.clone(), window, cx);
            Ok(())
        });
        match result {
            Ok(()) => {
                window.close_dialog(cx);
                ws.update(cx, |ws, cx| {
                    ws.notify_info(
                        format!("Target {label}: {n} change(s). Save to keep them, or Undo."),
                        window,
                        cx,
                    )
                });
            }
            Err(e) => {
                self.note = Some(e);
                cx.notify();
            }
        }
    }
}

impl Render for NlogEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if self.targets.is_empty() {
            return v_flex()
                .gap_2()
                .child(div().text_sm().child(
                    "No File, Console, Database or JSON-layout targets in this file to add fields to.",
                ))
                .into_any_element();
        }
        let t = &self.targets[self.selected];
        let switchable = matches!(t.shape, Shape::Database { .. } | Shape::Json { .. });

        // Targets.
        let mut chips = h_flex().gap_1().flex_wrap();
        for (i, target) in self.targets.iter().enumerate() {
            chips = chips.child(
                Button::new(("nlog-target", i))
                    .label(target.label.clone())
                    .xsmall()
                    .ghost()
                    .selected(i == self.selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.select(i, cx))),
            );
        }

        // What it writes now: each column with its switch.
        let what = match &t.shape {
            Shape::Database { table, .. } => format!(
                "Writes to {} through {} parameter(s){}:",
                table.clone().unwrap_or_else(|| "a database".into()),
                t.columns.len(),
                if t.off.is_empty() {
                    String::new()
                } else {
                    format!(", {} off", t.off.len())
                }
            ),
            Shape::Json { .. } => format!("JSON with {} propert(ies):", t.columns.len()),
            Shape::Plain { layout: None } => "No layout: NLog's default, which is:".into(),
            Shape::Plain { .. } | Shape::PlainElement { .. } => "Its layout:".into(),
        };
        let rows: Vec<(String, String, bool)> = t
            .columns
            .iter()
            .map(|(n, l)| (n.clone(), l.clone(), true))
            .chain(
                t.off
                    .iter()
                    .map(|o| (o.name.clone(), o.layout.clone(), false)),
            )
            .collect();
        let mut current = v_flex().gap_0p5();
        for (k, (name, layout, on_now)) in rows.into_iter().enumerate() {
            let flipped = self
                .switches
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name));
            let on = on_now != flipped;
            let n2 = name.clone();
            current = current.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .when(switchable && !name.is_empty(), |el| {
                        el.child(
                            Switch::new(("nlog-col", k))
                                .checked(on)
                                .xsmall()
                                .tooltip(if on {
                                    "On: switch off to stop writing it (kept, to switch back on)"
                                } else {
                                    "Off: kept in a comment; switch on to write it again"
                                })
                                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                    this.switch(&n2, !on_now, cx)
                                })),
                        )
                    })
                    .when(!name.is_empty(), |el| {
                        el.child(
                            div()
                                .w(px(150.))
                                .flex_none()
                                .overflow_hidden()
                                .text_ellipsis()
                                .when(!on, |d| d.text_color(theme.muted_foreground).line_through())
                                .child(name.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(theme.muted_foreground)
                            .child(layout),
                    ),
            );
        }

        // Fields to add, by group.
        let mut groups = v_flex().gap_1p5();
        let mut group_names: Vec<&str> = Vec::new();
        for f in FIELDS {
            if !group_names.contains(&f.group) {
                group_names.push(f.group);
            }
        }
        for g in group_names {
            let mut row = h_flex().gap_1().flex_wrap().items_center().child(
                div()
                    .w(px(64.))
                    .flex_none()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(g),
            );
            for (k, f) in FIELDS.iter().enumerate().filter(|(_, f)| f.group == g) {
                let has = t.present.contains(&f.id);
                let picked = self.picked.contains(&f.id);
                let id = f.id;
                let tip = match f.package {
                    Some(p) => format!("{}\n{}\nNeeds {p}.", f.hint, f.layout),
                    None => format!("{}\n{}", f.hint, f.layout),
                };
                row = row.child(
                    Button::new(("nlog-field", k))
                        .label(if has {
                            format!("✓ {}", f.label)
                        } else {
                            f.label.to_string()
                        })
                        .xsmall()
                        .when(!picked, |b| b.ghost())
                        .when(picked, |b| b.primary())
                        .disabled(has)
                        .tooltip(tip)
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx))),
                );
            }
            groups = groups.child(row);
        }

        // A field of your own.
        let mut own = h_flex().gap_1().flex_wrap().items_center().child(
            div()
                .w(px(64.))
                .flex_none()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Your own"),
        );
        for (k, f) in self.custom.iter().enumerate() {
            let col = f.column.clone();
            own = own.child(
                Button::new(("nlog-custom", k))
                    .label(format!("{} ×", f.column))
                    .xsmall()
                    .primary()
                    .tooltip(format!("{}\nClick to drop it", f.layout))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.custom.retain(|c| c.column != col);
                        cx.notify();
                    })),
            );
        }
        let custom_row = h_flex()
            .gap_1()
            .items_center()
            .child(div().w(px(64.)).flex_none())
            .child(
                div()
                    .w(px(150.))
                    .child(Input::new(&self.custom_name).xsmall()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.custom_layout).xsmall()),
            )
            .child(
                Button::new("nlog-custom-add")
                    .label("Add")
                    .xsmall()
                    .ghost()
                    .tooltip("Add this column or property (Enter in the layout field)")
                    .on_click(cx.listener(|this, _, window, cx| this.add_custom(window, cx))),
            );

        // What Apply will do.
        let plan = self.plan();
        let preview = plan.as_ref().map(|p| match p {
            Ok(plan) => {
                let mut v = v_flex().gap_1();
                for c in &plan.changes {
                    v = v.child(div().text_xs().child(format!("• {c}")));
                }
                for n in &plan.notes {
                    v = v.child(div().text_xs().text_color(theme.warning).child(n.clone()));
                }
                v
            }
            Err(e) => v_flex().child(div().text_xs().text_color(theme.danger).child(e.clone())),
        });
        let can_apply = matches!(plan, Some(Ok(_)));

        v_flex()
            .gap_3()
            .child(chips)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(what),
                    )
                    .child(current),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Add fields"),
                    )
                    .child(groups)
                    .child(own)
                    .child(custom_row),
            )
            .children(preview)
            .when_some(self.note.clone(), |el, n| {
                el.child(div().text_xs().text_color(theme.danger).child(n))
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("nlog-cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("nlog-apply")
                            .label("Apply")
                            .small()
                            .primary()
                            .disabled(!can_apply)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
            .into_any_element()
    }
}

thread_local! {
    /// The editor opened last (probe runs drive it without clicks).
    static PROBE_EDITOR: std::cell::RefCell<Option<WeakEntity<NlogEditor>>> =
        const { std::cell::RefCell::new(None) };
}

/// Probe (`NOTEPADPRO_PROBE_NLOG="<target label part>|<items, comma>[|apply]"`).
/// Items: a field id (`exception`), `-@level` / `+@level` (switch a column
/// off / on), `=Name=<layout>` (a field of your own). Prints the plan, and
/// applies it when asked.
pub(crate) fn probe_drive(spec: &str, window: &mut Window, cx: &mut App) {
    let Some(editor) = PROBE_EDITOR
        .with(|p| p.borrow().clone())
        .and_then(|e| e.upgrade())
    else {
        println!("nlog_editor=none");
        return;
    };
    let mut parts = spec.splitn(3, '|');
    let (target, items, apply) = (
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
        parts.next() == Some("apply"),
    );
    editor.update(cx, |e, cx| {
        if let Some(i) = e.targets.iter().position(|t| t.label.contains(target)) {
            e.select(i, cx);
        }
        for item in items.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(n) = item.strip_prefix('-') {
                e.switch(n, false, cx);
            } else if let Some(n) = item.strip_prefix('+') {
                e.switch(n, true, cx);
            } else if let Some((n, l)) = item.strip_prefix('=').and_then(|r| r.split_once('=')) {
                match nlog_edit::custom_field(n, l, None) {
                    Ok(f) => e.custom.push(f),
                    Err(err) => println!("nlog_error {err}"),
                }
            } else if let Some(f) = FIELDS.iter().find(|f| f.id == item) {
                e.toggle(f.id, cx);
            }
        }
        println!(
            "nlog_targets={}",
            e.targets
                .iter()
                .map(|t| t.label.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        );
        match e.plan() {
            Some(Ok(p)) => {
                for c in &p.changes {
                    println!("nlog_change {c}");
                }
                for n in &p.notes {
                    println!("nlog_note {n}");
                }
            }
            Some(Err(err)) => println!("nlog_error {err}"),
            None => println!("nlog_plan=none"),
        }
    });
    if apply {
        editor.update(cx, |e, cx| e.apply(window, cx));
    }
}

impl Workspace {
    /// Edit ▸ NLog Targets….
    pub(crate) fn edit_nlog_targets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.active_doc() else { return };
        let text = doc.text(cx);
        let name = doc.file_name();
        if !np_formats::nlog::is_nlog(Some(&name), &text)
            || np_formats::nlog::parse(&text).is_none()
        {
            self.notify_info(
                "Open an NLog.config (or a web.config with an <nlog> section) first. A file that does not parse cannot be edited here.",
                window,
                cx,
            );
            return;
        }
        let targets = nlog_edit::editable(&text);
        let ws = cx.entity().downgrade();
        let doc_id = doc.id;
        // Start on the first target that drops exceptions, else the first.
        let selected = targets
            .iter()
            .position(|t| !t.present.contains(&"exception"))
            .unwrap_or(0);
        let editor = cx.new(|cx| {
            let custom_name =
                cx.new(|cx| InputState::new(window, cx).placeholder("Name, e.g. OrderId"));
            let custom_layout = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Layout, e.g. ${event-properties:item=OrderId}")
            });
            let subs = vec![cx.subscribe_in(
                &custom_layout,
                window,
                |this: &mut NlogEditor, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.add_custom(window, cx);
                    }
                },
            )];
            NlogEditor {
                ws,
                doc: doc_id,
                text,
                targets,
                selected,
                picked: Vec::new(),
                custom: Vec::new(),
                switches: Vec::new(),
                custom_name,
                custom_layout,
                note: None,
                _subs: subs,
            }
        });
        PROBE_EDITOR.with(|p| *p.borrow_mut() = Some(editor.downgrade()));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(format!("NLog targets: {name}"))
                .w(px(760.))
                .child(editor.clone())
        });
    }
}
