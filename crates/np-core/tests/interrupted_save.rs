//! A save cut short (process killed, power lost) never leaves a half-written
//! file, and readers never see one while saves are going on.
//!
//! The kill test runs this test binary again as a child that saves in a loop
//! (`save_loop_child`), kills it at varying moments, and checks the file.

use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use np_core::{LineEnding, TextEncoding, interrupted_saves, save_atomic};

/// Two versions, big enough (~1.4 MB) that a write takes a while.
fn version(tag: char) -> String {
    let line = format!("  \"Key{tag}\": \"{}\",\n", tag.to_string().repeat(60));
    format!("{{\n{}}}\n", line.repeat(20_000))
}

fn save(path: &Path, text: &str) {
    save_atomic(path, text, TextEncoding::Utf8Bom, LineEnding::CrLf).unwrap();
}

fn expected(tag: char) -> Vec<u8> {
    np_core::encode(&version(tag), TextEncoding::Utf8Bom, LineEnding::CrLf)
}

/// Child side: save versions A and B alternately until killed.
#[test]
fn save_loop_child() {
    let Ok(path) = std::env::var("NP_SAVE_LOOP_PATH") else {
        return;
    };
    let (a, b) = (version('A'), version('B'));
    let path = Path::new(&path);
    loop {
        save(path, &a);
        save(path, &b);
    }
}

#[test]
fn killed_saves_leave_a_whole_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("appsettings.json");
    save(&path, &version('A'));
    let (a, b) = (expected('A'), expected('B'));
    let exe = std::env::current_exe().unwrap();
    let mut leftovers = 0;
    for round in 0..60u64 {
        let mut child = Command::new(&exe)
            .args(["save_loop_child", "--exact", "--nocapture", "--test-threads=1"])
            .env("NP_SAVE_LOOP_PATH", &path)
            .spawn()
            .unwrap();
        // Vary the moment of the kill: 30..~200 ms, past process start-up.
        std::thread::sleep(Duration::from_millis(30 + (round * 37) % 170));
        child.kill().unwrap();
        child.wait().unwrap();
        let now = fs::read(&path).unwrap();
        assert!(now == a || now == b, "round {round}: file is neither version ({} bytes)", now.len());
        // A kill between writing and replacing leaves the temporary file.
        for p in interrupted_saves(&path, Duration::ZERO) {
            leftovers += 1;
            fs::remove_file(p).unwrap();
        }
    }
    eprintln!("60 kills, {leftovers} interrupted saves found and cleaned");
}

#[test]
fn readers_never_see_a_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("web.config");
    save(&path, &version('A'));
    let (a, b) = (expected('A'), expected('B'));
    let reader_path = path.clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    let reader = std::thread::spawn(move || {
        let mut reads = 0;
        while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
            // On Windows a read can briefly fail while the file is swapped.
            if let Ok(now) = fs::read(&reader_path) {
                assert!(now == a || now == b, "partial read: {} bytes", now.len());
                reads += 1;
            }
        }
        reads
    });
    let start = Instant::now();
    let mut saves = 0;
    while start.elapsed() < Duration::from_secs(2) {
        save(&path, &version(if saves % 2 == 0 { 'B' } else { 'A' }));
        saves += 1;
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let reads = reader.join().unwrap();
    // A save written in place (no rename) is the only way a reader can see
    // part of a file: report it, so a failure says why.
    eprintln!("{saves} saves, {reads} whole reads, {} written in place", np_core::in_place_saves());
    assert!(reads > 10 && saves > 10);
}
