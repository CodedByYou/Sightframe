//! Where the app keeps its own files (settings, History, tracked workspaces).
//!
//! **Portable mode:** when a folder named `NotePadPro-data` sits next to the
//! executable, everything goes in there and nothing is written to the user
//! profile, so the app runs from a USB stick or a locked-down server folder.
//! (A distinctive name: a plain `data` folder is common in site folders, and
//! History holds copies of configs, connection strings included.) Otherwise per-user folders:
//! settings in the roaming config folder, History and workspaces in the local
//! data folder (configs hold secrets, so their copies never roam).

use std::path::PathBuf;

/// Kinds of app files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppDir {
    /// Settings (`%APPDATA%\NotePadPro`, `~/Library/Application Support/NotePadPro`).
    Config,
    /// History and tracked workspaces (`%LOCALAPPDATA%\NotePadPro`).
    Data,
}

/// The folder for `kind`, or `None` when the system has no such folder.
pub fn app_dir(kind: AppDir) -> Option<PathBuf> {
    if let Some(root) = portable_root() {
        return Some(root);
    }
    let base = match kind {
        AppDir::Config => dirs::config_dir()?,
        AppDir::Data => dirs::data_local_dir()?,
    };
    Some(base.join("NotePadPro"))
}

/// The portable data folder's name, next to the executable.
pub const PORTABLE_DIR: &str = "NotePadPro-data";

/// `<folder of the executable>/NotePadPro-data`, when it exists.
pub fn portable_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let data = exe.parent()?.join(PORTABLE_DIR);
    data.is_dir().then_some(data)
}
