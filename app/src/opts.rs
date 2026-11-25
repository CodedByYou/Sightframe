//! Benchmark switches for memory/speed optimizations. Every optimization is on
//! by default; `NOTEPADPRO_OPT_OFF=lexer,stream` turns the named ones off so
//! `scripts/bench-json.sh` can measure each one on its own.

use std::sync::OnceLock;

/// Lazy JSON colouring of the visible lines only (instead of tree-sitter).
pub const LEXER: &str = "lexer";
/// One streaming pass for the health check and folds (no token list or tree).
pub const STREAM: &str = "stream";
/// Build the key list only while the Keys panel is open.
pub const LAZY_KEYS: &str = "lazykeys";
/// No syntax colouring for XML/YAML files of 8 MB and up.
pub const PLAIN_LARGE: &str = "plainlarge";

pub fn on(name: &str) -> bool {
    static OFF: OnceLock<Vec<String>> = OnceLock::new();
    let off = OFF.get_or_init(|| {
        std::env::var("NOTEPADPRO_OPT_OFF")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    });
    !off.iter().any(|o| o == name || o == "all")
}
