use std::fs;

use super::*;

fn q(pattern: &str) -> np_search::Query {
    np_search::Query { pattern: pattern.into(), regex: false, case_sensitive: false, whole_word: false }
}

fn run(opts: &Options) -> (Summary, Vec<FileHits>) {
    let found = Mutex::new(Vec::new());
    let s = search(opts, &AtomicBool::new(false), &Progress::default(), &|f| found.lock().unwrap().push(f)).unwrap();
    let mut found = found.into_inner().unwrap();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    (s, found)
}

fn site() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let w = |p: &str, b: &[u8]| {
        let p = d.path().join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b).unwrap();
    };
    w("web.config", b"<configuration>\r\n  <add key=\"ConnectionString\" value=\"Server=sql01\" />\r\n</configuration>\r\n");
    w("appsettings.json", b"{\n  \"ConnectionStrings\": { \"Main\": \"Server=sql01\" }\n}\n");
    w("appsettings.Production.json", b"\xEF\xBB\xBF{ \"Main\": \"Server=SQL02\" }\n");
    // UTF-16 LE with BOM (PowerShell output).
    let mut u16 = vec![0xFF, 0xFE];
    for u in "log: server=sql03\r\n".encode_utf16() {
        u16.extend_from_slice(&u.to_le_bytes());
    }
    w("logs/ps.log", &u16);
    w("bin/App.dll", b"MZ\x00\x00server=sql99");
    w("node_modules/x/index.js", b"server=sql00");
    w(".git/config", b"server=sql00");
    d
}

#[test]
fn finds_across_encodings_and_skips_binaries_and_vendor_folders() {
    let d = site();
    let (s, files) = run(&Options::new(d.path(), q("server=sql")));
    let names: Vec<String> = files.iter().map(|f| relative(d.path(), &f.path).replace('\\', "/")).collect();
    assert_eq!(names, ["appsettings.Production.json", "appsettings.json", "logs/ps.log", "web.config"]);
    assert_eq!(s.hits, 4);
    assert_eq!(s.files_with_hits, 4);
    assert!(!s.cancelled && !s.truncated);
    let wc = files.iter().find(|f| f.path.ends_with("web.config")).unwrap();
    assert_eq!(wc.hits[0].line, 2);
    let h = &wc.hits[0];
    assert_eq!(&h.text[h.ranges[0].clone()], "Server=sql");
    // Indentation trimmed.
    assert!(h.text.starts_with("<add"));
}

#[test]
fn case_words_regex_and_globs() {
    let d = site();
    let mut o = Options::new(d.path(), q("SQL02"));
    o.query.case_sensitive = true;
    assert_eq!(run(&o).0.hits, 1);
    let mut o = Options::new(d.path(), q(r"sql0[12]"));
    o.query.regex = true;
    assert_eq!(run(&o).0.hits, 3);
    let mut o = Options::new(d.path(), q("sql0"));
    o.query.whole_word = true;
    assert_eq!(run(&o).0.hits, 0);
    let mut o = Options::new(d.path(), q("server"));
    o.include = vec!["*.config".into()];
    let (_, files) = run(&o);
    assert_eq!(files.len(), 1);
    // Literal mode: regex characters are plain text.
    let o = Options::new(d.path(), q("sql0[12]"));
    assert_eq!(run(&o).0.hits, 0);
}

#[test]
fn hit_limit_and_big_files() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..20 {
        fs::write(d.path().join(format!("f{i}.txt")), "x\n".repeat(100)).unwrap();
    }
    fs::write(d.path().join("big.txt"), "x\n".repeat(1000)).unwrap();
    let mut o = Options::new(d.path(), q("x"));
    o.max_hits = 250;
    o.max_file_bytes = 1000;
    let (s, files) = run(&o);
    assert_eq!(s.hits, 250);
    assert!(s.truncated);
    assert_eq!(files.iter().map(|f| f.hits.len()).sum::<usize>(), 250);
    assert_eq!(s.skipped, 1, "big.txt is skipped");
}

#[test]
fn cancel_stops_quickly() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..400 {
        fs::write(d.path().join(format!("f{i}.txt")), "needle\n".repeat(2000)).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let progress = Progress::default();
    let t = Instant::now();
    let mut opts = Options::new(d.path(), q("needle"));
    opts.max_hits = usize::MAX;
    let s = std::thread::scope(|scope| {
        let h = scope.spawn(|| search(&opts, &cancel, &progress, &|_| {}).unwrap());
        while progress.files.load(Ordering::Relaxed) < 5 && !h.is_finished() {
            std::thread::yield_now();
        }
        cancel.store(true, Ordering::Relaxed);
        h.join().unwrap()
    });
    assert!(s.cancelled);
    assert!(s.files < 400, "searched {} of 400 files after cancel", s.files);
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn long_lines_are_cut_around_the_match() {
    let line = format!("{}needle{}", "a".repeat(5000), "b".repeat(5000));
    let m: Range<usize> = 5000..5006;
    let (text, ranges) = excerpt(line.as_bytes(), std::slice::from_ref(&m));
    assert!(text.len() < 500);
    assert_eq!(&text[ranges[0].clone()], "needle");
    assert!(text.starts_with('…') && text.ends_with('…'));
}

#[test]
fn threads_are_capped() {
    assert!(default_threads() >= 1 && default_threads() <= MAX_THREADS);
    let d = site();
    let mut o = Options::new(d.path(), q("server"));
    o.threads = 64;
    assert_eq!(run(&o).0.threads, MAX_THREADS);
}
