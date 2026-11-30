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
///   (Unix); ACLs and extended attributes (macOS); the ACL (explicit entries;
///   inherited ones come from the same folder), creation time and the
///   hidden / system / archive attributes (Windows). Not kept on Windows: the
///   owner (it becomes the account saving) and alternate data streams.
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

/// Save `bytes` to a user's file as a save does (a temp file with the
/// file's permissions and dates, renamed over it; retried while a virus
/// scanner holds the file). For restoring a stored version.
pub fn save_bytes(path: &Path, bytes: &[u8]) -> Result<Option<DiskStamp>, FileError> {
    let target = follow_link(path);
    write_bytes(&target, bytes)?;
    Ok(disk_stamp(&target))
}

/// Write one of the app's own files (an index, a stored version, a draft) in
/// one step: a uniquely named temp file next to it, flushed to disk, then
/// renamed over it (retried while a virus scanner holds it). Never written in
/// place: a reader sees the old file or the new one, never half of one.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = temp_path(path, "tmp");
    let written = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })();
    if let Err(e) = written {
        platform::discard(&tmp);
        return Err(e);
    }
    match platform::replace(&tmp, path, path.exists()) {
        Ok(()) => Ok(()),
        Err(Replace::InPlace) => {
            platform::discard(&tmp);
            Err(std::io::Error::other(format!("{} is in use", path.display())))
        }
        Err(Replace::Failed(e)) => {
            platform::discard(&tmp);
            Err(e)
        }
    }
}

/// An exclusive hold on a folder of the app's data (one history, one
/// tracked folder) across its read-change-write, between processes: on
/// Windows every opened file may start another Sightframe. Let go when
/// dropped, or by the system when the process ends however it ends.
pub struct FolderLock(#[allow(dead_code)] fs::File);

impl FolderLock {
    /// Waits up to `wait` for another process to finish.
    ///
    /// The wait is the system's own blocking lock, on a helper thread, so
    /// waiters are served as the lock frees up. Polling with `try_lock` was
    /// not fair: a window storing several versions in a row took the lock
    /// back the moment it let go, and one waiting in another window could
    /// lose every race until it gave up. If the caller gives up, the helper
    /// keeps waiting and lets go at once when it gets the lock.
    pub fn acquire(dir: &Path, wait: std::time::Duration) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(".lock"))?;
        match f.try_lock() {
            Ok(()) => return Ok(Self(f)),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("folder lock".into())
            .spawn(move || {
                // Dropped unsent (unlocked) if the caller stopped waiting.
                let _ = tx.send(f.lock().map(|()| f));
            })?;
        match rx.recv_timeout(wait) {
            Ok(Ok(f)) => Ok(Self(f)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(std::io::Error::new(ErrorKind::WouldBlock, format!("{} is busy in another window", dir.display()))),
        }
    }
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

/// Replace `target` with a copy of `source` (any size, streamed) in one
/// step, as saves do: the copy is written next to `target` (so it gets that
/// folder's permissions), takes the original's ACL and dates, and is renamed
/// over it. Unlike a save it never writes in place: a half-copied program
/// file is worse than a clear error. A missing `target` is created.
pub fn replace_file_from(source: &Path, target: &Path) -> Result<(), FileError> {
    let target = follow_link(target);
    let target = target.as_path();
    let existing = match fs::metadata(target) {
        Ok(meta) => {
            if meta.permissions().readonly() {
                return Err(FileError::ReadOnly(target.to_path_buf()));
            }
            retry_locked(|| fs::OpenOptions::new().write(true).open(target).map(drop))
                .map_err(|e| classify(target, e))?;
            true
        }
        Err(_) => false,
    };
    let tmp = temp_path(target, "tmp");
    let mut created = false;
    let written = (|| {
        let mut from = fs::File::open(source)?;
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        created = true;
        std::io::copy(&mut from, &mut f)?;
        if existing {
            platform::copy_metadata(target, &tmp, &f);
        }
        f.sync_all()
    })();
    if let Err(e) = written {
        if created {
            platform::discard(&tmp);
        }
        return Err(classify(target, e));
    }
    match platform::replace(&tmp, target, existing) {
        Ok(()) => Ok(()),
        Err(Replace::InPlace) => {
            platform::discard(&tmp);
            Err(FileError::Locked(target.to_path_buf()))
        }
        Err(Replace::Failed(e)) => {
            platform::discard(&tmp);
            Err(classify(target, e))
        }
    }
}

/// Move `staged` (a complete file on the same volume, e.g. prepared next
/// to the site) over `target` in one rename, after giving it the original's
/// ACL and dates. Near-instant whatever the size. Never writes in place.
pub fn replace_file_with(staged: &Path, target: &Path) -> Result<(), FileError> {
    let target = follow_link(target);
    let target = target.as_path();
    let existing = match fs::metadata(target) {
        Ok(meta) => {
            if meta.permissions().readonly() {
                return Err(FileError::ReadOnly(target.to_path_buf()));
            }
            retry_locked(|| fs::OpenOptions::new().write(true).open(target).map(drop))
                .map_err(|e| classify(target, e))?;
            true
        }
        Err(_) => false,
    };
    if existing {
        let f = fs::OpenOptions::new().write(true).open(staged).map_err(|e| classify(staged, e))?;
        platform::copy_metadata(target, staged, &f);
    }
    match platform::replace(staged, target, existing) {
        Ok(()) => Ok(()),
        Err(Replace::InPlace) => Err(FileError::Locked(target.to_path_buf())),
        Err(Replace::Failed(e)) => Err(classify(target, e)),
    }
}

/// Overwrite the file's bytes, keeping the file itself (and with it every
/// permission, link and stream it has).
fn write_in_place(target: &Path, bytes: &[u8]) -> Result<(), FileError> {
    IN_PLACE_SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    (|| {
        let mut f = fs::OpenOptions::new().write(true).truncate(true).open(target)?;
        f.write_all(bytes)?;
        f.sync_all()
    })()
    .map_err(|e| classify(target, e))
}

/// Saves written in place (not one rename) since the process started: a
/// reader could see them half written. For tests and diagnostics.
static IN_PLACE_SAVES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[doc(hidden)]
pub fn in_place_saves() -> usize {
    IN_PLACE_SAVES.load(std::sync::atomic::Ordering::Relaxed)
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
/// version (`.tmp`), or the old one (`.bak`, left by earlier versions on
/// Windows, which replaced in two steps). The file at `path` is complete
/// either way; these may hold the only copy of the edits being saved.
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
fn retry_locked<T>(f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    retry_while(f, is_locked, 200)
}

/// Retry `f` while `transient` says its error may pass, waiting 25, 50, …
/// up to `max_wait` ms between tries.
fn retry_while<T>(
    mut f: impl FnMut() -> std::io::Result<T>,
    transient: impl Fn(&std::io::Error) -> bool,
    max_wait: u64,
) -> std::io::Result<T> {
    let mut wait = 25;
    loop {
        match f() {
            Err(e) if transient(&e) && wait <= max_wait => {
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
    use super::Replace;
    use std::{fs, io, os::windows::ffi::OsStrExt, os::windows::io::AsRawHandle, path::Path};
    use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorControl, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED,
        FILE_ATTRIBUTE_SYSTEM, FILE_BASIC_INFO, FILE_RENAME_INFO, FileBasicInfo, FileRenameInfoEx,
        GetFileInformationByHandleEx, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        SetFileInformationByHandle,
    };

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// Give the new file (`to`, open as `file`) what the original has, before
    /// it takes the original's place: the ACL, the creation time and the
    /// hidden / system / archive attributes. Best effort, like on Unix.
    pub(super) fn copy_metadata(from: &Path, to: &Path, file: &fs::File) {
        copy_dacl(from, to);
        copy_basic_info(from, file);
    }

    /// The original's explicit ACL entries; inherited entries are worked out
    /// again from the folder (the same one), or not at all when the original
    /// does not inherit (a protected ACL).
    fn copy_dacl(from: &Path, to: &Path) {
        let (f, t) = (wide(from), wide(to));
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: NUL-terminated path; out-pointers to locals; `sd` is freed
        // with LocalFree below, and `dacl` points into it.
        unsafe {
            let err = GetNamedSecurityInfoW(
                f.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            );
            if err != 0 || sd.is_null() {
                return;
            }
            let (mut control, mut revision) = (0u16, 0u32);
            let protected = GetSecurityDescriptorControl(sd, &mut control, &mut revision) != 0
                && control & SE_DACL_PROTECTED != 0;
            let inherit = if protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
            SetNamedSecurityInfoW(
                t.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inherit,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            );
            LocalFree(sd as HLOCAL);
        }
    }

    fn copy_basic_info(from: &Path, file: &fs::File) {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        // Attributes only: works while another program has the file open.
        let Ok(orig) = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(7) // read, write, delete
            .open(from)
        else {
            return;
        };
        let mut info = FILE_BASIC_INFO::default();
        let size = std::mem::size_of::<FILE_BASIC_INFO>() as u32;
        // SAFETY: live handles; a FILE_BASIC_INFO of the size passed.
        unsafe {
            if GetFileInformationByHandleEx(orig.as_raw_handle(), FileBasicInfo, (&raw mut info).cast(), size) == 0 {
                return;
            }
            let keep = FILE_ATTRIBUTE_HIDDEN
                | FILE_ATTRIBUTE_SYSTEM
                | FILE_ATTRIBUTE_ARCHIVE
                | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
            let set = FILE_BASIC_INFO {
                CreationTime: info.CreationTime,
                // Zero leaves a time as it is (the write time is the save's).
                LastAccessTime: 0,
                LastWriteTime: 0,
                ChangeTime: 0,
                // Zero leaves the attributes as they are.
                FileAttributes: info.FileAttributes & keep,
            };
            SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo, (&raw const set).cast(), size);
        }
    }

    /// Remove an unused temporary file. It carries the original's ACL, which
    /// may not let us delete it; as its owner we may reset the ACL first.
    pub(super) fn discard(tmp: &Path) {
        if fs::remove_file(tmp).is_ok() {
            return;
        }
        let t = wide(tmp);
        // SAFETY: NUL-terminated path; a null DACL (full access) set by the
        // file's owner.
        unsafe {
            SetNamedSecurityInfoW(
                t.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            );
        }
        let _ = fs::remove_file(tmp);
    }

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const FILE_RENAME_FLAG_REPLACE_IF_EXISTS: u32 = 0x1;
    const FILE_RENAME_FLAG_POSIX_SEMANTICS: u32 = 0x2;

    /// Rename `tmp` over `target` with POSIX semantics (Windows 10 1809 /
    /// Server 2019 and later, NTFS): one step, and it works while other
    /// programs have `target` open (IIS reading web.config, a log tail) as
    /// long as they share delete, which almost all readers do. They keep
    /// reading the old file; whoever opens the path next gets the new one.
    fn posix_rename(tmp: &Path, target: &Path) -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        let f = fs::OpenOptions::new().access_mode(DELETE).share_mode(7).open(tmp)?;
        let target = std::path::absolute(target)?;
        let name: Vec<u16> = target.as_os_str().encode_wide().collect();
        let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        let size = offset + (name.len() + 1) * 2;
        // u64s: aligned for FILE_RENAME_INFO; zeroed, so the name ends in NUL.
        let mut buf = vec![0u64; size.div_ceil(8)];
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: `buf` is large enough and aligned for the header plus the
        // name; the handle is open with DELETE access.
        let ok = unsafe {
            (*info).Anonymous.Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
            (*info).RootDirectory = std::ptr::null_mut();
            (*info).FileNameLength = (name.len() * 2) as u32;
            let dst = buf.as_mut_ptr().cast::<u8>().add(offset).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), dst, name.len());
            SetFileInformationByHandle(f.as_raw_handle(), FileRenameInfoEx, buf.as_ptr().cast(), size as u32)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // The handle now names `target`: make the rename durable.
        let _ = f.sync_all();
        Ok(())
    }

    fn move_file(tmp: &Path, target: &Path, existing: bool) -> io::Result<()> {
        let (t, r) = (wide(tmp), wide(target));
        let flags = MOVEFILE_WRITE_THROUGH | if existing { MOVEFILE_REPLACE_EXISTING } else { 0 };
        // SAFETY: two NUL-terminated paths.
        if unsafe { MoveFileExW(t.as_ptr(), r.as_ptr(), flags) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// One rename that replaces the original: there is no moment without a
    /// file at `target` (unlike `ReplaceFileW`, which renames the original
    /// away first, so a kill between its two steps left no file).
    pub(super) fn replace(tmp: &Path, target: &Path, existing: bool) -> Result<(), Replace> {
        // Access denied is retried too: replacing a file another program has
        // open without delete sharing (a virus scanner looking at the last
        // save) is refused with it, and that passes in a moment. Only when it
        // lasts is the file written in place (not atomic).
        let transient = |e: &io::Error| super::is_locked(e) || (existing && e.raw_os_error() == Some(ERROR_ACCESS_DENIED));
        let result = super::retry_while(|| {
            if !existing {
                return move_file(tmp, target, false);
            }
            match posix_rename(tmp, target) {
                // FAT, some network shares, older Windows: a plain replacing
                // move (refused while another program has the file open).
                Err(e) if matches!(e.raw_os_error(), Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)) => {
                    move_file(tmp, target, true)
                }
                r => r,
            }
        }, transient, 400);
        match result {
            Ok(()) => Ok(()),
            // No right to replace the original, or another program holds it
            // open without delete sharing (but with write sharing, checked
            // before): write it in place instead (a History snapshot of the
            // old version is kept first).
            Err(e) if existing && matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | 32 | 33)) => {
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

