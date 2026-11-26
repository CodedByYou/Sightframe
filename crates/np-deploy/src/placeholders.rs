//! Placeholders left in configuration files: tokens a release pipeline was
//! meant to replace (`#{Db.Password}#`, `__ConnectionString__`, `$(Key)`,
//! `{{ secret }}`, `REPLACE_ME`). Deployed as is, the app runs with them.

use std::sync::OnceLock;

use regex::Regex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placeholder {
    /// The file, relative to the folder.
    pub rel: String,
    /// One-based.
    pub line: usize,
    pub text: String,
}

fn patterns() -> &'static (Regex, Regex) {
    static P: OnceLock<(Regex, Regex)> = OnceLock::new();
    P.get_or_init(|| {
        (
            Regex::new(
                r"(?x)
                \#\{[^}\r\n]{1,80}\}\#            # Octopus, Azure DevOps token replace
                | __[A-Za-z][A-Za-z0-9_.:-]{0,60}__  # __ConnectionString__
                | \$\([A-Za-z][A-Za-z0-9_.:-]{0,60}\)  # $(Key)
                | \{\{\s*[A-Za-z][^}\r\n]{0,60}\}\}    # {{ key }}
                | (?i:\b(?:replace[_-]?me|change[_-]?me|your[_-]?(?:password|server|secret|key|token)[a-z0-9_-]*)\b)",
            )
            .expect("valid"),
            // `${…}`: also NLog's own layout renderers (${basedir}), so only
            // outside NLog files.
            Regex::new(r"\$\{[A-Za-z][A-Za-z0-9_.:-]{0,60}\}").expect("valid"),
        )
    })
}

/// Placeholders in `text` (the file `rel`), at most 50.
pub fn placeholders(rel: &str, text: &str) -> Vec<Placeholder> {
    let (main, dollar_brace) = patterns();
    let nlog = rel.to_lowercase().contains("nlog") || text.contains("<nlog");
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut found: Vec<&str> = main.find_iter(line).map(|m| m.as_str()).collect();
        if !nlog {
            found.extend(dollar_brace.find_iter(line).map(|m| m.as_str()));
        }
        for f in found {
            out.push(Placeholder {
                rel: rel.to_string(),
                line: i + 1,
                text: f.to_string(),
            });
            if out.len() >= 50 {
                return out;
            }
        }
    }
    out
}
