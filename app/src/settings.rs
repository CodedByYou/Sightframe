//! Preferences remembered between runs, stored as JSON in the user's config
//! folder (`~/Library/Application Support/NotePadPro/settings.json`,
//! `%APPDATA%\NotePadPro\settings.json`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::panels::Panel;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The side panel the user left open; `None` = closed. Never opened by
    /// the app on its own.
    pub panel: Option<Panel>,
    /// Word wrap: `None` = automatic (wrap when the editor is narrower than
    /// about 110 columns),
    /// otherwise the user's explicit choice.
    pub wrap: Option<bool>,
    /// Left sidebar with open files grouped by folder.
    pub sidebar: bool,
    /// Mask passwords and connection strings in lists and compares.
    pub mask_secrets: bool,
    /// Compare: key paths to ignore (`*` wildcards).
    pub ignore_keys: Vec<String>,
    /// Compare: lines matching any of these regexes are left out of the line
    /// diff.
    pub ignore_lines: Vec<String>,
    /// Recently opened files, newest first.
    pub recent: Vec<String>,
    /// Folders shown in the sidebar (dropped or opened with Open Folder).
    pub folders: Vec<String>,
    /// Theme name; `None` follows the system light/dark setting.
    pub theme: Option<String>,
    /// Editor font size in pixels; `None` = the theme's.
    pub font_size: Option<f32>,
    pub sidebar_width: f32,
    pub panel_width: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            panel: None,
            wrap: None,
            sidebar: true,
            mask_secrets: true,
            ignore_keys: Vec::new(),
            ignore_lines: Vec::new(),
            recent: Vec::new(),
            folders: Vec::new(),
            theme: None,
            font_size: None,
            sidebar_width: 230.,
            panel_width: 380.,
        }
    }
}

fn file() -> Option<PathBuf> {
    Some(np_core::app_dir(np_core::AppDir::Config)?.join("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        file()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        // Benchmark runs (NOTEPADPRO_STARTUP_PROBE) leave the user's settings
        // alone, whatever is clicked during them.
        if crate::workspace::probe_mode() {
            return;
        }
        let Some(f) = file() else { return };
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let tmp = f.with_extension("json.tmp");
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(tmp, f);
            }
        }
    }

    /// Whether lines should wrap right now. `auto` is the automatic choice
    /// (the editor is too narrow for comfortable lines).
    pub fn effective_wrap(&self, auto: bool) -> bool {
        self.wrap.unwrap_or(auto)
    }

    pub fn remember_recent(&mut self, path: &std::path::Path) {
        let p = path.display().to_string();
        self.recent.retain(|r| *r != p);
        self.recent.insert(0, p);
        self.recent.truncate(12);
    }

    pub fn ignores_key(&self, path: &str) -> bool {
        self.ignore_keys
            .iter()
            .any(|p| np_diff::glob_match(p, path))
    }
}
