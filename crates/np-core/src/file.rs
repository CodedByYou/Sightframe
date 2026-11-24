//! Reading and writing documents on disk.

use std::{
    fs,
    io::Write,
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
        stamp: disk_stamp(path),
    })
}

/// Write `text` to `path` with the given encoding and line ending.
///
/// Writes to a temporary file in the same folder and renames it over the
/// target, so a crash or full disk never leaves a half-written config behind.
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
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "untitled".into());
    let tmp = dir.join(format!(
        ".{file_name}.notepadpro-{}.tmp",
        std::process::id()
    ));

    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        if let Ok(meta) = fs::metadata(path) {
            // Keep the original permissions (read-only bits, unix modes).
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, path)
    })();

    if let Err(err) = result {
        let _ = fs::remove_file(&tmp);
        return Err(FileError::io(path, err));
    }
    Ok((bytes, disk_stamp(path)))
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
}
