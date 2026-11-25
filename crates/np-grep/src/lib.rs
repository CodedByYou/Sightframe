//! Find in Folder, built on ripgrep's own libraries (`ignore` to walk,
//! `grep-searcher` + `grep-regex` to search), linked in rather than shipping
//! `rg.exe`: one signed executable, no child process, and full control over
//! how hard it works.
//!
//! Made for shared production servers:
//! - **Few threads:** half the cores, at most 4 ([`default_threads`]).
//! - **Background priority:** every search thread lowers itself
//!   (`np_core::priority`): low CPU priority, and throttled disk I/O on
//!   Windows and macOS, so IIS keeps the machine.
//! - **Cancellable:** the walk and every file check a flag; Stop takes effect
//!   within one file (and files over [`Options::max_file_bytes`] are skipped).
//! - **Bounded:** at most [`Options::max_hits`] hits, long lines cut around the match.
//! - **Safe with live files:** files are read, never memory-mapped (a log
//!   truncated while mapped can crash a process); binary files are skipped.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, MmapChoice, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::{WalkBuilder, overrides::OverrideBuilder};

/// Most search threads, whatever the machine.
pub const MAX_THREADS: usize = 4;

/// Half the cores, at most [`MAX_THREADS`]: leaves most of a server alone.
pub fn default_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, MAX_THREADS)
}

/// Folders never worth searching on a server.
const SKIP_DIRS: &[&str] = &[".git", ".svn", ".hg", ".vs", "node_modules"];

/// Longest line text kept per hit (minified JSON can be one 10 MB line).
const MAX_LINE: usize = 400;

#[derive(Clone, Debug)]
pub struct Options {
    pub root: PathBuf,
    pub query: np_search::Query,
    /// File globs to search (`*.config`, `appsettings*.json`); empty for all.
    pub include: Vec<String>,
    /// Bigger files are skipped and counted (open them in the large-file viewer).
    pub max_file_bytes: u64,
    pub max_hits: usize,
    pub threads: usize,
}

impl Options {
    pub fn new(root: impl Into<PathBuf>, query: np_search::Query) -> Self {
        Options {
            root: root.into(),
            query,
            include: Vec::new(),
            max_file_bytes: 64 << 20,
            max_hits: 5_000,
            threads: default_threads(),
        }
    }
}

/// One matching line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// 1-based.
    pub line: u64,
    /// The line, or the part of it around the first match when it is long.
    pub text: String,
    /// Byte ranges of the matches within `text`.
    pub ranges: Vec<Range<usize>>,
}

/// The hits of one file.
#[derive(Clone, Debug)]
pub struct FileHits {
    pub path: PathBuf,
    pub hits: Vec<Hit>,
}

/// Live counters, readable while the search runs.
#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub hits: AtomicU64,
    /// Over `max_file_bytes`, or unreadable.
    pub skipped: AtomicU64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub files: u64,
    pub files_with_hits: u64,
    pub hits: u64,
    pub skipped: u64,
    /// Stopped at `max_hits`.
    pub truncated: bool,
    pub cancelled: bool,
    pub elapsed: Duration,
    pub threads: usize,
}

fn matcher(q: &np_search::Query) -> Result<RegexMatcher, String> {
    if q.pattern.is_empty() {
        return Err("Type something to search for.".into());
    }
    RegexMatcherBuilder::new()
        .case_insensitive(!q.case_sensitive)
        .word(q.whole_word)
        .fixed_strings(!q.regex)
        .line_terminator(Some(b'\n'))
        .build(&q.pattern)
        .map_err(|e| e.to_string())
}

/// Search `opts.root`. Calls `on_file` (from search threads) for every file
/// with hits, as it is found. Blocks until done or `cancel` is set.
pub fn search(
    opts: &Options,
    cancel: &AtomicBool,
    progress: &Progress,
    on_file: &(dyn Fn(FileHits) + Sync),
) -> Result<Summary, String> {
    let start = Instant::now();
    let matcher = matcher(&opts.query)?;
    if !opts.root.is_dir() {
        return Err(format!("Not a folder: {}", opts.root.display()));
    }
    let mut walk = WalkBuilder::new(&opts.root);
    walk.hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .follow_links(false)
        .filter_entry(|e| {
            !(e.file_type().is_some_and(|t| t.is_dir())
                && e.file_name().to_str().is_some_and(|n| SKIP_DIRS.contains(&n)))
        });
    let globs: Vec<&str> = opts.include.iter().map(|g| g.trim()).filter(|g| !g.is_empty()).collect();
    if !globs.is_empty() {
        let mut ov = OverrideBuilder::new(&opts.root);
        for g in &globs {
            ov.add(g).map_err(|e| format!("{g}: {e}"))?;
        }
        walk.overrides(ov.build().map_err(|e| e.to_string())?);
    }

    let threads = opts.threads.clamp(1, MAX_THREADS);
    let hit_budget = AtomicU64::new(opts.max_hits as u64);
    let truncated = AtomicBool::new(false);
    let files_with_hits = AtomicU64::new(0);
    // Paths from the walk to the search threads; bounded so a fast walk of a
    // huge tree does not queue millions of paths.
    let (tx, rx) = mpsc::sync_channel::<(PathBuf, u64)>(256);
    let rx = Arc::new(Mutex::new(rx));
    let stop = || cancel.load(Ordering::Relaxed) || truncated.load(Ordering::Relaxed);

    std::thread::scope(|scope| {
        for _ in 0..threads {
            let rx = rx.clone();
            let matcher = matcher.clone();
            let (hit_budget, truncated, files_with_hits) = (&hit_budget, &truncated, &files_with_hits);
            scope.spawn(move || {
                np_core::priority::lower_current_thread();
                let mut searcher = SearcherBuilder::new()
                    .line_number(true)
                    .memory_map(MmapChoice::never())
                    .binary_detection(BinaryDetection::quit(0))
                    .bom_sniffing(true)
                    .build();
                loop {
                    let next = rx.lock().ok().and_then(|r| r.recv().ok());
                    let Some((path, len)) = next else { break };
                    if stop() {
                        continue; // drain
                    }
                    let mut sink = Collect {
                        matcher: &matcher,
                        hits: Vec::new(),
                        cancel,
                        budget: hit_budget,
                        truncated,
                    };
                    match searcher.search_path(&matcher, &path, &mut sink) {
                        Ok(()) => {
                            progress.files.fetch_add(1, Ordering::Relaxed);
                            progress.bytes.fetch_add(len, Ordering::Relaxed);
                        }
                        Err(_) => {
                            progress.skipped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if !sink.hits.is_empty() {
                        progress.hits.fetch_add(sink.hits.len() as u64, Ordering::Relaxed);
                        files_with_hits.fetch_add(1, Ordering::Relaxed);
                        on_file(FileHits { path, hits: sink.hits });
                    }
                }
            });
        }

        // The walk runs here, at background priority too.
        np_core::priority::lower_current_thread();
        for entry in walk.build() {
            if stop() {
                break;
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let len = entry.metadata().map_or(0, |m| m.len());
            if len > opts.max_file_bytes {
                progress.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if tx.send((entry.into_path(), len)).is_err() {
                break;
            }
        }
        drop(tx);
    });

    Ok(Summary {
        files: progress.files.load(Ordering::Relaxed),
        files_with_hits: files_with_hits.load(Ordering::Relaxed),
        hits: progress.hits.load(Ordering::Relaxed),
        skipped: progress.skipped.load(Ordering::Relaxed),
        truncated: truncated.load(Ordering::Relaxed),
        cancelled: cancel.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
        threads,
    })
}

/// Collects one file's hits; stops the file on cancel or when the budget is spent.
struct Collect<'a> {
    matcher: &'a RegexMatcher,
    hits: Vec<Hit>,
    cancel: &'a AtomicBool,
    budget: &'a AtomicU64,
    truncated: &'a AtomicBool,
}

impl Sink for Collect<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        // Take one hit from the shared budget.
        if self
            .budget
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |b| b.checked_sub(1))
            .is_err()
        {
            self.truncated.store(true, Ordering::Relaxed);
            return Ok(false);
        }
        let line = trim_eol(mat.bytes());
        let mut ranges = Vec::new();
        let _ = self.matcher.find_iter(line, |m| {
            ranges.push(m.start()..m.end());
            ranges.len() < 64
        });
        let (text, ranges) = excerpt(line, &ranges);
        self.hits.push(Hit {
            line: mat.line_number().unwrap_or(0),
            text,
            ranges,
        });
        Ok(true)
    }
}

fn trim_eol(b: &[u8]) -> &[u8] {
    let b = b.strip_suffix(b"\n").unwrap_or(b);
    b.strip_suffix(b"\r").unwrap_or(b)
}

/// The line as text, cut to about [`MAX_LINE`] bytes around the first match
/// when longer, with the match ranges moved to fit. Invalid UTF-8 is shown as
/// U+FFFD (ranges then dropped when they no longer line up).
fn excerpt(line: &[u8], ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let (mut start, mut end) = (0, line.len());
    if line.len() > MAX_LINE {
        let first = ranges.first().map_or(0, |r| r.start);
        start = first.saturating_sub(MAX_LINE / 4);
        end = (start + MAX_LINE).min(line.len());
        // Whole characters only.
        while start > 0 && (line[start] & 0xC0) == 0x80 {
            start -= 1;
        }
        while end < line.len() && (line[end] & 0xC0) == 0x80 {
            end += 1;
        }
    }
    let part = &line[start..end];
    let mut text = String::from_utf8_lossy(part).into_owned();
    let valid = text.len() == part.len();
    let mut out: Vec<Range<usize>> = if valid {
        ranges
            .iter()
            .filter(|r| r.start >= start && r.end <= end)
            .map(|r| r.start - start..r.end - start)
            .collect()
    } else {
        Vec::new()
    };
    // Tabs and leading spaces: show the text, not the indentation.
    let lead = text.len() - text.trim_start().len();
    if lead > 0 {
        text.drain(..lead);
        out = out
            .into_iter()
            .filter(|r| r.start >= lead)
            .map(|r| r.start - lead..r.end - lead)
            .collect();
    }
    if start > 0 {
        text.insert(0, '…');
        let shift = '…'.len_utf8();
        out = out.into_iter().map(|r| r.start + shift..r.end + shift).collect();
    }
    if end < line.len() {
        text.push('…');
    }
    (text, out)
}

/// Shorten a path for display: relative to the searched folder.
pub fn relative<'a>(root: &Path, path: &'a Path) -> std::borrow::Cow<'a, str> {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy()
}

#[cfg(test)]
mod tests;
