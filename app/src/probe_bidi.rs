//! Benchmark/self-test probe (`NOTEPADPRO_PROBE_BIDI=1`): shapes sample lines with the
//! editor font and checks the caret/click mapping at every character boundary, so
//! right-to-left support can be verified on real fonts. Prints one line per sample.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

const SAMPLES: [(&str, &str); 7] = [
    ("english", "Server=prod-sql01;Database=Orders"),
    ("arabic", "فشل الاتصال بقاعدة البيانات"),
    ("arabic+digits", "تم تنفيذ الطلب رقم 12345 بنجاح"),
    ("mixed", "\"Title\": \"نظام إدارة الطلبات\", \"Id\": 7"),
    ("hebrew", "שלום עולם, זה מבחן"),
    ("emoji", "deploy ✅ done 🚀 ok"),
    ("json-arabic-key", "  \"مفتاح\": \"قيمة\","),
];

pub fn run(window: &mut Window, cx: &mut App) {
    let font_size = px(13.);
    let family = cx.theme().mono_font_family.clone();
    for (name, text) in SAMPLES {
        let run = TextRun {
            len: text.len(),
            font: font(family.clone()),
            color: black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line =
            window
                .text_system()
                .shape_line(SharedString::from(text), font_size, &[run], None);
        let bounds: Vec<usize> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .collect();
        // 1. Every caret position is inside the line.
        let inside = bounds
            .iter()
            .filter(|&&b| {
                let x = line.x_for_index(b);
                x >= px(0.) && x <= line.width + px(0.5)
            })
            .count();
        // 2. A click in the middle of a character lands on that character (checked where
        //    the character's caret edges are close together, i.e. not across a direction
        //    change, where the logically next character is elsewhere on screen).
        let (mut click_ok, mut click_n) = (0, 0);
        for w in bounds.windows(2) {
            let (a, b) = (line.x_for_index(w[0]), line.x_for_index(w[1]));
            let width = if a > b { a - b } else { b - a };
            if width > px(0.5) && width < font_size * 2. {
                click_n += 1;
                let mid = if a < b {
                    a + width / 2.
                } else {
                    b + width / 2.
                };
                if line.index_for_x(mid) == Some(w[0]) {
                    click_ok += 1;
                }
            }
        }
        // 3. The nearest caret position to a caret's x is that caret (or one drawn at the same
        //    x, which happens where the direction changes).
        let round = bounds
            .iter()
            .filter(|&&b| {
                let x = line.x_for_index(b);
                let back = line.closest_index_for_x(x);
                back == b || (line.x_for_index(back) - x).abs() < px(0.5)
            })
            .count();
        // 4. Distinct caret positions: a broken mapping puts many carets on one spot.
        let mut xs: Vec<f32> = bounds
            .iter()
            .map(|&b| f32::from(line.x_for_index(b)))
            .collect();
        xs.sort_by(f32::total_cmp);
        xs.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        println!(
            "bidi {name}: inside {inside}/{n} distinct-carets {d}/{n} clicks {click_ok}/{click_n} roundtrip {round}/{n}",
            n = bounds.len(),
            d = xs.len()
        );
        if std::env::var_os("NOTEPADPRO_PROBE_BIDI_DETAIL").is_some() {
            for (r, run) in line.runs.iter().enumerate() {
                let g: Vec<String> = run
                    .glyphs
                    .iter()
                    .map(|g| format!("{}@{:.1}", g.index, f32::from(g.position.x)))
                    .collect();
                println!("  run {r} font {:?}: {}", run.font_id, g.join(" "));
            }
            for w in bounds.windows(2) {
                let (a, b) = (line.x_for_index(w[0]), line.x_for_index(w[1]));
                let got = line.index_for_x(if a < b {
                    a + (b - a) / 2.
                } else {
                    b + (a - b) / 2.
                });
                let ch = &text[w[0]..w[1]];
                println!("  {:>3} {ch:?} carets {a:?}..{b:?} click-> {got:?}", w[0]);
            }
        }
    }
}

/// `NOTEPADPRO_PROBE_CLICKS="y;x1,x2,..."` (window points): click the active editor at each
/// point with a real mouse-down/up event, and print where the caret lands (line, column).
pub fn clicks(
    editor: Entity<gpui_kit::component::input::EditorState>,
    spec: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((y, xs)) = spec.split_once(';') else {
        return;
    };
    let Ok(y) = y.trim().parse::<f32>() else {
        return;
    };
    for x in xs.split(',').filter_map(|v| v.trim().parse::<f32>().ok()) {
        let position = point(px(x), px(y));
        let down = PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        let up = PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        window.dispatch_event(down, cx);
        window.dispatch_event(up, cx);
        let pos = editor.read(cx).cursor_position();
        println!(
            "click x={x:.0} -> line {} col {}",
            pos.line + 1,
            pos.character + 1
        );
    }
}

#[cfg(test)]
mod tests {
    //! Right-to-left caret and click mapping (patched gpui-pre `LineLayout`), on layouts
    //! built glyph by glyph: every cluster 10 px wide, glyphs in visual (left-to-right) order.
    use gpui_kit::{FontId, GlyphId, LineLayout, ShapedGlyph, ShapedRun, point, px};

    /// One run per inner vec, glyph `k` of the whole line at x = 10·k.
    fn layout(runs: &[&[usize]], len: usize) -> LineLayout {
        let mut k = 0;
        let runs = runs
            .iter()
            .map(|indices| ShapedRun {
                font_id: FontId(0),
                glyphs: indices
                    .iter()
                    .map(|&index| {
                        let g = ShapedGlyph {
                            id: GlyphId(0),
                            position: point(px(k as f32 * 10.), px(0.)),
                            index,
                            is_emoji: false,
                        };
                        k += 1;
                        g
                    })
                    .collect(),
            })
            .collect();
        LineLayout {
            font_size: px(16.),
            width: px(k as f32 * 10.),
            ascent: px(12.),
            descent: px(4.),
            runs,
            len,
        }
    }

    fn x(l: &LineLayout, i: usize) -> f32 {
        f32::from(l.x_for_index(i))
    }

    #[test]
    fn left_to_right_is_unchanged() {
        let l = layout(&[&[0, 1, 2, 3]], 4);
        assert_eq!(
            (0..=4).map(|i| x(&l, i)).collect::<Vec<_>>(),
            [0., 10., 20., 30., 40.]
        );
        assert_eq!(l.index_for_x(px(15.)), Some(1));
        assert_eq!(l.closest_index_for_x(px(14.)), 1);
        assert_eq!(l.closest_index_for_x(px(16.)), 2);
    }

    #[test]
    fn right_to_left_line() {
        // "אבג": three 2-byte letters drawn right to left.
        let l = layout(&[&[4, 2, 0]], 6);
        // The caret before a letter sits at its right edge.
        assert_eq!(
            [x(&l, 0), x(&l, 2), x(&l, 4), x(&l, 6)],
            [30., 20., 10., 0.]
        );
        // A click lands on the letter under it, and the nearest caret is the closer edge.
        assert_eq!(l.index_for_x(px(25.)), Some(0));
        assert_eq!(l.index_for_x(px(5.)), Some(4));
        assert_eq!(l.closest_index_for_x(px(27.)), 0);
        assert_eq!(l.closest_index_for_x(px(23.)), 2);
        assert_eq!(l.closest_index_for_x(px(2.)), 6);
    }

    #[test]
    fn number_inside_arabic() {
        // "ابج 123 دهو" (Arabic letters 2 bytes): A=0,2,4 space=6 digits=7,8,9 space=10
        // B=11,13,15; drawn: B reversed, space, 1 2 3, space, A reversed. The spaces and
        // digits share the code font's run, the letters a fallback font's.
        let l = layout(&[&[15, 13, 11], &[10, 7, 8, 9, 6], &[4, 2, 0]], 17);
        // Glyph x: 15@0 13@10 11@20 sp10@30 7@40 8@50 9@60 sp6@70 4@80 2@90 0@100.
        assert_eq!(x(&l, 7), 40., "before 1 is left of the 1");
        assert_eq!(x(&l, 8), 50.);
        assert_eq!(x(&l, 9), 60.);
        assert_eq!(x(&l, 10), 70., "after 3 is right of the 3");
        // Clicking just left of the 1 / just right of the 3.
        assert_eq!(l.closest_index_for_x(px(41.)), 7);
        assert_eq!(l.closest_index_for_x(px(69.)), 10);
        // Every position has a place of its own.
        let mut xs: Vec<i32> = [0, 2, 4, 6, 7, 8, 9, 10, 11, 13, 15, 17]
            .iter()
            .map(|&i| x(&l, i) as i32)
            .collect();
        xs.sort();
        xs.dedup();
        assert_eq!(xs.len(), 12, "{xs:?}");
    }

    #[test]
    fn arabic_inside_english() {
        // `ab אבג cd`: a=0 b=1 space=2, Hebrew 3,5,7, space=9 c=10 d=11.
        let l = layout(&[&[0, 1, 2], &[7, 5, 3], &[9, 10, 11]], 12);
        // Glyph x: 0@0 1@10 2@20 7@30 5@40 3@50 9@60 10@70 11@80.
        assert_eq!(
            x(&l, 3),
            60.,
            "before the first Hebrew letter: its right edge"
        );
        assert_eq!(x(&l, 9), 30., "after the last one: its left edge");
        assert_eq!(l.closest_index_for_x(px(58.)), 3);
        assert_eq!(l.closest_index_for_x(px(32.)), 9);
        assert_eq!(l.index_for_x(px(45.)), Some(5));
    }

    #[test]
    fn lone_space_runs_take_their_neighbours_direction() {
        // Arabic words with each space in its own run (font fallback): "اب جد".
        let l = layout(&[&[8, 6], &[4], &[2, 0]], 10);
        // Glyph x: 8@0 6@10 sp4@20 2@30 0@40: all right to left, the space included.
        assert_eq!(
            [x(&l, 0), x(&l, 2), x(&l, 4), x(&l, 6), x(&l, 8), x(&l, 10)],
            [50., 40., 30., 20., 10., 0.]
        );
    }

    #[test]
    fn ligature_positions_go_to_the_next_caret() {
        // "لا" drawn as one glyph (index 0, covering bytes 0..4) before "ب" (4).
        let l = layout(&[&[4, 0]], 6);
        assert_eq!(x(&l, 0), 20.);
        assert_eq!(
            x(&l, 2),
            x(&l, 4),
            "inside the ligature: the caret after it"
        );
        assert_eq!(x(&l, 6), 0.);
    }
}

thread_local! {
    /// Probe: every editor created, to count how many outlive their tab.
    static EDITORS: std::cell::RefCell<Vec<WeakEntity<gpui_kit::component::input::EditorState>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Probe: remember an editor (only in probe mode).
pub fn track_editor(editor: &Entity<gpui_kit::component::input::EditorState>) {
    if crate::workspace::probe_mode() {
        EDITORS.with(|e| e.borrow_mut().push(editor.downgrade()));
    }
}

/// Probe: how many tracked editors are still alive.
pub fn live_editors(_cx: &App) -> usize {
    EDITORS.with(|e| e.borrow().iter().filter(|w| w.upgrade().is_some()).count())
}

