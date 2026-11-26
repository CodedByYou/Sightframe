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
    /// IIS tab: Sites or Pools first.
    pub iis_by_pool: bool,
    /// IIS tab: plain folders shown under each application.
    pub iis_show_folders: bool,
    /// IIS sites the user named or tagged (site names are often unhelpful),
    /// by site name. Only in this app's settings; IIS is not changed.
    pub iis_sites: std::collections::BTreeMap<String, SiteNote>,
    /// IIS site list grouping: "none", "env", "tag", "pool" or "domain".
    pub iis_group: String,
    /// Groups folded in the site list ("env:Production", "tag:payments").
    pub iis_folded: std::collections::BTreeSet<String>,
    /// Hidden: typed letters glow (no menu item; Ctrl+Alt+Shift+G, or
    /// Cmd+Alt+Shift+G on macOS, switches it).
    pub typing_glow: bool,
    /// The path bar shows the key or element at the caret (View menu).
    pub path_bar_keys: bool,
    /// Tab starts the next JSON key or jumps to its value (Edit menu).
    pub json_snippets: bool,
    /// `.put` and the other web.config commands (Edit menu).
    pub webconfig_commands: bool,
    /// Read-Only Mode (View menu): nothing in IIS or Windows services is
    /// started, stopped, changed or deployed from Sightframe.
    pub read_only: bool,
}

/// A friendlier name and tags for an IIS site.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteNote {
    pub label: String,
    pub tags: Vec<String>,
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
            iis_by_pool: false,
            iis_show_folders: false,
            iis_sites: Default::default(),
            iis_group: "env".into(),
            iis_folded: Default::default(),
            typing_glow: false,
            path_bar_keys: true,
            json_snippets: true,
            webconfig_commands: true,
            read_only: false,
        }
    }
}

fn file() -> Option<PathBuf> {
    Some(np_core::app_dir(np_core::AppDir::Config)?.join("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        let Some(f) = file() else {
            return Self::default();
        };
        let Ok(bytes) = std::fs::read(&f) else {
            return Self::default();
        };
        // Editors on Windows (PowerShell 5.1's Set-Content, Notepad) may add
        // a UTF-8 BOM.
        let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        match serde_json::from_slice::<Self>(json) {
            Ok(mut s) => {
                // Themes chosen before the rename.
                if let Some(t) = s.theme.as_mut()
                    && let Some(rest) = t.strip_prefix("NotePad Pro")
                {
                    *t = format!("Sightframe{rest}");
                }
                s
            }
            Err(_) => {
                // Unreadable: keep a copy before the next save replaces it,
                // so the folders and site notes in it aren't lost.
                if !crate::workspace::probe_mode() {
                    let _ = std::fs::copy(&f, f.with_file_name("settings-unreadable.json"));
                }
                Self::default()
            }
        }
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
