//! NotePad Pro patch: an optional glow on freshly typed letters.
//!
//! While you type, the line you type on catches the light: its letters
//! smear sideways into faint streaks with a cool fringe on one side and a
//! warm one on the other, a thin blurred streak runs along it, and the caret
//! glows. Each new letter arrives as a pale ghost that slides in from the
//! right and settles into the real glyph, and the caret glides to where it
//! goes instead of jumping. The light builds as you type faster and fades
//! within about a second when you stop.
//!
//! Off unless the application sets [`TypingGlow`]; never with reduced
//! motion. Only the editor typed in draws anything, and only while the light
//! is fading, so an idle editor requests no frames.

use std::time::{Duration, Instant};

use gpui::{
    App, BoxShadow, Bounds, Corners, Font, Global, Hsla, Pixels, Point, ShapedLine, SharedString,
    TextAlign, TextRun, Window, fill, hsla, linear_color_stop, linear_gradient, point, px, size,
};

/// The app-wide switch. Off when not set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypingGlow(pub bool);

impl Global for TypingGlow {}

pub(crate) fn enabled(cx: &App) -> bool {
    !cx.reduce_motion() && cx.try_global::<TypingGlow>().is_some_and(|g| g.0)
}

/// How long a new letter takes to settle.
const LETTER: Duration = Duration::from_millis(170);
/// How fast the light fades (time constant).
const FADE: f32 = 0.32;
/// Below this the light is gone.
const DARK: f32 = 0.03;

/// The last keystroke: when, the letter just before the caret it left, and
/// how much light there was then.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Typed {
    pub(crate) at: Instant,
    pub(crate) cursor: usize,
    pub(crate) len: usize,
    pub(crate) heat: f32,
}

impl Typed {
    /// The light now.
    pub(crate) fn energy(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.at).as_secs_f32();
        self.heat * (-t / FADE).exp()
    }

    /// Still something to draw.
    pub(crate) fn alive(&self, now: Instant) -> bool {
        self.energy(now) > DARK
    }

    /// A new keystroke: the light builds on what is left of the last one.
    pub(crate) fn next(last: Option<Typed>, now: Instant, cursor: usize, len: usize) -> Self {
        let left = last.map_or(0., |t| t.energy(now));
        Self {
            at: now,
            cursor,
            len,
            heat: (left + 0.55).min(1.),
        }
    }
}

/// What to draw this frame.
pub(crate) struct Glow {
    /// The new letter's box (one line tall).
    pub(crate) letter: Bounds<Pixels>,
    pub(crate) text: SharedString,
    pub(crate) elapsed: Duration,
    /// The light, 0 to 1.
    pub(crate) energy: f32,
}

fn cool(dark: bool, a: f32) -> Hsla {
    if dark { hsla(212. / 360., 0.95, 0.72, a) } else { hsla(212. / 360., 0.9, 0.5, a) }
}

fn warm(dark: bool, a: f32) -> Hsla {
    if dark { hsla(32. / 360., 0.95, 0.68, a) } else { hsla(28. / 360., 0.9, 0.5, a) }
}

/// The smear: cool, nearly white in the dark.
fn haze(dark: bool, a: f32) -> Hsla {
    if dark { hsla(214. / 360., 0.7, 0.86, a) } else { hsla(214. / 360., 0.6, 0.55, a) }
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

fn progress(elapsed: Duration, over: Duration) -> f32 {
    (elapsed.as_secs_f32() / over.as_secs_f32()).clamp(0., 1.)
}

fn row_run(text: &SharedString, font: &Font, color: Hsla) -> TextRun {
    TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// Under the text of the caret's row (`origin`, `width` wide): the haze,
/// the streak, and the row's letters smeared sideways with coloured fringes.
/// `shape` lays the row out in one colour (tabs expanded like the real row).
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_row(
    glow: &Glow,
    origin: Point<Pixels>,
    width: Pixels,
    line_height: Pixels,
    caret_x: Pixels,
    dark: bool,
    shape: &mut dyn FnMut(Hsla, &mut Window) -> ShapedLine,
    window: &mut Window,
    cx: &mut App,
) {
    let e = glow.energy;
    if e <= DARK {
        return;
    }
    let strength = if dark { 1. } else { 0.55 };
    let mid_y = origin.y + line_height * 0.52;
    let text_end = origin.x + width;

    // A soft haze over the letters typed so far.
    if dark && width > px(0.) {
        window.paint_drop_shadows(
            Bounds::new(point(origin.x, origin.y + line_height * 0.3), size(width, line_height * 0.4)),
            Corners::all(line_height * 0.2),
            &[BoxShadow {
                color: cool(dark, 0.24 * e),
                offset: point(px(0.), px(0.)),
                blur_radius: line_height * 0.45,
                spread_radius: px(0.),
                inset: false,
            }],
        );
    }

    // The streak: blurred, then a crisp core brightest at the caret.
    let left = origin.x - px(24.);
    let right = text_end.max(caret_x) + px(140. + 260. * e);
    window.paint_drop_shadows(
        Bounds::new(point(left, mid_y - px(1.)), size(right - left, px(2.))),
        Corners::all(px(1.)),
        &[BoxShadow {
            color: cool(dark, 0.55 * e * strength),
            offset: point(px(0.), px(0.)),
            blur_radius: px(5.),
            spread_radius: px(0.),
            inset: false,
        }],
    );
    let core = |from: Pixels, to: Pixels, at_caret_first: bool, window: &mut Window| {
        if to <= from {
            return;
        }
        let bright = haze(dark, 0.75 * e * strength);
        let clear = bright.opacity(0.);
        let (a, b) = if at_caret_first { (bright, clear) } else { (clear, bright) };
        window.paint_quad(fill(
            Bounds::new(point(from, mid_y - px(0.5)), size(to - from, px(1.))),
            linear_gradient(90., linear_color_stop(a, 0.), linear_color_stop(b, 1.)),
        ));
    };
    core(left, caret_x, false, window);
    core(caret_x, right, true, window);

    // The letters, smeared: two coloured fringes, then many faint copies
    // close together, so they merge into a blur instead of reading as
    // duplicates.
    let mut paint_copy = |dx: f32, color: Hsla, window: &mut Window| {
        let line = shape(color, window);
        _ = line.paint(
            point(origin.x + px(dx), origin.y),
            line_height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
    };
    paint_copy(-1.5, cool(dark, 0.6 * e * strength), window);
    paint_copy(1.5, warm(dark, 0.5 * e * strength), window);
    for k in 1..=SMEAR_STEPS {
        let a = 0.11 * e * strength * (-(k as f32) / 5.5).exp();
        let dx = 2. * k as f32;
        paint_copy(-dx, haze(dark, a), window);
        paint_copy(dx, haze(dark, a * 0.85), window);
    }
}

/// Copies on each side, 2 px apart.
const SMEAR_STEPS: usize = 16;

/// A glow around the caret, brighter while typing.
pub(crate) fn paint_caret(caret: Bounds<Pixels>, color: Hsla, energy: f32, window: &mut Window) {
    let grow = caret.size.height * 0.08;
    window.paint_drop_shadows(
        Bounds::new(
            point(caret.origin.x, caret.origin.y - grow),
            size(caret.size.width, caret.size.height + grow * 2.),
        ),
        Corners::all(caret.size.width / 2.),
        &[BoxShadow {
            color: color.opacity(0.35 + 0.45 * energy),
            offset: point(px(0.), px(0.)),
            blur_radius: px(4. + 5. * energy),
            spread_radius: px(0.),
            inset: false,
        }],
    );
}

/// The typed letter's range and how far it has faded in (0 hidden, 1 as
/// usual), while the copies are still sliding.
pub(crate) fn letter_fade(typed: Option<Typed>, now: Instant) -> Option<(std::ops::Range<usize>, f32)> {
    let t = typed?;
    let s = progress(now.saturating_duration_since(t.at), LETTER);
    (s < 1. && t.len <= t.cursor).then(|| (t.cursor - t.len..t.cursor, ease_out(s)))
}

/// `runs` for the row starting at `start` (a buffer offset) with the typed
/// letter's colour faded; `None` when the row doesn't hold it.
pub(crate) fn fade_runs(
    start: usize,
    runs: &[TextRun],
    fade: &(std::ops::Range<usize>, f32),
) -> Option<Vec<TextRun>> {
    let (range, alpha) = fade;
    let end = start + runs.iter().map(|r| r.len).sum::<usize>();
    if range.end <= start || range.start >= end {
        return None;
    }
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut at = start;
    for run in runs {
        let (a, b) = (at, at + run.len);
        at = b;
        let (lo, hi) = (a.max(range.start), b.min(range.end));
        if lo >= hi {
            out.push(run.clone());
            continue;
        }
        if lo > a {
            out.push(TextRun { len: lo - a, ..run.clone() });
        }
        out.push(TextRun {
            len: hi - lo,
            color: run.color.opacity(*alpha),
            ..run.clone()
        });
        if b > hi {
            out.push(TextRun { len: b - hi, ..run.clone() });
        }
    }
    Some(out)
}

/// Over the text: the new letter as a pale ghost sliding in from the right
/// with a trail, settling as the real glyph fades in underneath.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_letter(
    glow: &Glow,
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
    dark: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let s = progress(glow.elapsed, LETTER);
    if s >= 1. {
        return;
    }
    let e = ease_out(s);
    let b = glow.letter;
    let away = px((font_size.as_f32() * 0.9).max(10.)) * (1. - e);
    let fade = 1. - e;
    let ghost = if dark { hsla(0., 0., 0.92, 1.) } else { hsla(0., 0., 0.25, 1.) };
    let copies = [
        (away + px(14.) * fade, haze(dark, 0.12 * fade)),
        (away + px(8.) * fade, haze(dark, 0.2 * fade)),
        (away + px(3.5) * fade, haze(dark, 0.32 * fade)),
        (away - px(2.), cool(dark, 0.55 * fade)),
        (away + px(2.), warm(dark, 0.45 * fade)),
        (away, ghost.opacity(0.75 * fade + 0.1)),
    ];
    for (dx, color) in copies {
        let shaped = window.text_system().shape_line(
            glow.text.clone(),
            font_size,
            &[row_run(&glow.text, &font, color)],
            None,
        );
        _ = shaped.paint(
            point(b.origin.x + dx, b.origin.y),
            line_height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

/// How long the caret takes to get where it goes.
const GLIDE: Duration = Duration::from_millis(90);

/// The caret's glide from where it was drawn to where it is.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CaretGlide {
    from: Point<Pixels>,
    to: Point<Pixels>,
    start: Option<Instant>,
    placed: bool,
}

impl CaretGlide {
    fn shown(&self, now: Instant) -> Point<Pixels> {
        match self.start {
            Some(at) if now.saturating_duration_since(at) < GLIDE => {
                let e = ease_out(progress(now.saturating_duration_since(at), GLIDE));
                point(
                    self.from.x + (self.to.x - self.from.x) * e,
                    self.from.y + (self.to.y - self.from.y) * e,
                )
            }
            _ => self.to,
        }
    }

    /// Where to draw a caret whose real place is `target`, and whether it is
    /// still on its way. A long jump (a page, a search hit) isn't glided.
    pub(crate) fn place(
        &mut self,
        target: Point<Pixels>,
        line_height: Pixels,
        now: Instant,
    ) -> (Point<Pixels>, bool) {
        if !self.placed {
            *self = Self { from: target, to: target, start: None, placed: true };
        } else if target != self.to {
            let shown = self.shown(now);
            let far = (target.y - shown.y).abs() > line_height * 6.
                || (target.x - shown.x).abs() > px(480.);
            self.from = if far { target } else { shown };
            self.to = target;
            self.start = (!far).then_some(now);
        }
        let moving = self
            .start
            .is_some_and(|at| now.saturating_duration_since(at) < GLIDE);
        (self.shown(now), moving)
    }

    /// Forget it (caret hidden, several carets, glow off).
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}
