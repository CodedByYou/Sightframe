//! The folder lock between Sightframe windows (`np_core::FolderLock`).
use np_core::FolderLock;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

/// One window stores versions back to back (a short hold, let go, take it
/// again at once); another must still get its turn within its wait. When
/// waiting was polling, the first took the lock back every time and the
/// second could lose every race until it gave up.
#[test]
fn a_waiter_gets_its_turn_while_another_window_keeps_taking_the_lock() {
    for _ in 0..10 {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let wait = Duration::from_millis(300);
        let d = dir.clone();
        let busy = std::thread::spawn(move || {
            let end = Instant::now() + wait * 3;
            while Instant::now() < end {
                let _held = FolderLock::acquire(&d, Duration::from_secs(10)).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        let got = FolderLock::acquire(&dir, wait);
        let ok = got.is_ok();
        drop(got);
        busy.join().unwrap();
        assert!(ok, "the waiting window never got the lock");
    }
}

/// A caller that gives up gets "busy", and its waiting does not keep the
/// lock from the next one.
#[test]
fn giving_up_leaves_the_lock_free() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let held = FolderLock::acquire(&dir, Duration::from_secs(1)).unwrap();
    let err = FolderLock::acquire(&dir, Duration::from_millis(50)).err().unwrap();
    assert_eq!(err.kind(), ErrorKind::WouldBlock);
    drop(held);
    let t = Instant::now();
    let next = FolderLock::acquire(&dir, Duration::from_secs(2));
    assert!(next.is_ok(), "the lock stayed taken after the waiter gave up");
    assert!(t.elapsed() < Duration::from_secs(1));
}
