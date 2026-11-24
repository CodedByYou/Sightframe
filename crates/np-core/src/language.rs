//! What kind of file is this?

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Json,
    Xml,
    Yaml,
    Other,
}

impl FileKind {
    /// Short label: "JSON", "XML", "YAML", "text".
    pub fn label(self) -> &'static str {
        match self {
            FileKind::Json => "JSON",
            FileKind::Xml => "XML",
            FileKind::Yaml => "YAML",
            FileKind::Other => "text",
        }
    }
}

/// Detect the structured kind of a file from its name, falling back to its
/// first non-blank character.
pub fn detect_kind(path: Option<&Path>, text: &str) -> FileKind {
    if let Some(ext) = path
        .and_then(|p| p.extension())
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
    {
        match ext.as_str() {
            "json" | "jsonc" | "json5" | "webmanifest" => return FileKind::Json,
            "yaml" | "yml" => return FileKind::Yaml,
            "xml" | "config" | "csproj" | "vbproj" | "fsproj" | "props" | "targets" | "nuspec"
            | "pubxml" | "resx" | "xaml" | "svg" | "xsd" | "xsl" | "xslt" | "manifest"
            | "settings" | "plist" | "wsdl" => return FileKind::Xml,
            _ => {}
        }
    }
    match text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .chars()
        .next()
    {
        Some('{') | Some('[') => FileKind::Json,
        Some('<') => FileKind::Xml,
        _ => FileKind::Other,
    }
}

/// The syntax-highlighting language name for a path (syntect tokens).
pub fn highlight_language(path: Option<&Path>, kind: FileKind) -> &'static str {
    let ext = path
        .and_then(|p| p.extension())
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match kind {
        FileKind::Json => return "json",
        FileKind::Xml => return "xml",
        FileKind::Yaml => return "yaml",
        FileKind::Other => {}
    }
    match ext.as_str() {
        "yml" | "yaml" => "yaml",
        "ini" | "cfg" | "conf" | "env" => "ini",
        "ps1" | "psm1" | "psd1" => "powershell",
        "sh" | "bash" | "zsh" => "bash",
        "bat" | "cmd" => "batch",
        "cs" => "c#",
        "sql" => "sql",
        "md" | "markdown" => "markdown",
        "html" | "htm" | "cshtml" | "razor" => "html",
        "css" => "css",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "toml" => "toml",
        "rs" => "rust",
        "py" => "python",
        "log" => "log",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_iis_files() {
        assert_eq!(
            detect_kind(Some(Path::new("web.config")), ""),
            FileKind::Xml
        );
        assert_eq!(
            detect_kind(Some(Path::new("appsettings.Production.json")), ""),
            FileKind::Json
        );
        assert_eq!(detect_kind(None, "  <configuration/>"), FileKind::Xml);
        assert_eq!(
            detect_kind(Some(Path::new("notes.txt")), "hello"),
            FileKind::Other
        );
    }
}
