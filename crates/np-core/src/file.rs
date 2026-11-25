//! Reading and writing documents on disk.

use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use crate::encoding::{LineEnding, TextEncoding, decode, encode};

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} looks like a binary file")]
    Binary(PathBuf),
    #[error(
        "Not saved: \"{ch}\" cannot be stored as {encoding}. Switch the encoding to UTF-8 (status bar) and save again."
    )]
    Unencodable { ch: char, encoding: &'static str },
    #[error("Not saved: {} is read-only. Use Save As, or clear its read-only flag.", .0.display())]
    ReadOnly(PathBuf),
    #[error(
        "Not saved: {} is open in another program that does not allow changes. Close it there (or wait a moment) and save again.",
        .0.display()
    )]
    Locked(PathBuf),
}

impl FileError {
    fn io(path: &Path, source: std::io::Error) -> Self {
        FileError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Identifies one version of a file on disk, so the app can notice when a
/// deployment replaced it underneath an open tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

/// An absolute, symlink-resolved path without Windows' `\\\\?\\` verbatim
/// prefix, so it reads normally in the UI and matches IIS config paths.
pub fn clean_path(path: &Path) -> PathBuf {
    let full = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim(full)
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

pub fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(DiskStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

#[derive(Clone, Debug)]
pub struct LoadedFile {
    pub path: PathBuf,
    /// Editor text with `\n` newlines.
    pub text: String,
    /// The exact bytes on disk, for history snapshots.
    pub bytes: Vec<u8>,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub mixed_line_endings: bool,
    /// Some bytes were invalid for `encoding` and are shown as U+FFFD.
    pub lossy: bool,
    pub stamp: Option<DiskStamp>,
}

pub fn load(path: &Path) -> Result<LoadedFile, FileError> {
    let bytes = fs::read(path).map_err(|e| FileError::io(path, e))?;
    if looks_binary(&bytes) {
        return Err(FileError::Binary(path.to_path_buf()));
    }
    let decoded = decode(&bytes);
    Ok(LoadedFile {
        path: path.to_path_buf(),
        text: decoded.text,
        bytes,
        encoding: decoded.encoding,
        line_ending: decoded.line_ending,
        mixed_line_endings: decoded.mixed_line_endings,
        lossy: decoded.lossy,
        stamp: disk_stamp(path),
    })
}

/// Write `text` to `path` with the given encoding and line ending.
///
/// The new bytes go to a temporary file in the same folder, which then replaces
/// the original in one step: a crash, a kill or a full disk leaves either the
/// old file or the new one, never half of each (`tests/interrupted_save.rs`).
///
/// - A symlink is followed: its target is replaced and the link kept.
/// - The original's permissions are kept: the mode, and the owner when allowed
///   (Unix); ACLs and extended attributes (macOS); the ACL, alternate data
///   streams, creation time, encryption and compression (Windows, through
///   `ReplaceFileW`).
/// - A read-only file is refused (`FileError::ReadOnly`), and so is a file
///   another program holds open without letting others write
///   (`FileError::Locked`, after a few short retries for virus scanners).
/// - When the folder does not let us create the temporary file but the file
///   itself is writable (common for IIS folders), or Windows refuses the
///   replace, the file is written in place: not atomic, but the app keeps a
///   History snapshot of the previous version before every save.
///
/// A crash between writing and replacing leaves the temporary file behind;
/// `interrupted_saves` finds it.
///
/// Returns the bytes written and the new disk stamp.
pub fn save_atomic(
    path: &Path,
    text: &str,
    encoding: TextEncoding,
    line_ending: LineEnding,
) -> Result<(Vec<u8>, Option<DiskStamp>), FileError> {
    if let Some(ch) = crate::encoding::unencodable(text, encoding) {
        return Err(FileError::Unencodable {
            ch,
            encoding: encoding.label(),
        });
    }
    let bytes = encode(text, encoding, line_ending);
    let target = follow_link(path);
    write_bytes(&target, &bytes)?;
    Ok((bytes, disk_stamp(&target)))
}

/// A symlink's target (so saving replaces the target, not the link); any
/// other path as is.
fn follow_link(path: &Path) -> PathBuf {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        _ => path.to_path_buf(),
    }
}

fn write_bytes(target: &Path, bytes: &[u8]) -> Result<(), FileError> {
    let existing = match fs::metadata(target) {
        Ok(meta) => {
            if meta.permissions().readonly() {
                return Err(FileError::ReadOnly(target.to_path_buf()));
            }
            // Can we change it at all? Also notices a file another program holds
            // open without write sharing (Windows), before anything is written.
            retry_locked(|| fs::OpenOptions::new().write(true).open(target).map(drop))
                .map_err(|e| classify(target, e))?;
            true
        }
        Err(_) => false,
    };

    let tmp = temp_path(target, "tmp");
    let mut created = false;
    let written = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        created = true;
        f.write_all(bytes)?;
        if existing {
            platform::copy_metadata(target, &tmp, &f);
        }
        f.sync_all()
    })();
    if let Err(e) = written {
        // Only remove what this save created (never someone else's file).
        if created {
            platform::discard(&tmp);
        }
        // The folder may not let us create files while the file itself is
        // writable (checked above): write it in place.
        if existing && e.kind() == ErrorKind::PermissionDenied {
            return write_in_place(target, bytes);
        }
        return Err(classify(target, e));
    }

    match platform::replace(&tmp, target, existing) {
        Ok(()) => Ok(()),
        Err(Replace::InPlace) => {
            platform::discard(&tmp);
            write_in_place(target, bytes)
        }
        Err(Replace::Failed(e)) => {
            platform::discard(&tmp);
            Err(classify(target, e))
        }
    }
}

/// Overwrite the file's bytes, keeping the file itself (and with it every
/// permission, link and stream it has).
fn write_in_place(target: &Path, bytes: &[u8]) -> Result<(), FileError> {
    (|| {
        let mut f = fs::OpenOptions::new().write(true).truncate(true).open(target)?;
        f.write_all(bytes)?;
        f.sync_all()
    })()
    .map_err(|e| classify(target, e))
}

enum Replace {
    /// The temporary file could not take the original's place, but the
    /// original can be written: fall back to writing it in place.
    InPlace,
    Failed(std::io::Error),
}

/// `.{name}.notepadpro-{pid}-{n}.{ext}` beside `target`: unique per save, so
/// a file left by an earlier process with the same id is never reused.
fn temp_path(target: &Path, ext: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    dir.join(format!(
        ".{}{}{}-{}{n}.{ext}",
        file_name(target),
        TEMP_MARK,
        std::process::id(),
        nanos
    ))
}

const TEMP_MARK: &str = ".notepadpro-";

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "untitled".into())
}

/// Files a save of `path` left behind when it was interrupted (the app was
/// killed or the machine lost power between writing and replacing): the new
/// version (`.tmp`) or, on Windows, the old one (`.bak`). The file at `path` is
/// complete either way; these may hold the only copy of the edits being saved.
///
/// Files changed in the last `min_age` are left out: another instance may be
/// saving right now.
pub fn interrupted_saves(path: &Path, min_age: std::time::Duration) -> Vec<PathBuf> {
    let target = follow_link(path);
    let Some(dir) = target.parent() else {
        return Vec::new();
    };
    let prefix = format!(".{}{}", file_name(&target), TEMP_MARK);
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix(&prefix).is_some_and(|rest| {
                let (id, ext) = rest.split_once('.').unwrap_or((rest, ""));
                !id.is_empty()
                    && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                    && (ext == "tmp" || ext == "bak")
            })
        })
        .filter(|e| {
            e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_none_or(|age| age >= min_age)
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Retry a few times (~0.4 s in all) while another program briefly holds the
/// file: virus scanners and backup agents open files right after they change.
fn retry_locked<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut wait = 25;
    loop {
        match f() {
            Err(e) if is_locked(&e) && wait <= 200 => {
                std::thread::sleep(std::time::Duration::from_millis(wait));
                wait *= 2;
            }
            r => return r,
        }
    }
}

/// Sharing or lock violation (Windows): another program has the file open.
fn is_locked(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
}

fn classify(path: &Path, e: std::io::Error) -> FileError {
    if is_locked(&e) {
        FileError::Locked(path.to_path_buf())
    } else {
        FileError::io(path, e)
    }
}

#[cfg(unix)]
mod platform {
    use super::Replace;
    use std::{fs, path::Path};

    /// Mode, owner (when allowed: changing it needs privileges unless it is
    /// ours), and on macOS ACLs and extended attributes.
    pub(super) fn copy_metadata(from: &Path, to: &Path, file: &fs::File) {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = fs::metadata(from) {
            let _ = file.set_permissions(meta.permissions());
            let _ = std::os::unix::fs::fchown(file, Some(meta.uid()), Some(meta.gid()));
        }
        #[cfg(target_os = "macos")]
        {
            use std::{ffi::CString, os::unix::ffi::OsStrExt};
            unsafe extern "C" {
                fn copyfile(from: *const i8, to: *const i8, state: *mut std::ffi::c_void, flags: u32) -> i32;
            }
            const COPYFILE_ACL: u32 = 1 << 0;
            const COPYFILE_XATTR: u32 = 1 << 2;
            if let (Ok(a), Ok(b)) = (
                CString::new(from.as_os_str().as_bytes()),
                CString::new(to.as_os_str().as_bytes()),
            ) {
                // SAFETY: two valid C strings; no state.
                unsafe { copyfile(a.as_ptr(), b.as_ptr(), std::ptr::null_mut(), COPYFILE_ACL | COPYFILE_XATTR) };
            }
        }
    }

    /// Remove an unused temporary file. It carries the original's ACL, which
    /// may forbid deleting it (macOS): drop the ACL first.
    pub(super) fn discard(tmp: &Path) {
        if fs::remove_file(tmp).is_ok() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            use std::{ffi::CString, os::unix::ffi::OsStrExt};
            unsafe extern "C" {
                fn acl_init(count: i32) -> *mut std::ffi::c_void;
                fn acl_set_file(path: *const i8, kind: u32, acl: *mut std::ffi::c_void) -> i32;
                fn acl_free(p: *mut std::ffi::c_void) -> i32;
            }
            const ACL_TYPE_EXTENDED: u32 = 0x100;
            if let Ok(p) = CString::new(tmp.as_os_str().as_bytes()) {
                // SAFETY: an empty ACL from acl_init, freed after use; a valid C string.
                unsafe {
                    let acl = acl_init(0);
                    if !acl.is_null() {
                        acl_set_file(p.as_ptr(), ACL_TYPE_EXTENDED, acl);
                        acl_free(acl);
                    }
                }
            }
            let _ = fs::remove_file(tmp);
        }
    }

    pub(super) fn replace(tmp: &Path, target: &Path, existing: bool) -> Result<(), Replace> {
        match fs::rename(tmp, target) {
            Ok(()) => {}
            // Replacing is refused (e.g. an ACL denies deleting the file) while
            // writing it is allowed (checked before): write it in place.
            Err(e) if existing && e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(Replace::InPlace);
            }
            Err(e) => return Err(Replace::Failed(e)),
        }
        // Make the rename itself durable.
        if let Some(dir) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = fs::File::open(dir).and_then(|d| d.sync_all());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use super::{Replace, retry_locked, temp_path};
    use std::{fs, io, os::windows::ffi::OsStrExt, path::Path};
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW, ReplaceFileW};

    /// `ReplaceFileW` carries the original's ACL, streams and dates over.
    pub(super) fn copy_metadata(_from: &Path, _to: &Path, _file: &fs::File) {}

    pub(super) fn discard(tmp: &Path) {
        let _ = fs::remove_file(tmp);
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_UNABLE_TO_REMOVE_REPLACED: i32 = 1175;
    const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

    pub(super) fn replace(tmp: &Path, target: &Path, existing: bool) -> Result<(), Replace> {
        let (t, r) = (wide(tmp), wide(target));
        if !existing {
            // SAFETY: two NUL-terminated paths.
            let ok = unsafe { MoveFileExW(t.as_ptr(), r.as_ptr(), MOVEFILE_WRITE_THROUGH) };
            return if ok != 0 { Ok(()) } else { Err(Replace::Failed(io::Error::last_os_error())) };
        }
        // With a backup name, a failed replace leaves both files under their
        // own names (1175, 1176), or the original under the backup name (1177).
        let backup = temp_path(target, "bak");
        let b = wide(&backup);
        let result = retry_locked(|| {
            // SAFETY: NUL-terminated paths; no flags, no reserved pointers.
            let ok = unsafe { ReplaceFileW(r.as_ptr(), t.as_ptr(), b.as_ptr(), 0, std::ptr::null(), std::ptr::null()) };
            if ok != 0 {
                return Ok(());
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) {
                // The original is at `backup`: put it back.
                // SAFETY: NUL-terminated paths.
                unsafe { MoveFileExW(b.as_ptr(), r.as_ptr(), MOVEFILE_WRITE_THROUGH) };
            }
            // Retried like a lock: a scanner holding the old file makes it fail.
            if e.raw_os_error() == Some(ERROR_UNABLE_TO_REMOVE_REPLACED) {
                return Err(io::Error::from_raw_os_error(32));
            }
            Err(e)
        });
        match result {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
                Ok(())
            }
            // No right to delete or to re-apply the ACL, or another program
            // holds the file open without delete sharing (but with write
            // sharing, checked before): write it in place instead.
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | 32 | 33)) => {
                Err(Replace::InPlace)
            }
            Err(e) => Err(Replace::Failed(e)),
        }
    }
}

fn looks_binary(bytes: &[u8]) -> bool {
    // UTF-16 text is full of NULs, so only judge files without a UTF-16 BOM.
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes.iter().take(8000).any(|b| *b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_then_save_is_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.config");
        let original = b"\xEF\xBB\xBF<?xml version=\"1.0\"?>\r\n<configuration>\r\n  <appSettings />\r\n</configuration>\r\n";
        fs::write(&path, original).unwrap();

        let loaded = load(&path).unwrap();
        save_atomic(&path, &loaded.text, loaded.encoding, loaded.line_ending).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        // No temp files left behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\C:\inetpub\api")),
            PathBuf::from(r"C:\inetpub\api")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\srv\share\a")),
            PathBuf::from(r"\\srv\share\a")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from("/srv/a")),
            PathBuf::from("/srv/a")
        );
    }

    #[test]
    fn binary_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.dll");
        fs::write(&path, [0x4D, 0x5A, 0x00, 0x00]).unwrap();
        assert!(matches!(load(&path), Err(FileError::Binary(_))));
    }

    fn save(path: &Path, text: &str) -> Result<(), FileError> {
        save_atomic(path, text, TextEncoding::Utf8, LineEnding::Lf).map(drop)
    }

    #[test]
    fn new_file_and_no_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appsettings.json");
        save(&path, "{}\n").unwrap();
        save(&path, "{ \"a\": 1 }\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{ \"a\": 1 }\n");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(interrupted_saves(&path, std::time::Duration::ZERO).is_empty());
    }

    #[test]
    fn read_only_files_are_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.config");
        fs::write(&path, "old").unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms.clone()).unwrap();
        assert!(matches!(save(&path, "new"), Err(FileError::ReadOnly(_))));
        assert_eq!(fs::read(&path).unwrap(), b"old");
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&path, perms).unwrap();
    }

    #[test]
    fn stray_temp_files_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.config");
        fs::write(&path, "old").unwrap();
        fs::write(dir.path().join(".web.config.notepadpro-4242-12.tmp"), "new").unwrap();
        fs::write(dir.path().join(".web.config.notepadpro-77-3.bak"), "old").unwrap();
        // Not ours: other files, other names.
        fs::write(dir.path().join(".web.config.notepadpro-x.tmp"), "").unwrap();
        fs::write(dir.path().join(".other.config.notepadpro-1.tmp"), "").unwrap();
        let found: Vec<String> = interrupted_saves(&path, std::time::Duration::ZERO)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(found, [".web.config.notepadpro-4242-12.tmp", ".web.config.notepadpro-77-3.bak"]);
        // Fresh ones may be another instance's save in progress.
        assert!(interrupted_saves(&path, std::time::Duration::from_secs(60)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unix_mode_and_symlinks_are_kept() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.json");
        fs::write(&real, "{}").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("link.json");
        symlink(&real, &link).unwrap();

        save(&link, "{\"a\":1}").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"{\"a\":1}");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
    }

    /// A folder we cannot create files in, holding a file we may change
    /// (how IIS folders are often set up): saved in place.
    #[cfg(unix)]
    #[test]
    fn unwritable_folder_saves_in_place() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("site");
        fs::create_dir(&sub).unwrap();
        let path = sub.join("web.config");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();
        let can_create = fs::write(sub.join("probe"), "").is_ok(); // true when running as root
        let result = save(&path, "new");
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
        if can_create {
            return;
        }
        result.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read_dir(&sub).unwrap().count(), 1);
    }

    /// macOS: ACL entries survive a save, including one that forbids
    /// replacing the file (then it is written in place).
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_acl_is_kept() {
        let acl = |p: &Path| {
            let out = std::process::Command::new("ls").arg("-le").arg(p).output().unwrap();
            String::from_utf8_lossy(&out.stdout).lines().skip(1).collect::<Vec<_>>().join("\n")
        };
        for entry in ["everyone allow read", "everyone deny delete"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("web.config");
            fs::write(&path, "old").unwrap();
            let ok = std::process::Command::new("chmod")
                .args(["+a", entry])
                .arg(&path)
                .status()
                .unwrap()
                .success();
            assert!(ok);
            let before = acl(&path);
            assert!(before.contains(entry.split_once(' ').unwrap().1), "{before}");
            save(&path, "new").unwrap();
            assert_eq!(acl(&path), before, "{entry}");
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "{entry}");
            let _ = std::process::Command::new("chmod").args(["-N"]).arg(&path).status();
        }
    }

    /// Windows: an explicit ACL entry survives a save (ReplaceFileW).
    #[cfg(windows)]
    #[test]
    fn windows_acl_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.config");
        fs::write(&path, "old").unwrap();
        let icacls = |args: &[&str]| {
            let out = std::process::Command::new("icacls").arg(&path).args(args).output().unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        icacls(&["/grant", "*S-1-5-32-568:(R)"]); // IIS_IUSRS, as IIS setups do
        let before = icacls(&[]);
        assert!(before.contains("IIS_IUSRS"), "{before}");
        save(&path, "new").unwrap();
        assert_eq!(icacls(&[]), before);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    /// Windows: a file another program holds without write sharing is
    /// reported as locked (after short retries) and left as it was.
    #[cfg(windows)]
    #[test]
    fn windows_locked_file_is_reported() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.config");
        fs::write(&path, "old").unwrap();
        let holder = fs::OpenOptions::new().read(true).share_mode(1 /* read only */).open(&path).unwrap();
        let t = std::time::Instant::now();
        assert!(matches!(save(&path, "new"), Err(FileError::Locked(_))));
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
        drop(holder);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        save(&path, "new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }
}

