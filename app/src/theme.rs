//! Themes: NotePad Pro's own light/dark pair (the default, following the
//! system), plus bundled colour schemes. See `themes/NOTICE.md` for credits.

use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::*;

pub const DEFAULT_LIGHT: &str = "NotePad Pro Light";
pub const DEFAULT_DARK: &str = "NotePad Pro Dark";

const BUNDLED: [&str; 8] = [
    include_str!("../themes/notepadpro.json"),
    include_str!("../themes/catppuccin.json"),
    include_str!("../themes/tokyonight.json"),
    include_str!("../themes/gruvbox.json"),
    include_str!("../themes/solarized.json"),
    include_str!("../themes/ayu.json"),
    include_str!("../themes/everforest.json"),
    include_str!("../themes/flexoki.json"),
];

pub fn load_bundled(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    for json in BUNDLED {
        let _ = registry.load_themes_from_str(json);
    }
}

pub fn system_mode(cx: &App) -> ThemeMode {
    match cx.window_appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
        _ => ThemeMode::Light,
    }
}

/// Apply theme `name`, or the default light/dark theme matching the system
/// when `None` (or the name is unknown).
pub fn apply(name: Option<&str>, cx: &mut App) {
    if name.is_none() {
        // Stop forcing an appearance first, so the OS mode is read back.
        cx.set_window_appearance(None);
    }
    let registry = ThemeRegistry::global(cx);
    let config = name
        .and_then(|n| registry.themes().get(n).cloned())
        .or_else(|| {
            let own = match system_mode(cx) {
                ThemeMode::Dark => DEFAULT_DARK,
                _ => DEFAULT_LIGHT,
            };
            registry.themes().get(own).cloned()
        })
        .unwrap_or_else(|| match system_mode(cx) {
            ThemeMode::Dark => registry.default_dark_theme().clone(),
            _ => registry.default_light_theme().clone(),
        });
    let dark = config.mode.is_dark();
    Theme::update(cx, |t| t.apply_config(&config));
    // Title bar and menus: follow the OS when following the system theme
    // (so the OS switch keeps reporting changes), else match the theme.
    let forced = name
        .and_then(|n| ThemeRegistry::global(cx).themes().get(n).cloned())
        .map(|_| {
            if dark {
                WindowAppearance::Dark
            } else {
                WindowAppearance::Light
            }
        });
    cx.set_window_appearance(forced);
    cx.refresh_windows();
}

/// (name, is_dark) for every registered theme, light ones first.
pub fn list(cx: &App) -> Vec<(SharedString, bool)> {
    let mut out: Vec<(SharedString, bool)> = ThemeRegistry::global(cx)
        .sorted_themes()
        .into_iter()
        .map(|t| (t.name.clone(), t.mode.is_dark()))
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    out
}
