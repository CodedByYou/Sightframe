//! Huge text and log files without loading them.
//!
//! A 1.5 GB IIS log must not need 1.5 GB (or 15 GB) of memory. [`BigFile`]
//! keeps only:
//!
//! * a **sparse line index**: the byte offset of every 64th line (about 2 MB
//!   for a 1.5 GB file with 14 million lines), built in the background,
//! * an open, **shared, read-only** handle: reads go through positional reads
//!   (no shared cursor), and the file stays writable, renamable and deletable
//!   by IIS on Windows (Rust opens files with all share modes).
//!
//! Visible lines are read on demand (`read_lines`), search streams through the
//! file in chunks (`search`) with progress and cancel, and `refresh` notices a
//! file that grew (follow mode) or was truncated/rotated (re-index).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Lines between index entries. 64 keeps the index tiny while a lookup reads
/// at most 63 lines it doesn't need.
pub const BLOCK: u64 = 64;
/// Longest part of a single line kept for display (minified files can have
/// one 50 MB line); the rest of the line is skipped, not loaded.
/// Upper bound on search threads (see [`BigFile::search_regex`]).
pub const MAX_SEARCH_THREADS: usize = 4;
pub const MAX_LINE_BYTES: usize = 16 * 1024;
const CHUNK: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// UTF-8 / ASCII (invalid bytes shown as replacement characters).
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
        }
    }
    fn unit(self) -> usize {
        if self == Encoding::Utf8 { 1 } else { 2 }
    }
}

#[derive(Debug, Default)]
struct State {
    /// Offset of line `k * BLOCK`.
    block_starts: Vec<u64>,
    /// Complete lines (newlines) seen so far.
    lines: u64,
    /// Bytes scanned so far.
    indexed: u64,
    /// Start offset of the line after the last newline seen.
    last_line_start: u64,
    /// File length at the last check.
    file_len: u64,
    /// Bumped whenever the index restarts (file truncated or rotated).
    generation: u64,
}

impl State {
    fn reset(&mut self, bom: u64, file_len: u64) {
        self.block_starts = vec![bom];
        self.lines = 0;
        self.indexed = bom;
        self.last_line_start = bom;
        self.file_len = file_len;
        self.generation += 1;
    }
}

/// What `refresh` found on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Unchanged,
    /// New bytes were appended (follow mode shows them after indexing).
    Grew,
    /// The file got shorter (truncated or replaced): the index restarted.
    Reset,
}

pub struct BigFile {
    path: PathBuf,
    /// Swapped for a fresh handle when the path now names another file
    /// (log rotated by rename + recreate).
    file: RwLock<Arc<File>>,
    /// Which file `file` is, to notice that swap.
    id: Mutex<Option<FileId>>,
    encoding: Encoding,
    bom: u64,
    state: Mutex<State>,
}

/// Which file a handle is: volume and file number. Not the creation time:
/// NTFS gives a file created under a just-renamed or deleted name (within
/// 15 s) the old file's creation time ("tunneling"), so a log rotated by
/// rename + recreate would look like the same file that grew.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileId(u64, u128);

#[cfg(unix)]
fn file_id(file: &File) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().ok()?;
    Some(FileId(m.dev(), m.ino() as u128))
}

#[cfg(windows)]
fn file_id(file: &File) -> Option<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let handle = file.as_raw_handle();
    // 128-bit IDs (NTFS and ReFS; ReFS IDs do not fit the older 64-bit call).
    let mut info = FILE_ID_INFO::default();
    // SAFETY: a live file handle and a buffer of the size passed.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        return Some(FileId(
            info.VolumeSerialNumber,
            u128::from_le_bytes(info.FileId.Identifier),
        ));
    }
    // Filesystems without FileIdInfo (FAT, some network shares).
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: a live file handle and a struct to fill.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some(FileId(
        u64::from(info.dwVolumeSerialNumber),
        u128::from(index),
    ))
}

#[cfg(not(any(unix, windows)))]
fn file_id(_file: &File) -> Option<FileId> {
    None
}

fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::FileExt::seek_read(file, buf, offset)
    }
}

impl BigFile {
    fn handle(&self) -> Arc<File> {
        self.file.read().unwrap().clone()
    }

    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        let len = meta.len();
        let id = file_id(&file);
        let mut head = [0u8; 3];
        let n = read_at(&file, &mut head, 0)?;
        let (encoding, bom) = match &head[..n] {
            [0xEF, 0xBB, 0xBF, ..] => (Encoding::Utf8, 3),
            [0xFF, 0xFE, ..] => (Encoding::Utf16Le, 2),
            [0xFE, 0xFF, ..] => (Encoding::Utf16Be, 2),
            _ => (Encoding::Utf8, 0),
        };
        let mut state = State::default();
        state.reset(bom, len);
        Ok(Self {
            path: path.to_path_buf(),
            file: RwLock::new(Arc::new(file)),
            id: Mutex::new(id),
            encoding,
            bom,
            state: Mutex::new(state),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    pub fn len(&self) -> u64 {
        self.state.lock().unwrap().file_len
    }

    pub fn is_empty(&self) -> bool {
        self.len() <= self.bom
    }

    /// Changes whenever the index restarts, so views can drop cached lines.
    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    /// `(bytes indexed, file length)`.
    pub fn progress(&self) -> (u64, u64) {
        let s = self.state.lock().unwrap();
        (s.indexed, s.file_len)
    }

    pub fn fully_indexed(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.indexed >= s.file_len
    }

    /// Lines known so far (all of them once fully indexed), counting a last
    /// line without a trailing newline.
    pub fn line_count(&self) -> u64 {
        let s = self.state.lock().unwrap();
        let partial = s.indexed >= s.file_len && s.file_len > s.last_line_start;
        s.lines + partial as u64
    }

    fn is_newline(&self, buf: &[u8], i: usize) -> bool {
        match self.encoding {
            Encoding::Utf8 => buf[i] == b'\n',
            Encoding::Utf16Le => buf[i] == b'\n' && buf.get(i + 1) == Some(&0),
            Encoding::Utf16Be => buf[i] == 0 && buf.get(i + 1) == Some(&b'\n'),
        }
    }

    /// Index up to `budget` more bytes. Returns whether bytes remain.
    pub fn index_more(&self, budget: u64) -> io::Result<bool> {
        let unit = self.encoding.unit();
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        loop {
            let (start, file_len, generation) = {
                let s = self.state.lock().unwrap();
                (s.indexed, s.file_len, s.generation)
            };
            if start >= file_len {
                return Ok(false);
            }
            if done >= budget {
                return Ok(true);
            }
            let want = ((file_len - start) as usize).min(CHUNK);
            let want = want - want % unit;
            if want == 0 {
                return Ok(false);
            }
            let n = read_at(&self.handle(), &mut buf[..want], start)?;
            if n == 0 {
                // Shorter than we thought: let `refresh` sort it out.
                let mut s = self.state.lock().unwrap();
                s.file_len = start;
                return Ok(false);
            }
            let n = n - n % unit;
            let mut new_lines = 0u64;
            let mut starts = Vec::new();
            let mut last_line_start = None;
            let s = self.state.lock().unwrap();
            let mut lines = s.lines;
            drop(s);
            let mut on_newline = |i: usize| {
                lines += 1;
                new_lines += 1;
                let next = start + (i + unit) as u64;
                last_line_start = Some(next);
                if lines.is_multiple_of(BLOCK) {
                    starts.push(next);
                }
            };
            if self.encoding == Encoding::Utf8 {
                // SIMD newline scan: the hot loop for multi-GB logs.
                for i in memchr::memchr_iter(b'\n', &buf[..n]) {
                    on_newline(i);
                }
            } else {
                let mut i = 0;
                while i < n {
                    if self.is_newline(&buf[..n], i) {
                        on_newline(i);
                    }
                    i += unit;
                }
            }
            let mut s = self.state.lock().unwrap();
            if s.generation != generation || s.indexed != start {
                continue; // reset or raced; rescan from the new position
            }
            s.lines += new_lines;
            s.block_starts.extend(starts);
            if let Some(l) = last_line_start {
                s.last_line_start = l;
            }
            s.indexed = start + n as u64;
            done += n as u64;
        }
    }

    /// Index the whole file, honouring `cancel`.
    pub fn index_all(&self, cancel: &AtomicBool) -> io::Result<()> {
        while !cancel.load(Ordering::Relaxed) && self.index_more(64 << 20)? {}
        Ok(())
    }

    /// Check the file on disk: grown (keep indexing from where we were) or
    /// shrunk/replaced (start over).
    pub fn refresh(&self) -> io::Result<Change> {
        // Opened (not just stat'ed) because Windows reports a file's ID only
        // through a handle. Opening shares read, write and delete, so the
        // program writing the log can still append, rename or delete it.
        let file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        // A different file now lives at the path (renamed away and
        // recreated): read the new one from the start.
        let id = file_id(&file);
        let replaced = {
            let mut old = self.id.lock().unwrap();
            let replaced = matches!((*old, id), (Some(a), Some(b)) if a != b);
            if replaced {
                *old = id;
            }
            replaced
        };
        if replaced {
            *self.file.write().unwrap() = Arc::new(file);
        }
        let mut s = self.state.lock().unwrap();
        if replaced || len < s.file_len || len < s.indexed {
            s.reset(self.bom, len);
            Ok(Change::Reset)
        } else if len > s.file_len {
            s.file_len = len;
            Ok(Change::Grew)
        } else {
            Ok(Change::Unchanged)
        }
    }

    fn decode(&self, bytes: &[u8]) -> String {
        let mut s = match self.encoding {
            Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
            Encoding::Utf16Le => encoding_rs::UTF_16LE
                .decode_without_bom_handling(bytes)
                .0
                .into_owned(),
            Encoding::Utf16Be => encoding_rs::UTF_16BE
                .decode_without_bom_handling(bytes)
                .0
                .into_owned(),
        };
        if s.ends_with('\r') {
            s.pop();
        }
        s
    }

    /// Lines `start .. start + count` (fewer at the end). Long lines are cut
    /// at [`MAX_LINE_BYTES`] with a trailing "…".
    pub fn read_lines(&self, start: u64, count: usize) -> io::Result<Vec<String>> {
        let total = self.line_count();
        if start >= total || count == 0 {
            return Ok(Vec::new());
        }
        let count = count.min((total - start) as usize);
        let (mut offset, file_len) = {
            let s = self.state.lock().unwrap();
            let block = (start / BLOCK) as usize;
            match s.block_starts.get(block) {
                Some(o) => (*o, s.file_len),
                None => return Ok(Vec::new()),
            }
        };
        let mut skip = (start % BLOCK) as usize;
        let unit = self.encoding.unit();
        let mut out = Vec::with_capacity(count);
        let mut current: Vec<u8> = Vec::new();
        let mut truncated = false;
        let mut buf = vec![0u8; 256 * 1024];
        while out.len() < count && offset < file_len {
            let want = ((file_len - offset) as usize).min(buf.len());
            let want = want - want % unit;
            let n = read_at(&self.handle(), &mut buf[..want], offset)?;
            if n == 0 {
                break;
            }
            let n = n - n % unit;
            let mut seg_start = 0;
            let mut i = 0;
            while i < n {
                if self.is_newline(&buf[..n], i) {
                    if skip > 0 {
                        skip -= 1;
                    } else {
                        let room = MAX_LINE_BYTES.saturating_sub(current.len());
                        let piece = &buf[seg_start..i];
                        current.extend_from_slice(&piece[..piece.len().min(room)]);
                        truncated |= piece.len() > room;
                        let mut line = self.decode(&current);
                        if truncated {
                            line.push('…');
                        }
                        out.push(line);
                        if out.len() == count {
                            return Ok(out);
                        }
                    }
                    current.clear();
                    truncated = false;
                    seg_start = i + unit;
                }
                i += unit;
            }
            if skip == 0 && seg_start < n {
                let room = MAX_LINE_BYTES.saturating_sub(current.len());
                let piece = &buf[seg_start..n];
                current.extend_from_slice(&piece[..piece.len().min(room)]);
                truncated |= piece.len() > room;
                // The last line wanted is already cut: what is shown is
                // known, so do not read the rest of a 500 MB line for it.
                if truncated && out.len() + 1 == count {
                    let mut line = self.decode(&current);
                    line.push('…');
                    out.push(line);
                    return Ok(out);
                }
            }
            offset += n as u64;
        }
        // Last line without a newline.
        if out.len() < count && (!current.is_empty() || truncated) && skip == 0 {
            let mut line = self.decode(&current);
            if truncated {
                line.push('…');
            }
            out.push(line);
        }
        Ok(out)
    }

    /// For a line longer than a row shows ([`MAX_LINE_BYTES`]) whose first
    /// match of `re` lies past that: the text around the match (`before`
    /// bytes ahead of it, `after` bytes after), with "…" where the line goes
    /// on, so the row can show what was found near its start. `None` when the match is already in view, the
    /// line does not match, or the file is not UTF-8. Reads only that line,
    /// up to the match.
    pub fn match_window(
        &self,
        line: u64,
        re: &regex::bytes::Regex,
        before: usize,
        after: usize,
        cancel: &AtomicBool,
    ) -> io::Result<Option<String>> {
        if self.encoding != Encoding::Utf8 || line >= self.line_count() {
            return Ok(None);
        }
        let (mut offset, file_len) = {
            let s = self.state.lock().unwrap();
            match s.block_starts.get((line / BLOCK) as usize) {
                Some(o) => (*o, s.file_len),
                None => return Ok(None),
            }
        };
        let handle = self.handle();
        let mut buf = vec![0u8; CHUNK];
        // To the start of the line.
        let mut skip = line % BLOCK;
        while skip > 0 && offset < file_len {
            let n = read_at(&handle, &mut buf, offset)?;
            if n == 0 {
                return Ok(None);
            }
            let mut i = 0;
            while skip > 0 {
                match memchr::memchr(b'\n', &buf[i..n]) {
                    Some(p) => {
                        i += p + 1;
                        skip -= 1;
                    }
                    None => {
                        i = n;
                        break;
                    }
                }
            }
            offset += i as u64;
        }
        let line_start = offset;
        // Through the line in chunks that overlap, so a match across two
        // chunks is still found.
        const OVERLAP: usize = 4 * 1024;
        let mut at = line_start;
        loop {
            if cancel.load(Ordering::Relaxed) || at >= file_len {
                return Ok(None);
            }
            let n = read_at(&handle, &mut buf, at)?;
            if n == 0 {
                return Ok(None);
            }
            let end_of_line = memchr::memchr(b'\n', &buf[..n]);
            let hay = &buf[..end_of_line.unwrap_or(n)];
            if let Some(m) = re.find(hay) {
                let m_start = at + m.start() as u64;
                if m_start + (m.len() as u64) < line_start + MAX_LINE_BYTES as u64 - 64 {
                    return Ok(None); // already on screen
                }
                let from = m_start.saturating_sub(before as u64).max(line_start);
                let mut win = vec![0u8; (m_start - from) as usize + m.len() + after];
                let got = read_at(&handle, &mut win, from)?;
                let mut win = &win[..got];
                let mut more = true;
                if let Some(nl) = memchr::memchr(b'\n', win) {
                    win = &win[..nl];
                    more = false;
                }
                let mut text = String::from_utf8_lossy(win).into_owned();
                // Cut lossy halves of characters at the edges.
                text = text.trim_matches('\u{FFFD}').to_string();
                if from > line_start {
                    text.insert(0, '…');
                }
                if more && from + (got as u64) < file_len {
                    text.push('…');
                }
                return Ok(Some(text));
            }
            match end_of_line {
                Some(_) => return Ok(None),
                None if n > OVERLAP => at += (n - OVERLAP) as u64,
                None => return Ok(None),
            }
        }
    }

    /// Line numbers (0-based) of lines matching `re`, the way ripgrep does it:
    /// run the regex over whole chunks (its literal prefilters skip ahead with
    /// SIMD) and only count newlines up to each hit. Big files are split at
    /// line boundaries and searched on all CPU cores in parallel. `scanned`
    /// receives the bytes processed so far, for a progress bar. UTF-16 falls
    /// back to [`BigFile::search`]. Build `re` with `multi_line(true)` so
    /// `^`/`$` match at line boundaries.
    pub fn search_regex(
        &self,
        re: &regex::bytes::Regex,
        limit: usize,
        cancel: &AtomicBool,
        scanned: &AtomicU64,
    ) -> io::Result<Vec<u64>> {
        if self.encoding != Encoding::Utf8 {
            // Flags travel inline in the pattern (`(?mi)…`), so the text
            // regex behaves like the byte one.
            let text_re = regex::RegexBuilder::new(re.as_str())
                .size_limit(50 << 20)
                .build()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
            return self.search(&|l| text_re.is_match(l), limit, cancel, &|n| {
                scanned.store(n, Ordering::Relaxed)
            });
        }
        let end = self.state.lock().unwrap().file_len;
        let start = self.bom;
        // At most half the cores, and never more than 4: this often runs on
        // a production web server, which must keep serving requests.
        let threads = std::thread::available_parallelism()
            .map_or(2, |n| n.get() / 2)
            .clamp(1, MAX_SEARCH_THREADS);
        let parts = if end - start < 32 << 20 { 1 } else { threads };
        // Split points moved forward to the next line start.
        let mut bounds = vec![start];
        for k in 1..parts {
            let nominal = start + (end - start) * k as u64 / parts as u64;
            let mut probe = vec![0u8; 64 * 1024];
            let n = read_at(&self.handle(), &mut probe, nominal)?;
            let split = match memchr::memchr(b'\n', &probe[..n]) {
                Some(i) => nominal + i as u64 + 1,
                None => continue, // giant line: let the previous part take it
            };
            if split > *bounds.last().unwrap() && split < end {
                bounds.push(split);
            }
        }
        bounds.push(end);
        let results: Vec<io::Result<(Vec<u64>, u64, bool)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = bounds
                .windows(2)
                .map(|w| {
                    let (a, b) = (w[0], w[1]);
                    scope.spawn(move || {
                        // Background priority: a search must not slow the server's sites.
                        np_core::priority::lower_current_thread();
                        self.scan_range(re, a, b, limit, cancel, scanned)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("search thread panicked"))
                .collect()
        });
        // Each part numbered its lines from 0: add the lines before it.
        let mut out = Vec::new();
        let mut lines_before = 0u64;
        for r in results {
            let (hits, newlines, complete) = r?;
            out.extend(hits.into_iter().map(|l| l + lines_before));
            lines_before += newlines;
            // A part that stopped early (cancel or limit) did not count all
            // its lines, so the parts after it cannot be numbered: keep what
            // is certain, in file order.
            if !complete || out.len() >= limit {
                out.truncate(limit);
                break;
            }
        }
        Ok(out)
    }

    /// Search bytes `start..end` (starting on a line boundary). Returns hit
    /// line numbers relative to `start`, the number of newlines scanned and
    /// whether the whole range was scanned.
    fn scan_range(
        &self,
        re: &regex::bytes::Regex,
        start: u64,
        end: u64,
        limit: usize,
        cancel: &AtomicBool,
        scanned: &AtomicU64,
    ) -> io::Result<(Vec<u64>, u64, bool)> {
        let mut out = Vec::new();
        let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + 4096);
        let mut chunk = vec![0u8; CHUNK];
        let mut offset = start;
        let mut base_line = 0u64;
        while offset < end {
            if cancel.load(Ordering::Relaxed) || out.len() >= limit {
                break;
            }
            let want = ((end - offset) as usize).min(chunk.len());
            let n = read_at(&self.handle(), &mut chunk[..want], offset)?;
            if n == 0 {
                break;
            }
            offset += n as u64;
            scanned.fetch_add(n as u64, Ordering::Relaxed);
            buf.extend_from_slice(&chunk[..n]);
            // Search only up to the last newline; carry the partial line.
            let upto = if offset >= end {
                buf.len()
            } else {
                match memchr::memrchr(b'\n', &buf) {
                    Some(i) => i + 1,
                    None if buf.len() > 64 * CHUNK => buf.len(), // absurd line
                    None => continue,
                }
            };
            let hay = &buf[..upto];
            let mut pos = 0usize;
            let mut counted_to = 0usize;
            let mut line = base_line;
            while pos < hay.len() {
                let Some(m) = re.find_at(hay, pos) else { break };
                // The line holding the start of the match. A match may begin
                // on the previous line's newline (`\s`, `[^x]`) or run over
                // several lines, so confirm it on that line alone, the way a
                // line-by-line search would see it.
                let ls = memchr::memrchr(b'\n', &hay[pos..m.start()]).map_or(pos, |i| pos + i + 1);
                let le =
                    memchr::memchr(b'\n', &hay[m.start()..]).map_or(hay.len(), |i| m.start() + i);
                line += memchr::memchr_iter(b'\n', &hay[counted_to..ls]).count() as u64;
                counted_to = ls;
                let text = &hay[ls..le];
                let text = text.strip_suffix(b"\r").unwrap_or(text);
                if re.is_match(text) {
                    out.push(line);
                    if out.len() >= limit {
                        break;
                    }
                }
                // One hit per line: continue after this line ends.
                if le >= hay.len() {
                    counted_to = hay.len();
                    break;
                }
                line += 1;
                counted_to = le + 1;
                pos = le + 1;
            }
            base_line = line + memchr::memchr_iter(b'\n', &hay[counted_to..]).count() as u64;
            buf.drain(..upto);
        }
        let complete = offset >= end && out.len() < limit && !cancel.load(Ordering::Relaxed);
        Ok((out, base_line, complete))
    }

    /// Line numbers (0-based) of every line for which `matches` is true,
    /// streaming through the indexed part of the file. Stops at `limit`
    /// matches or when `cancel` is set; `progress` gets bytes scanned.
    pub fn search(
        &self,
        matches: &dyn Fn(&str) -> bool,
        limit: usize,
        cancel: &AtomicBool,
        progress: &dyn Fn(u64),
    ) -> io::Result<Vec<u64>> {
        let (end, total_lines) = {
            let s = self.state.lock().unwrap();
            (s.file_len.min(s.indexed.max(s.file_len)), s.lines)
        };
        let _ = total_lines;
        let unit = self.encoding.unit();
        let mut out = Vec::new();
        let mut offset = self.bom;
        let mut line = 0u64;
        let mut current: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; 4 * CHUNK];
        let check = |bytes: &[u8], line: u64, out: &mut Vec<u64>| {
            if out.last() != Some(&line) && matches(&self.decode(bytes)) {
                out.push(line);
            }
        };
        // A long line is looked at in windows of this size that overlap by
        // OVERLAP bytes (so a match across two windows is still seen), never
        // held whole.
        const WINDOW: usize = MAX_LINE_BYTES * 4;
        const OVERLAP: usize = 4 * 1024;
        while offset < end {
            if cancel.load(Ordering::Relaxed) || out.len() >= limit {
                return Ok(out);
            }
            let want = ((end - offset) as usize).min(buf.len());
            let want = want - want % unit;
            let n = read_at(&self.handle(), &mut buf[..want], offset)?;
            if n == 0 {
                break;
            }
            let n = n - n % unit;
            let mut seg_start = 0;
            let mut i = 0;
            while i < n {
                if self.is_newline(&buf[..n], i) {
                    if current.is_empty() {
                        check(&buf[seg_start..i], line, &mut out);
                    } else {
                        current.extend_from_slice(&buf[seg_start..i]);
                        check(&current, line, &mut out);
                        current.clear();
                    }
                    line += 1;
                    seg_start = i + unit;
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
                i += unit;
            }
            if seg_start < n {
                current.extend_from_slice(&buf[seg_start..n]);
                if current.len() >= WINDOW {
                    check(&current, line, &mut out);
                    let keep = current.len() - OVERLAP.min(current.len());
                    let keep = keep - keep % unit;
                    current.drain(..keep);
                }
            }
            offset += n as u64;
            progress(offset);
        }
        if !current.is_empty() {
            check(&current, line, &mut out);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn file_with(lines: usize, crlf: bool) -> (tempfile::NamedTempFile, Vec<String>) {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let mut expect = Vec::new();
        for i in 0..lines {
            let l = format!(
                "line {i} {}",
                if i % 7 == 0 { "[ERR] boom" } else { "[INF] ok" }
            );
            write!(f, "{l}{}", if crlf { "\r\n" } else { "\n" }).unwrap();
            expect.push(l);
        }
        f.flush().unwrap();
        (f, expect)
    }

    fn indexed(path: &Path) -> BigFile {
        let b = BigFile::open(path).unwrap();
        b.index_all(&AtomicBool::new(false)).unwrap();
        b
    }

    #[test]
    fn counts_and_reads_any_range() {
        let (f, expect) = file_with(1000, true);
        let b = indexed(f.path());
        assert_eq!(b.line_count(), 1000);
        assert!(b.fully_indexed());
        for start in [0u64, 1, 63, 64, 65, 500, 990] {
            let got = b.read_lines(start, 15).unwrap();
            let want: Vec<String> =
                expect[start as usize..(start as usize + 15).min(1000)].to_vec();
            assert_eq!(got, want, "start {start}");
        }
        assert!(b.read_lines(1000, 5).unwrap().is_empty());
    }

    #[test]
    fn last_line_without_newline_and_empty_lines() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        write!(f, "a\n\nc").unwrap();
        let b = indexed(f.path());
        assert_eq!(b.line_count(), 3);
        assert_eq!(b.read_lines(0, 10).unwrap(), ["a", "", "c"]);
    }

    #[test]
    fn utf16_and_bom() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let mut bytes = vec![0xFF, 0xFE];
        for u in "één\r\ntwo\r\n".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        f.write_all(&bytes).unwrap();
        let b = indexed(f.path());
        assert_eq!(b.encoding(), Encoding::Utf16Le);
        assert_eq!(b.read_lines(0, 5).unwrap(), ["één", "two"]);
    }

    #[test]
    fn long_lines_are_cut() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let long = "x".repeat(MAX_LINE_BYTES * 3);
        write!(f, "{long}\nshort\n").unwrap();
        let b = indexed(f.path());
        let lines = b.read_lines(0, 2).unwrap();
        assert_eq!(lines[0].chars().count(), MAX_LINE_BYTES + 1);
        assert!(lines[0].ends_with('…'));
        assert_eq!(lines[1], "short");
    }

    #[test]
    fn the_last_wanted_line_is_cut_without_reading_it_all() {
        // A single 3 MB line: the row is cut at MAX_LINE_BYTES either way,
        // and asking for it alone gives the same text as with the next line.
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let long = "y".repeat(3 << 20);
        write!(f, "{long}\nnext\n").unwrap();
        let b = indexed(f.path());
        let one = b.read_lines(0, 1).unwrap();
        let two = b.read_lines(0, 2).unwrap();
        assert_eq!(one[0], two[0]);
        assert_eq!(two[1], "next");
    }

    #[test]
    fn search_sees_far_into_long_lines() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let pad = "z".repeat(MAX_LINE_BYTES * 20);
        write!(f, "short\n{pad}NEEDLE{pad}\nlast NEEDLE\n").unwrap();
        let b = indexed(f.path());
        let hits = b.search(&|l| l.contains("NEEDLE"), 10, &AtomicBool::new(false), &|_| {}).unwrap();
        assert_eq!(hits, [1, 2]);
    }

    #[test]
    fn a_match_deep_in_a_long_line_gets_a_window() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let pad = "x,".repeat(2 << 20);
        write!(f, "first FOUND-ME early\n{pad}\"end\":\"FOUND-ME\"}}\nlast\n").unwrap();
        let b = indexed(f.path());
        let re = regex::bytes::Regex::new("FOUND-ME").unwrap();
        let stop = AtomicBool::new(false);
        // Short line: nothing to add.
        assert_eq!(b.match_window(0, &re, 40, 40, &stop).unwrap(), None);
        // Long line: the text around the match, cut on both sides.
        let w = b.match_window(1, &re, 40, 40, &stop).unwrap().unwrap();
        assert!(w.starts_with('…') && w.contains("\"end\":\"FOUND-ME\"}"), "{w}");
        assert_eq!(b.match_window(2, &re, 40, 40, &stop).unwrap(), None);
    }

    #[test]
    fn follow_growth_and_rotation() {
        let (mut f, _) = file_with(100, false);
        let b = indexed(f.path());
        assert_eq!(b.refresh().unwrap(), Change::Unchanged);
        writeln!(f, "appended").unwrap();
        f.flush().unwrap();
        assert_eq!(b.refresh().unwrap(), Change::Grew);
        b.index_all(&AtomicBool::new(false)).unwrap();
        assert_eq!(b.line_count(), 101);
        assert_eq!(b.read_lines(100, 1).unwrap(), ["appended"]);
        // Rotated: truncated and rewritten.
        std::fs::write(f.path(), "fresh\n").unwrap();
        let generation = b.generation();
        assert_eq!(b.refresh().unwrap(), Change::Reset);
        assert!(b.generation() > generation);
        b.index_all(&AtomicBool::new(false)).unwrap();
        assert_eq!(b.line_count(), 1);
        assert_eq!(b.read_lines(0, 3).unwrap(), ["fresh"]);
    }

    #[test]
    fn follow_rotation_by_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.log");
        std::fs::write(&path, "old 1\nold 2\n").unwrap();
        let b = indexed(&path);
        std::fs::rename(&path, dir.path().join("app.1.log")).unwrap();
        // Immediately, as log writers do: on NTFS the new file even inherits
        // the old one's creation time.
        std::fs::write(&path, "new 1\nnew 2\nnew 3 is longer than before\n").unwrap();
        assert_eq!(b.refresh().unwrap(), Change::Reset);
        b.index_all(&AtomicBool::new(false)).unwrap();
        assert_eq!(b.line_count(), 3);
        assert_eq!(b.read_lines(0, 1).unwrap(), ["new 1"]);
    }

    #[test]
    fn search_streams_and_respects_limit_and_cancel() {
        let (f, _) = file_with(10_000, true);
        let b = indexed(f.path());
        let re = regex::Regex::new(r"\[ERR\]").unwrap();
        let hits = b
            .search(
                &|l| re.is_match(l),
                usize::MAX,
                &AtomicBool::new(false),
                &|_| {},
            )
            .unwrap();
        assert_eq!(hits.len(), 10_000_usize.div_ceil(7));
        assert_eq!(hits[1], 7);
        let few = b
            .search(&|l| re.is_match(l), 5, &AtomicBool::new(false), &|_| {})
            .unwrap();
        assert_eq!(few.len(), 5);
        let cancelled = b
            .search(&|_| true, usize::MAX, &AtomicBool::new(true), &|_| {})
            .unwrap();
        assert!(cancelled.is_empty());
    }

    #[test]
    fn regex_search_matches_line_by_line_search() {
        let (f, _) = file_with(200_000, true);
        let b = indexed(f.path());
        let re = regex::bytes::RegexBuilder::new(r"(?i)\[err\]")
            .multi_line(true)
            .build()
            .unwrap();
        let fast = b
            .search_regex(&re, usize::MAX, &AtomicBool::new(false), &AtomicU64::new(0))
            .unwrap();
        let slow_re = regex::Regex::new(r"(?i)\[err\]").unwrap();
        let slow = b
            .search(
                &|l| slow_re.is_match(l),
                usize::MAX,
                &AtomicBool::new(false),
                &|_| {},
            )
            .unwrap();
        assert_eq!(fast, slow);
        assert_eq!(fast.len(), 200_000_usize.div_ceil(7));
        // Anchors work per line.
        let anchored = regex::bytes::RegexBuilder::new(r"^line 7 ")
            .multi_line(true)
            .build()
            .unwrap();
        assert_eq!(
            b.search_regex(&anchored, 10, &AtomicBool::new(false), &AtomicU64::new(0))
                .unwrap(),
            vec![7]
        );
    }

    #[test]
    fn parallel_search_numbers_lines_across_parts() {
        // > 32 MB so the search is split across threads.
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let mut w = std::io::BufWriter::new(&mut f);
        let total = 900_000u64;
        for i in 0..total {
            if i % 50_000 == 0 {
                writeln!(
                    w,
                    "{i:08} 2026-11-24 [ERR] System.Exception: boom at line {i}"
                )
                .unwrap();
            } else {
                writeln!(
                    w,
                    "{i:08} 2026-11-24 [INF] Request finished HTTP/1.1 GET /api/orders 200"
                )
                .unwrap();
            }
        }
        drop(w);
        let b = indexed(f.path());
        let re = regex::bytes::RegexBuilder::new("Exception")
            .multi_line(true)
            .build()
            .unwrap();
        let scanned = AtomicU64::new(0);
        let hits = b
            .search_regex(&re, usize::MAX, &AtomicBool::new(false), &scanned)
            .unwrap();
        let want: Vec<u64> = (0..total).step_by(50_000).collect();
        assert_eq!(hits, want);
        assert_eq!(scanned.load(Ordering::Relaxed), b.len());
        // Each hit's line really contains the match.
        for h in &hits {
            assert!(b.read_lines(*h, 1).unwrap()[0].contains("Exception"));
        }
        // A limit (or Stop) keeps the first hits, correctly numbered.
        let first = b
            .search_regex(&re, 3, &AtomicBool::new(false), &AtomicU64::new(0))
            .unwrap();
        assert_eq!(first, want[..3].to_vec());
    }

    #[test]
    fn matches_are_confirmed_per_line() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        write!(f, "abc\nfoo x foo\nbar\r\nfoo\r\n").unwrap();
        let b = indexed(f.path());
        let find = |p: &str| {
            let re = regex::bytes::Regex::new(p).unwrap();
            b.search_regex(&re, usize::MAX, &AtomicBool::new(false), &AtomicU64::new(0))
                .unwrap()
        };
        // `\s` could start on line 0's newline: it belongs to line 1 only.
        assert_eq!(find(r"(?m)\sfoo"), vec![1]);
        // Nothing spans lines.
        assert_eq!(find(r"(?m)c\nfoo"), Vec::<u64>::new());
        assert_eq!(find(r"(?m)bar\s+foo"), Vec::<u64>::new());
        // `$` before CRLF, with the CRLF flag the app uses.
        assert_eq!(find(r"(?mR)^foo$"), vec![3]);
    }

    #[test]
    fn utf16_search_keeps_flags() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let mut bytes = vec![0xFF, 0xFE];
        for u in "ok\r\nerr: boom\r\nفشل الاتصال ERR\r\n".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        f.write_all(&bytes).unwrap();
        let b = indexed(f.path());
        let re = regex::bytes::Regex::new(r"(?miR)(?:\bERR\b)").unwrap();
        let hits = b
            .search_regex(&re, usize::MAX, &AtomicBool::new(false), &AtomicU64::new(0))
            .unwrap();
        assert_eq!(hits, vec![1, 2]);
        let ar = regex::bytes::Regex::new(r"(?mR)(?:الاتصال)").unwrap();
        assert_eq!(
            b.search_regex(&ar, usize::MAX, &AtomicBool::new(false), &AtomicU64::new(0))
                .unwrap(),
            vec![2]
        );
        assert_eq!(b.read_lines(2, 1).unwrap(), ["فشل الاتصال ERR"]);
    }

    #[test]
    fn partial_index_shows_what_is_known() {
        // Bigger than one read chunk, so a small budget leaves work to do.
        let (f, expect) = file_with(150_000, false);
        let b = BigFile::open(f.path()).unwrap();
        assert!(b.index_more(1).unwrap());
        let n = b.line_count();
        assert!(n > 0 && n < 150_000, "{n}");
        assert_eq!(b.read_lines(0, 3).unwrap(), expect[..3].to_vec());
    }
}
