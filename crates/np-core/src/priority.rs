//! Background priority for worker threads (searches, indexing), so work the
//! user started never competes with the server's own work: on a shared IIS
//! server a folder search must not slow the sites down.

/// Put the calling thread in background mode: lowest CPU scheduling and,
/// where the OS has it, throttled disk I/O.
///
/// - Windows: `THREAD_MODE_BACKGROUND_BEGIN` (low CPU, I/O and memory priority).
/// - macOS: `PRIO_DARWIN_BG` (low CPU priority, throttled I/O).
/// - Linux: nice 10 (CPU only).
pub fn lower_current_thread() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        // SAFETY: the pseudo-handle of the calling thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        const PRIO_DARWIN_THREAD: i32 = 3;
        const PRIO_DARWIN_BG: i32 = 0x1000;
        // SAFETY: `who` 0 is the calling thread.
        unsafe { setpriority(PRIO_DARWIN_THREAD, 0, PRIO_DARWIN_BG) };
    }
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        // SAFETY: PRIO_PROCESS with id 0 is the calling thread on Linux.
        unsafe { setpriority(0, 0, 10) };
    }
}

/// Whether the calling thread is in background mode (macOS; tests).
#[cfg(target_os = "macos")]
pub fn current_thread_is_background() -> bool {
    unsafe extern "C" {
        fn getpriority(which: i32, who: u32) -> i32;
    }
    // SAFETY: `who` 0 is the calling thread.
    unsafe { getpriority(3, 0) == 1 }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn thread_goes_to_background() {
        std::thread::spawn(|| {
            assert!(!super::current_thread_is_background());
            super::lower_current_thread();
            assert!(super::current_thread_is_background());
        })
        .join()
        .unwrap();
    }
}
