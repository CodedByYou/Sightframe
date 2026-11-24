//! Byte-exact round-tripping of text files.
//!
//! The editor works on `\n`-only text. On load we record the encoding and the
//! dominant line ending, and on save we put both back, so opening and saving an
//! untouched Windows config produces the same bytes.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// Not valid UTF-8 and no BOM: decoded as Windows-1252, the usual legacy
    /// encoding for Windows text files.
    Windows1252,
    /// Legacy Windows ANSI for Arabic. The default for files that are not
    /// UTF-8 on a Windows machine whose ANSI code page is 1256.
    Windows1256,
}

impl TextEncoding {
    pub fn label(self) -> &'static str {
        match self {
            TextEncoding::Utf8 => "UTF-8",
            TextEncoding::Utf8Bom => "UTF-8 BOM",
            TextEncoding::Utf16Le => "UTF-16 LE",
            TextEncoding::Utf16Be => "UTF-16 BE",
            TextEncoding::Windows1252 => "Windows-1252",
            TextEncoding::Windows1256 => "Windows-1256",
        }
    }

    /// One-line explanation for the encoding menu.
    pub fn hint(self) -> &'static str {
        match self {
            TextEncoding::Utf8 => "Default for .NET Core and most tools",
            TextEncoding::Utf8Bom => "What Visual Studio and Notepad write",
            TextEncoding::Utf16Le => "Windows \"Unicode\" (PowerShell 5 redirects)",
            TextEncoding::Utf16Be => "Rare; big-endian Unicode",
            TextEncoding::Windows1252 => "Legacy Windows ANSI (Western)",
            TextEncoding::Windows1256 => "Legacy Windows ANSI (Arabic)",
        }
    }

    pub const ALL: [TextEncoding; 6] = [
        TextEncoding::Utf8,
        TextEncoding::Utf8Bom,
        TextEncoding::Utf16Le,
        TextEncoding::Utf16Be,
        TextEncoding::Windows1252,
        TextEncoding::Windows1256,
    ];

    /// The single-byte code page behind a legacy encoding.
    fn legacy(self) -> Option<&'static encoding_rs::Encoding> {
        match self {
            TextEncoding::Windows1252 => Some(encoding_rs::WINDOWS_1252),
            TextEncoding::Windows1256 => Some(encoding_rs::WINDOWS_1256),
            _ => None,
        }
    }

    /// What a file that is not valid UTF-8 (and has no BOM) is read as:
    /// the machine's ANSI code page on Windows when it is Arabic (1256),
    /// else Windows-1252.
    pub fn legacy_default() -> TextEncoding {
        #[cfg(windows)]
        {
            unsafe extern "system" {
                fn GetACP() -> u32;
            }
            // SAFETY: GetACP takes no arguments and only returns a number.
            if unsafe { GetACP() } == 1256 {
                return TextEncoding::Windows1256;
            }
        }
        TextEncoding::Windows1252
    }
}

/// The first character of `text` that `encoding` cannot store (only legacy
/// code pages can fail; Unicode encodings store everything). Saving such text
/// would otherwise write `&#1601;`-style codes in place of the letters.
pub fn unencodable(text: &str, encoding: TextEncoding) -> Option<char> {
    let enc = encoding.legacy()?;
    let mut buf = [0u8; 4];
    text.chars().filter(|c| !c.is_ascii()).find(|c| {
        let (_, _, had_errors) = enc.encode(c.encode_utf8(&mut buf));
        had_errors
    })
}

impl fmt::Display for TextEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
            LineEnding::Cr => "\r",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
            LineEnding::Cr => "CR",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            LineEnding::Lf => "Linux, macOS, Git default",
            LineEnding::CrLf => "Windows, IIS, Visual Studio",
            LineEnding::Cr => "Classic Mac OS (rare)",
        }
    }

    pub const ALL: [LineEnding; 3] = [LineEnding::Lf, LineEnding::CrLf, LineEnding::Cr];

    /// The platform default for new files.
    pub fn native() -> Self {
        if cfg!(windows) {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        }
    }
}

impl fmt::Display for LineEnding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Result of decoding: editor text (always `\n` line endings) plus how the file
/// was stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    /// True when the file mixed several line-ending styles. Saving normalises
    /// them to `line_ending`.
    pub mixed_line_endings: bool,
}

pub fn decode(bytes: &[u8]) -> Decoded {
    let (raw, encoding) = decode_bytes(bytes);
    let (line_ending, mixed) = detect_line_ending(&raw);
    let text = normalize_newlines(&raw);
    Decoded {
        text,
        encoding,
        line_ending,
        mixed_line_endings: mixed,
    }
}

/// Decode `bytes` as `encoding` regardless of what detection would pick
/// (for "Reopen with encoding"). A matching BOM is skipped.
pub fn decode_as(bytes: &[u8], encoding: TextEncoding) -> String {
    let raw = match encoding {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => {
            String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes))
                .into_owned()
        }
        TextEncoding::Utf16Le => encoding_rs::UTF_16LE
            .decode_without_bom_handling(bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes))
            .0
            .into_owned(),
        TextEncoding::Utf16Be => encoding_rs::UTF_16BE
            .decode_without_bom_handling(bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes))
            .0
            .into_owned(),
        TextEncoding::Windows1252 | TextEncoding::Windows1256 => encoding
            .legacy()
            .expect("legacy encoding")
            .decode_without_bom_handling(bytes)
            .0
            .into_owned(),
    };
    normalize_newlines(&raw)
}

/// Encode editor text (`\n` newlines) back into bytes.
pub fn encode(text: &str, encoding: TextEncoding, line_ending: LineEnding) -> Vec<u8> {
    // Pasted text can carry its own \r\n or \r; normalise first so a CRLF
    // file never gets \r\r\n.
    let normalized = normalize_newlines(text);
    let text: String = if line_ending == LineEnding::Lf {
        normalized
    } else {
        normalized.replace('\n', line_ending.as_str())
    };
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(text.len() + 3);
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            out.extend_from_slice(&[0xFF, 0xFE]);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            out.extend_from_slice(&[0xFE, 0xFF]);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
        TextEncoding::Windows1252 | TextEncoding::Windows1256 => {
            // Unstorable characters become `&#NNNN;`: callers that write to
            // disk check `unencodable` first.
            let (bytes, _, _) = encoding.legacy().expect("legacy encoding").encode(&text);
            bytes.into_owned()
        }
    }
}

fn decode_bytes(bytes: &[u8]) -> (String, TextEncoding) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (
            String::from_utf8_lossy(rest).into_owned(),
            TextEncoding::Utf8Bom,
        );
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(rest);
        return (text.into_owned(), TextEncoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, _) = encoding_rs::UTF_16BE.decode_without_bom_handling(rest);
        return (text.into_owned(), TextEncoding::Utf16Be);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), TextEncoding::Utf8),
        Err(_) => {
            let encoding = TextEncoding::legacy_default();
            let enc = encoding.legacy().expect("legacy encoding");
            let (text, _) = enc.decode_without_bom_handling(bytes);
            (text.into_owned(), encoding)
        }
    }
}

fn detect_line_ending(text: &str) -> (LineEnding, bool) {
    let bytes = text.as_bytes();
    let (mut lf, mut crlf, mut cr) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                crlf += 1;
                i += 1;
            }
            b'\r' => cr += 1,
            b'\n' => lf += 1,
            _ => {}
        }
        i += 1;
    }
    let kinds = [lf > 0, crlf > 0, cr > 0].iter().filter(|b| **b).count();
    let ending = if lf == 0 && crlf == 0 && cr == 0 {
        LineEnding::native()
    } else if crlf >= lf && crlf >= cr {
        LineEnding::CrLf
    } else if lf >= cr {
        LineEnding::Lf
    } else {
        LineEnding::Cr
    };
    (ending, kinds > 1)
}

fn normalize_newlines(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(bytes: &[u8]) {
        let d = decode(bytes);
        assert!(!d.text.contains('\r'));
        assert_eq!(
            encode(&d.text, d.encoding, d.line_ending),
            bytes,
            "{:?}",
            d.encoding
        );
    }

    #[test]
    fn utf8_crlf_roundtrips() {
        roundtrip(b"{\r\n  \"a\": 1\r\n}\r\n");
    }

    #[test]
    fn utf8_bom_roundtrips() {
        roundtrip(b"\xEF\xBB\xBF<configuration>\r\n</configuration>");
    }

    #[test]
    fn utf16_roundtrips() {
        let le = encode("<a>\nx\n</a>", TextEncoding::Utf16Le, LineEnding::CrLf);
        roundtrip(&le);
        let d = decode(&le);
        assert_eq!(d.encoding, TextEncoding::Utf16Le);
        assert_eq!(d.text, "<a>\nx\n</a>");
        let be = encode("é", TextEncoding::Utf16Be, LineEnding::Lf);
        roundtrip(&be);
    }

    #[test]
    fn windows_1252_fallback() {
        let bytes = b"caf\xE9\r\n";
        let d = decode(bytes);
        assert_eq!(d.encoding, TextEncoding::Windows1252);
        assert!(unencodable("café", TextEncoding::Windows1252).is_none());
        assert_eq!(d.text, "café\n");
        roundtrip(bytes);
    }

    #[test]
    fn stray_carriage_returns_are_normalised() {
        assert_eq!(
            encode("a\r\nb\nc\rd", TextEncoding::Utf8, LineEnding::CrLf),
            b"a\r\nb\r\nc\r\nd"
        );
        assert_eq!(
            encode("a\r\nb", TextEncoding::Utf8, LineEnding::Lf),
            b"a\nb"
        );
    }

    #[test]
    fn mixed_line_endings_are_flagged() {
        let d = decode(b"a\r\nb\r\nc\n");
        assert_eq!(d.line_ending, LineEnding::CrLf);
        assert!(d.mixed_line_endings);
        assert_eq!(d.text, "a\nb\nc\n");
    }

    #[test]
    fn arabic_legacy_and_unicode() {
        let text = "Server=db;Name=اختبار";
        // Unicode encodings store Arabic as is.
        for e in [
            TextEncoding::Utf8,
            TextEncoding::Utf8Bom,
            TextEncoding::Utf16Le,
        ] {
            assert!(unencodable(text, e).is_none());
            let bytes = encode(text, e, LineEnding::Lf);
            assert_eq!(decode_as(&bytes, e), text);
        }
        // Windows-1256 round-trips Arabic; Windows-1252 cannot hold it.
        let bytes = encode(text, TextEncoding::Windows1256, LineEnding::Lf);
        assert_eq!(bytes.len(), text.chars().count());
        assert_eq!(decode_as(&bytes, TextEncoding::Windows1256), text);
        assert_eq!(unencodable(text, TextEncoding::Windows1252), Some('ا'));
        assert!(unencodable(text, TextEncoding::Windows1256).is_none());
    }
}
