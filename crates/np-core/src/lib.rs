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

pub use encoding::{LineEnding, TextEncoding, decode, decode_as, encode, unencodable};
pub use environment::{Environment, Risk, Segment, breadcrumb, detect_environment};
pub use file::{DiskStamp, FileError, LoadedFile, clean_path, disk_stamp, load, save_atomic};
pub use labels::{display_path, tab_labels};
pub use language::{FileKind, detect_kind, highlight_language};
