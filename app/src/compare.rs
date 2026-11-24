//! A compare tab: two sides (open tabs, a file, or a snapshot), optionally
//! narrowed to one section, with ignore rules. Key-level changes on top, the
//! line diff below. Sides that are open tabs stay live and can receive values.

use gpui_kit::component::diff::{Diff, DiffFile, DiffMode, DiffState};
use gpui_kit::*;
use np_core::FileKind;
use np_diff::{Change, StructuralError, Structure};
use regex::Regex;

use crate::settings::Settings;

#[derive(Clone, Debug)]
pub struct Side {
    pub title: String,
    /// The open tab this side shows, if any. Such sides follow edits and can
    /// receive copied values.
    pub doc: Option<u64>,
    pub text: String,
}

pub struct CompareView {
    pub id: u64,
    pub file_name: String,
    pub kind: FileKind,
    pub left: Side,
    pub right: Side,
    /// Narrow everything to this section (`ConnectionStrings`,
    /// `configuration/appSettings`).
    pub section: Option<String>,
    pub sections: Vec<String>,
    pub diff: Option<Entity<DiffState>>,
    pub identical: bool,
    pub parse_error: Option<String>,
    pub changes: Option<Vec<Change>>,
    pub structure_error: Option<String>,
    pub added: usize,
    pub removed: usize,
    pub hidden_lines: usize,
    pub split: bool,
    pub show_ignored: bool,
}

impl CompareView {
    pub fn new(
        id: u64,
        file_name: &str,
        kind: FileKind,
        left: Side,
        right: Side,
        settings: &Settings,
        cx: &mut App,
    ) -> Self {
        let mut view = Self {
            id,
            file_name: file_name.to_string(),
            kind,
            left,
            right,
            section: None,
            sections: Vec::new(),
            diff: None,
            identical: false,
            parse_error: None,
            changes: None,
            structure_error: None,
            added: 0,
            removed: 0,
            hidden_lines: 0,
            split: true,
            show_ignored: false,
        };
        view.recompute(settings, cx);
        view
    }

    fn in_section(&self, path: &str) -> bool {
        let Some(section) = &self.section else {
            return true;
        };
        let sep = if self.kind == FileKind::Xml { '/' } else { ':' };
        let (p, s) = (path.to_lowercase(), section.to_lowercase());
        p == s || p.starts_with(&format!("{s}{sep}"))
    }

    /// One side's text restricted to the current section (JSON; XML compares
    /// the whole file and filters the key list).
    fn scoped(&self, text: &str) -> String {
        match (&self.section, self.kind) {
            (Some(section), FileKind::Json) => np_formats::json::section_span(text, section)
                .map(|r| text[r].to_string())
                .unwrap_or_default(),
            _ => text.to_string(),
        }
    }

    pub fn recompute(&mut self, settings: &Settings, cx: &mut App) {
        let list = |t: &str| match self.kind {
            FileKind::Json => np_formats::json::sections(t),
            FileKind::Xml => np_formats::xml::sections(t),
            FileKind::Yaml | FileKind::Other => Vec::new(),
        };
        let mut sections = list(&self.left.text);
        for s in list(&self.right.text) {
            if !sections.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
                sections.push(s);
            }
        }
        self.sections = sections;

        let (mut l, mut r) = (self.scoped(&self.left.text), self.scoped(&self.right.text));
        let rules: Vec<Regex> = settings
            .ignore_lines
            .iter()
            .filter_map(|p| Regex::new(p).ok())
            .collect();
        let mut hidden = 0;
        if !rules.is_empty() {
            let mut strip = |t: &str| {
                t.split('\n')
                    .filter(|line| {
                        let hide = rules.iter().any(|re| re.is_match(line));
                        hidden += usize::from(hide);
                        !hide
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            l = strip(&l);
            r = strip(&r);
        }
        self.hidden_lines = hidden;

        self.identical = l == r;
        let line = np_diff::line_diff(&l, &r);
        self.added = line.added;
        self.removed = line.removed;
        self.parse_error = None;
        let files = match np_diff::full_context_patch(&l, &r, &self.file_name) {
            None => Vec::new(),
            Some(patch) => match DiffFile::parse(&patch) {
                Ok(files) => {
                    let lang = np_core::highlight_language(
                        Some(std::path::Path::new(&self.file_name)),
                        self.kind,
                    );
                    files
                        .into_iter()
                        .map(|f| f.with_language(lang.to_string()))
                        .collect()
                }
                Err(e) => {
                    self.parse_error = Some(format!("{e:?}"));
                    Vec::new()
                }
            },
        };
        match &self.diff {
            Some(d) => d.update(cx, |d, cx| d.set_files(files, cx)),
            None => {
                let mode = if self.split {
                    DiffMode::Split
                } else {
                    DiffMode::Unified
                };
                self.diff = Some(cx.new(|cx| {
                    DiffState::new(files, cx)
                        .with_mode(mode)
                        .with_context_lines(Some(4))
                }))
            }
        }

        let structure = match self.kind {
            FileKind::Json => Some(Structure::Json),
            FileKind::Xml => Some(Structure::Xml),
            FileKind::Yaml => Some(Structure::Yaml),
            FileKind::Other => None,
        };
        self.changes = None;
        self.structure_error = None;
        if let Some(structure) = structure {
            match np_diff::structural_diff(structure, &self.left.text, &self.right.text) {
                Ok(changes) => {
                    self.changes = Some(
                        changes
                            .into_iter()
                            .filter(|c| self.in_section(c.path()))
                            .collect(),
                    )
                }
                Err(StructuralError::Left(i)) => {
                    self.structure_error = Some(format!(
                        "Left side does not parse (line {}): {}",
                        i.line + 1,
                        i.message
                    ))
                }
                Err(StructuralError::Right(i)) => {
                    self.structure_error = Some(format!(
                        "Right side does not parse (line {}): {}",
                        i.line + 1,
                        i.message
                    ))
                }
            }
        }
    }

    pub fn set_split(&mut self, split: bool, cx: &mut App) {
        self.split = split;
        if let Some(diff) = &self.diff {
            diff.update(cx, |d, cx| {
                d.set_mode(
                    if split {
                        DiffMode::Split
                    } else {
                        DiffMode::Unified
                    },
                    cx,
                )
            });
        }
    }

    pub fn diff_element(&self) -> Option<Diff> {
        self.diff
            .as_ref()
            .map(|d| Diff::new(d).line_number(true).syntax_highlight(true))
    }
}

/// Copy the value at `path` from `from` into `to`, returning the new text of
/// `to`. JSON copies the raw value (types and nesting kept); XML copies the
/// attribute or text value.
pub fn copy_value(kind: FileKind, from: &str, to: &str, path: &str) -> Result<String, String> {
    match kind {
        FileKind::Json => {
            let entries = np_formats::json::flatten(from).map_err(|i| i.message)?;
            let e = entries
                .iter()
                .rev()
                .find(|e| e.path.eq_ignore_ascii_case(path))
                .ok_or_else(|| format!("{path} is not on the source side"))?;
            np_formats::json::set_value(to, path, &e.raw)
        }
        FileKind::Xml => {
            let entries = np_formats::xml::flatten(from).map_err(|i| i.message)?;
            let e = entries
                .iter()
                .find(|e| e.path == path)
                .ok_or_else(|| format!("{path} is not on the source side"))?;
            np_formats::xml::set_value(to, path, &e.value)
        }
        FileKind::Yaml | FileKind::Other => {
            Err("Copying values works for JSON and XML (YAML is compared, not edited)".into())
        }
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would bring gpui's own `test` macro into scope.
    use super::copy_value;
    use np_core::FileKind;

    #[test]
    fn copy_json_value_across() {
        let x = r#"{ "ConnectionStrings": { "Default": "Server=x" }, "Ports": [1, 2] }"#;
        let y = "{\n  \"ConnectionStrings\": {\n    \"Default\": \"Server=y\"\n  }\n}";
        let out = copy_value(FileKind::Json, x, y, "ConnectionStrings:Default").unwrap();
        assert!(out.contains("\"Default\": \"Server=x\""));
        // `Ports` does not exist on the target: array items can't be created.
        assert!(copy_value(FileKind::Json, x, y, "Ports:0").is_err());
    }
}
