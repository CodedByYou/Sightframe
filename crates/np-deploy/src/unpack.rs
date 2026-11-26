//! Zip packages: unpacked once, straight into a folder next to the site
//! (same volume, outside the web root) while it keeps serving. That folder
//! is then both the package the plan reads and the preparation folder the
//! deploy swaps from, so a zip costs one write of its files, not two.
//!
//! Unpacking uses the system's own `tar` (Windows 10 1803 / Server 2019 and
//! later ship it in System32; it reads zip). It refuses entries with `..`
//! or absolute paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Folder names this module makes start with `.<site>.npdeploy-unpacked-`.
const MARK: &str = ".npdeploy-unpacked-";

pub fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// The system's `tar`, by full path (never whatever is first on PATH).
fn tar() -> Option<PathBuf> {
    #[cfg(windows)]
    let exe = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join("tar.exe");
    #[cfg(not(windows))]
    let exe = PathBuf::from("/usr/bin/tar");
    exe.is_file().then_some(exe)
}

/// A new, empty folder for unpacking `zip` for `target`: next to the site
/// when it can be made there, else in the temp folder (then preparing copies
/// as for a folder package). Unpacked folders this site left behind earlier
/// (a closed app, a dialog closed mid-way) are removed first, except `keep`
/// (folders still in use by an unfinished deploy).
pub fn unpack_dir(target: &Path, beside: bool, keep: &[PathBuf]) -> Result<PathBuf, String> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = format!(".{name}{MARK}");
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let parent = target.parent().filter(|_| beside);
    if let Some(parent) = parent {
        for e in fs::read_dir(parent).into_iter().flatten().flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with(&prefix)
                && !keep.iter().any(|k| k.starts_with(&p))
            {
                let _ = fs::remove_dir_all(&p);
            }
        }
        let dir = parent.join(format!("{prefix}{t}"));
        if fs::create_dir(&dir).is_ok() {
            return Ok(dir);
        }
    }
    let dir = std::env::temp_dir().join(format!("{}{MARK}{t}", name.trim_start_matches('.')));
    fs::create_dir_all(&dir).map_err(|e| format!("Unpacking folder: {e}"))?;
    Ok(dir)
}

/// Whether `dir` is a folder [`unpack_dir`] made (safe to remove).
pub fn is_unpack_dir(dir: &Path) -> bool {
    dir.file_name()
        .is_some_and(|n| n.to_string_lossy().contains(MARK))
}

/// Remove an unpacked folder (only ever one of ours, by its name).
pub fn remove_unpacked(dir: &Path) {
    if is_unpack_dir(dir) {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Unpack `zip` into `into` (empty). A zip holding one folder and nothing
/// else (`publish/…`) is unpacked as its contents, unless the site has a
/// folder of that name (a zip of just `wwwroot/` is a static-only package).
pub fn unpack_zip(
    zip: &Path,
    into: &Path,
    target: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let Some(tar) = tar() else {
        return Err("This system has no tar to unpack zips with (Windows 10 1803 / Server 2019 and later have one): unzip the package and choose the folder".into());
    };
    let mut cmd = std::process::Command::new(tar);
    cmd.arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(into)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Starting tar: {e}"))?;
    // Read errors on a thread: a pipe left full would stall tar.
    let mut stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = std::io::Read::read_to_string(e, &mut s);
        }
        s
    });
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Stopped".into());
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("Unpacking: {e}")),
        }
    };
    let errors = errors.join().unwrap_or_default();
    if !status.success() {
        let first = errors
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("tar failed");
        return Err(format!("Unpacking {}: {}", zip.display(), first.trim()));
    }
    lift_single_folder(into, target)
}

/// `into/publish/*` → `into/*` when `publish` is all there is (renames).
fn lift_single_folder(into: &Path, target: &Path) -> Result<(), String> {
    let entries: Vec<_> = fs::read_dir(into)
        .map_err(|e| format!("Reading the unpacked files: {e}"))?
        .flatten()
        .collect();
    let [only] = entries.as_slice() else {
        return Ok(());
    };
    // Content folders are kept as they are, whether or not the site has one
    // yet: flattening `wwwroot/` would put its index.html over the site's.
    const CONTENT: [&str; 12] = [
        "wwwroot", "bin", "app_data", "views", "content", "scripts", "css", "js", "assets",
        "static", "public", "dist",
    ];
    let top_name = only.file_name().to_string_lossy().to_lowercase();
    if !only.file_type().is_ok_and(|t| t.is_dir())
        || target.join(only.file_name()).is_dir()
        || CONTENT.contains(&top_name.as_str())
    {
        return Ok(());
    }
    let top = only.path();
    // A child named like the folder itself would collide: move it aside first.
    let top = {
        let aside = into.join(format!(".lift-{}", std::process::id()));
        fs::rename(&top, &aside).map_err(|e| format!("Unpacking: {e}"))?;
        aside
    };
    for e in fs::read_dir(&top)
        .map_err(|e| format!("Unpacking: {e}"))?
        .flatten()
    {
        fs::rename(e.path(), into.join(e.file_name())).map_err(|e| format!("Unpacking: {e}"))?;
    }
    fs::remove_dir(&top).map_err(|e| format!("Unpacking: {e}"))
}
