//! Folder links for release folders: `Site\current` → `Site\.releases\<id>`.
//!
//! On Windows these are junctions (mount points): they need no special
//! rights, IIS follows them, and one can be pointed somewhere else in place
//! (`FSCTL_SET_REPARSE_POINT` on the existing junction: readers never see it
//! missing). Elsewhere (tests on macOS / Linux) they are symbolic links,
//! re-pointed by renaming a new link over the old one, also in one step.
//!
//! A link is removed as a link, never by walking into it: the folder it
//! points to (a release, or the real `logs` folder) is not touched.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Is `path` a link (junction or symbolic link) rather than a real folder?
pub fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Where the link at `path` points (absolute).
pub fn read(path: &Path) -> io::Result<PathBuf> {
    // On Windows std strips the junction's `\??\` prefix.
    fs::read_link(path)
}

/// Make a new link at `path` (which must not exist) to the folder `target`
/// (absolute).
pub fn make(path: &Path, target: &Path) -> io::Result<()> {
    check_target(target)?;
    #[cfg(windows)]
    {
        fs::create_dir(path)?;
        if let Err(e) = windows::set_junction(path, target) {
            let _ = fs::remove_dir(path);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, path)
    }
}

/// Point the existing link at `path` to `target` instead, in one step.
pub fn repoint(path: &Path, target: &Path) -> io::Result<()> {
    check_target(target)?;
    if !is_link(path) {
        return Err(io::Error::other(format!(
            "{} is not a link",
            path.display()
        )));
    }
    #[cfg(windows)]
    {
        windows::set_junction(path, target)
    }
    #[cfg(unix)]
    {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let tmp = path.with_file_name(format!(".{name}.relink-{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        std::os::unix::fs::symlink(target, &tmp)?;
        fs::rename(&tmp, path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }
}

/// Remove the link at `path`, leaving what it points to alone. Refuses a
/// real folder.
pub fn remove(path: &Path) -> io::Result<()> {
    if !is_link(path) {
        return Err(io::Error::other(format!(
            "{} is not a link",
            path.display()
        )));
    }
    // A junction is a directory entry; a Unix symlink is a file entry.
    #[cfg(windows)]
    {
        fs::remove_dir(path)
    }
    #[cfg(unix)]
    {
        fs::remove_file(path)
    }
}

/// Remove the folder `dir` and everything in it, removing links inside as
/// links (never following them into the folders they point to).
pub fn remove_tree(dir: &Path) -> io::Result<()> {
    if is_link(dir) {
        return remove(dir);
    }
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        let kind = fs::symlink_metadata(&p)?.file_type();
        if kind.is_symlink() {
            remove(&p)?;
        } else if kind.is_dir() {
            remove_tree(&p)?;
        } else {
            remove_file_even_read_only(&p)?;
        }
    }
    fs::remove_dir(dir)
}

fn remove_file_even_read_only(p: &Path) -> io::Result<()> {
    fs::remove_file(p).or_else(|e| {
        let mut perm = fs::metadata(p)?.permissions();
        if !perm.readonly() {
            return Err(e);
        }
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(p, perm)?;
        fs::remove_file(p)
    })
}

fn check_target(target: &Path) -> io::Result<()> {
    if !target.is_absolute() {
        return Err(io::Error::other(format!(
            "link target {} is not absolute",
            target.display()
        )));
    }
    Ok(())
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().collect()
    }

    /// Make the (empty or junction) folder `link` a junction to `target`,
    /// replacing any target it had. Layout as `mklink /J` writes it.
    pub(super) fn set_junction(link: &Path, target: &Path) -> io::Result<()> {
        // `\\?\C:\x` (from canonicalize) → `C:\x`.
        let t = target.as_os_str().to_string_lossy();
        let t = t.strip_prefix(r"\\?\").unwrap_or(&t).to_string();
        let print = wide(std::ffi::OsStr::new(&t));
        let sub = wide(std::ffi::OsStr::new(&format!(r"\??\{t}")));
        // Names with their NULs, in bytes.
        let names = (sub.len() + 1 + print.len() + 1) * 2;
        let data_len = 8 + names;
        if data_len > 16 * 1024 - 8 {
            return Err(io::Error::other("link target path too long"));
        }
        let mut buf: Vec<u8> = Vec::with_capacity(8 + data_len);
        buf.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend((data_len as u16).to_le_bytes());
        buf.extend(0u16.to_le_bytes()); // reserved
        buf.extend(0u16.to_le_bytes()); // substitute name offset
        buf.extend(((sub.len() * 2) as u16).to_le_bytes());
        buf.extend((((sub.len() + 1) * 2) as u16).to_le_bytes()); // print name offset
        buf.extend(((print.len() * 2) as u16).to_le_bytes());
        for c in sub.iter().chain(&[0]).chain(&print).chain(&[0]) {
            buf.extend(c.to_le_bytes());
        }

        let mut path = wide(link.as_os_str());
        path.push(0);
        // SAFETY: `path` is NUL-terminated; no security attributes or template.
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut returned = 0u32;
        // SAFETY: `h` is a valid handle; `buf` lives across the call and its
        // length is passed; no output buffer; synchronous (no OVERLAPPED).
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr().cast(),
                buf.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let e = io::Error::last_os_error();
        // SAFETY: `h` came from CreateFileW above and is closed once.
        unsafe { CloseHandle(h) };
        if ok == 0 { Err(e) } else { Ok(()) }
    }
}
