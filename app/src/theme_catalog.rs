//! The theme catalogue: every theme as a card with a small picture of the app
//! in its colours (title bar, sidebar, tabs, a highlighted appsettings.json,
//! status bar). Clicking a card applies it at once and keeps the catalogue
//! open, so themes can be compared.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, Theme, ThemeRegistry, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::workspace::Workspace;

/// A theme's colours, worked out once when the catalogue opens.
#[derive(Clone)]
struct Preview {
    name: SharedString,
    dark: bool,
    background: Hsla,
    foreground: Hsla,
    muted: Hsla,
    border: Hsla,
    sidebar: Hsla,
    title_bar: Hsla,
    tab_bar: Hsla,
    tab_active: Hsla,
    status_bar: Hsla,
    primary: Hsla,
    selection: Hsla,
    /// Keys, strings, numbers, booleans, punctuation.
    syntax: [Hsla; 5],
}

impl Preview {
    fn of(name: &SharedString, cx: &App) -> Option<Preview> {
        let config = ThemeRegistry::global(cx).themes().get(name)?.clone();
        // A copy: the app's theme is left alone.
        let mut t: Theme = cx.theme().clone();
        t.apply_config(&config);
        let fg = t.foreground;
        let syn = |names: &[&str]| {
            names
                .iter()
                .find_map(|n| t.highlight_theme.style(n).and_then(|s| s.color))
                .unwrap_or(fg)
        };
        Some(Preview {
            name: name.clone(),
            dark: config.mode.is_dark(),
            background: t.background,
            foreground: fg,
            muted: t.muted_foreground,
            border: t.border,
            sidebar: t.sidebar,
            title_bar: t.title_bar,
            tab_bar: t.tab_bar,
            tab_active: t.tab_active,
            status_bar: t.status_bar,
            primary: t.primary,
            selection: t.selection,
            syntax: [
                syn(&["property", "attribute", "variable"]),
                syn(&["string"]),
                syn(&["number", "constant"]),
                syn(&["boolean", "keyword"]),
                syn(&["punctuation.bracket", "punctuation", "punctuation.delimiter"]),
            ],
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Light,
    Dark,
}

pub struct ThemeCatalog {
    ws: WeakEntity<Workspace>,
    previews: Vec<Preview>,
    /// The theme chosen (`None`: NotePad Pro, following the system).
    current: Option<String>,
    filter: Filter,
}

impl ThemeCatalog {
    pub fn new(ws: WeakEntity<Workspace>, current: Option<String>, cx: &mut Context<Self>) -> Self {
        let previews = crate::theme::list(cx).iter().filter_map(|(name, _)| Preview::of(name, cx)).collect();
        ThemeCatalog { ws, previews, current, filter: Filter::All }
    }

    fn choose(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.current = name.clone();
        let _ = self.ws.update(cx, |ws, cx| ws.set_theme(name, cx));
        cx.notify();
    }
}

/// The picture on a card: a tiny NotePad Pro window in the theme's colours.
fn mini_window(p: &Preview) -> Div {
    let [key, string, number, boolean, punct] = p.syntax;
    let mono = |t: &'static str, c: Hsla| div().text_color(c).child(t);
    let line = |parts: Vec<Div>| h_flex().h(px(13.)).children(parts);
    let bar = |w: f32, c: Hsla| div().h(px(3.)).w(px(w)).rounded(px(2.)).bg(c);
    v_flex()
        .w_full()
        .h(px(132.))
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(p.border)
        .bg(p.background)
        // Title bar with menus.
        .child(
            h_flex()
                .h(px(14.))
                .px_1p5()
                .gap_1()
                .items_center()
                .bg(p.title_bar)
                .border_b_1()
                .border_color(p.border)
                .children([bar(10., p.muted), bar(10., p.muted), bar(12., p.muted)])
                .child(div().flex_1())
                .children([bar(5., p.muted), bar(5., p.muted), bar(5., p.muted)]),
        )
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                // Sidebar.
                .child(
                    v_flex()
                        .w(px(46.))
                        .h_full()
                        .p_1p5()
                        .gap_1p5()
                        .bg(p.sidebar)
                        .border_r_1()
                        .border_color(p.border)
                        .child(bar(26., p.muted))
                        .child(div().h(px(7.)).w_full().rounded(px(2.)).bg(p.selection))
                        .child(bar(30., p.muted.opacity(0.6)))
                        .child(bar(22., p.muted.opacity(0.6))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        // Tabs.
                        .child(
                            h_flex()
                                .h(px(13.))
                                .bg(p.tab_bar)
                                .border_b_1()
                                .border_color(p.border)
                                .child(
                                    div()
                                        .h_full()
                                        .w(px(52.))
                                        .bg(p.tab_active)
                                        .border_r_1()
                                        .border_color(p.border)
                                        .flex()
                                        .items_center()
                                        .px_1()
                                        .child(bar(32., p.foreground.opacity(0.7))),
                                )
                                .child(div().w(px(40.)).h_full().flex().items_center().px_1().child(bar(28., p.muted))),
                        )
                        // A highlighted appsettings.json.
                        .child(
                            v_flex()
                                .flex_1()
                                .px_1p5()
                                .pt_1()
                                .text_size(px(9.))
                                .line_height(px(13.))
                                .child(line(vec![mono("{", punct)]))
                                .child(line(vec![mono("  \"Logging\"", key), mono(": {", punct)]))
                                .child(line(vec![
                                    mono("    \"Level\"", key),
                                    mono(": ", punct),
                                    mono("\"Warning\"", string),
                                    mono(",", punct),
                                ]))
                                .child(line(vec![
                                    mono("    \"Retries\"", key),
                                    mono(": ", punct),
                                    mono("3", number),
                                    mono(",", punct),
                                ]))
                                .child(line(vec![
                                    mono("    \"Enabled\"", key),
                                    mono(": ", punct),
                                    mono("true", boolean),
                                ]))
                                .child(line(vec![mono("  }", punct)])),
                        ),
                ),
        )
        // Status bar.
        .child(
            h_flex()
                .h(px(11.))
                .px_1p5()
                .gap_1()
                .items_center()
                .bg(p.status_bar)
                .border_t_1()
                .border_color(p.border)
                .child(div().size(px(5.)).rounded_full().bg(p.primary))
                .child(bar(24., p.muted))
                .child(div().flex_1())
                .child(bar(18., p.muted)),
        )
}

impl Render for ThemeCatalog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let card = |id: ElementId, picture: Div, name: SharedString, tag: &'static str, selected: bool, choice: Option<String>, cx: &mut Context<Self>| {
            v_flex()
                .id(id)
                .w(px(250.))
                .p_2()
                .gap_2()
                .rounded(px(10.))
                .border_2()
                .cursor_pointer()
                .border_color(if selected { theme.primary } else { gpui_kit::transparent_black() })
                .when(!selected, |el| el.hover(|s| s.bg(theme.muted.opacity(0.5))))
                .child(picture)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(name))
                        .child(
                            div()
                                .px_1p5()
                                .rounded(px(4.))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .bg(theme.muted)
                                .child(tag),
                        ),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.choose(choice.clone(), cx)))
        };

        // NotePad Pro following the system: its light and dark side by side.
        let system = {
            let own = |n: &str| self.previews.iter().find(|p| p.name.as_ref() == n).cloned();
            match (own(crate::theme::DEFAULT_LIGHT), own(crate::theme::DEFAULT_DARK)) {
                (Some(l), Some(d)) => Some(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .overflow_hidden()
                        .child(div().flex_1().min_w_0().overflow_hidden().child(mini_window(&l)))
                        .child(div().flex_1().min_w_0().overflow_hidden().child(mini_window(&d))),
                ),
                _ => None,
            }
        };

        let mut grid = h_flex().flex_wrap().gap_3();
        if self.filter == Filter::All
            && let Some(picture) = system
        {
            grid = grid.child(card(
                "theme-system".into(),
                picture,
                "Match system (NotePad Pro)".into(),
                "Auto",
                self.current.is_none(),
                None,
                cx,
            ));
        }
        for (i, p) in self.previews.iter().enumerate() {
            let shown = match self.filter {
                Filter::All => true,
                Filter::Light => !p.dark,
                Filter::Dark => p.dark,
            };
            if !shown {
                continue;
            }
            grid = grid.child(card(
                ("theme", i).into(),
                mini_window(p),
                p.name.clone(),
                if p.dark { "Dark" } else { "Light" },
                self.current.as_deref() == Some(p.name.as_ref()),
                Some(p.name.to_string()),
                cx,
            ));
        }

        let filter_button = |id: &'static str, label: &'static str, f: Filter, cx: &mut Context<Self>| {
            Button::new(id).label(label).small().ghost().selected(self.filter == f).on_click(cx.listener(move |this, _, _, cx| {
                this.filter = f;
                cx.notify();
            }))
        };
        let height = (window.viewport_size().height - px(220.)).max(px(300.));
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(filter_button("tf-all", "All", Filter::All, cx))
                    .child(filter_button("tf-light", "Light", Filter::Light, cx))
                    .child(filter_button("tf-dark", "Dark", Filter::Dark, cx))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Click a theme to use it; the catalogue stays open to compare."),
                    ),
            )
            .child(div().id("theme-grid").max_h(height).overflow_y_scroll().child(grid))
    }
}
