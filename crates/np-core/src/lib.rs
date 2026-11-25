//! Core document model for NotePad Pro.
//!
//! Everything here is UI-free: reading a file into editable text while
//! remembering exactly how it was stored (encoding, BOM, line endings), writing
//! it back the same way, labelling paths so two `appsettings.json` tabs can be
//! told apart, and guessing a language from a file name.

mod encoding;
mod environment;
mod file;
mod labels;
mod language;
mod paths;
pub mod priority;

pub use encoding::{
    LineEnding, TextEncoding, decode, decode_as, decode_as_checked, encode, unencodable,
};
pub use environment::{Environment, Risk, Segment, breadcrumb, detect_environment};
pub use file::{
    DiskStamp, FileError, LoadedFile, clean_path, disk_stamp, interrupted_saves, load, save_atomic,
};
pub use labels::{display_path, tab_labels};
pub use language::{FileKind, detect_kind, highlight_language};
pub use paths::{AppDir, app_dir, portable_root};
