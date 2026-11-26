//! How much CPU and memory a pool's worker processes use, from Windows' list
//! of every process (`NtQuerySystemInformation`, the call Task Manager
//! reads): memory and CPU time for all processes in one call, without
//! opening any of them, so it works without administrator rights (opening
//! `w3wp.exe` for its CPU time needs them) and costs well under a
//! millisecond.

use std::time::Duration;

/// One process at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub pid: u32,
    /// Physical memory it alone uses: Task Manager's *Memory* column
    /// ("active private working set").
    pub private_working_set: u64,
    /// Physical memory in use, shared pages included (bytes).
    pub working_set: u64,
    /// Memory it alone holds, committed (bytes): what grows in a leak.
    pub private_bytes: u64,
    /// User plus kernel time so far, in 100 ns units.
    pub cpu_time: u64,
}

/// What the panel shows for one process.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub pid: u32,
    pub private_working_set: u64,
    pub working_set: u64,
    pub private_bytes: u64,
    /// Share of the whole machine (all cores) since the last sample; `None`
    /// on the first.
    pub cpu_percent: Option<f32>,
}

/// CPU share between two samples of one process, as Task Manager shows it
/// (100 % = every core busy).
pub fn cpu_percent(before: &Sample, now: &Sample, elapsed: Duration, cpus: usize) -> f32 {
    let wall = elapsed.as_nanos() as f64 / 100.0 * cpus.max(1) as f64;
    if wall <= 0.0 || now.cpu_time < before.cpu_time {
        return 0.0;
    }
    ((now.cpu_time - before.cpu_time) as f64 / wall * 100.0).clamp(0.0, 100.0) as f32
}

/// Usage for each of `now`, with CPU from the matching earlier sample.
pub fn usage(before: &[Sample], now: &[Sample], elapsed: Duration, cpus: usize) -> Vec<Usage> {
    now.iter()
        .map(|n| Usage {
            pid: n.pid,
            private_working_set: n.private_working_set,
            working_set: n.working_set,
            private_bytes: n.private_bytes,
            cpu_percent: before.iter().find(|b| b.pid == n.pid).map(|b| cpu_percent(b, n, elapsed, cpus)),
        })
        .collect()
}

// Offsets in SYSTEM_PROCESS_INFORMATION (64-bit Windows). The times are in
// its reserved bytes: WorkingSetPrivateSize, HardFaultCount,
// NumberOfThreadsHighWatermark, CycleTime, CreateTime, UserTime, KernelTime.
const NEXT: usize = 0;
const PRIVATE_WORKING_SET: usize = 8;
const USER_TIME: usize = 40;
const KERNEL_TIME: usize = 48;
const PID: usize = 80;
const WORKING_SET: usize = 144;
const PRIVATE: usize = 200;
const MIN_ENTRY: usize = PRIVATE + 8;

#[cfg(all(windows, target_pointer_width = "64"))]
const _: () = {
    use std::mem::offset_of;
    use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION as S;
    assert!(offset_of!(S, NextEntryOffset) == NEXT);
    assert!(offset_of!(S, Reserved1) == 8 && USER_TIME == 8 + 32 && KERNEL_TIME == 8 + 40);
    assert!(offset_of!(S, UniqueProcessId) == PID);
    assert!(offset_of!(S, WorkingSetSize) == WORKING_SET);
    assert!(offset_of!(S, PrivatePageCount) == PRIVATE);
};

fn u64_at(buf: &[u8], at: usize) -> u64 {
    buf.get(at..at + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])))
}

/// Read the processes in `pids` out of a `SystemProcessInformation` buffer.
pub fn parse(buf: &[u8], pids: &[u32]) -> Vec<Sample> {
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        if at + MIN_ENTRY > buf.len() {
            break;
        }
        let pid = u64_at(buf, at + PID) as u32;
        if pids.contains(&pid) {
            out.push(Sample {
                pid,
                private_working_set: u64_at(buf, at + PRIVATE_WORKING_SET),
                working_set: u64_at(buf, at + WORKING_SET),
                private_bytes: u64_at(buf, at + PRIVATE),
                cpu_time: u64_at(buf, at + USER_TIME).saturating_add(u64_at(buf, at + KERNEL_TIME)),
            });
        }
        let next = buf.get(at + NEXT..at + NEXT + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4]))) as usize;
        if next == 0 {
            break;
        }
        at += next;
    }
    out
}

/// The processes in `pids`, now. Empty on other systems.
pub fn sample(pids: &[u32]) -> Vec<Sample> {
    if pids.is_empty() {
        return Vec::new();
    }
    #[cfg(all(windows, target_pointer_width = "64"))]
    {
        use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
        const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
        // u64s: the entries need 8-byte alignment.
        let mut words: Vec<u64> = vec![0; 64 * 1024];
        for _ in 0..4 {
            let bytes = (words.len() * 8) as u32;
            let mut needed = 0u32;
            // SAFETY: the buffer is `bytes` long and writable; Windows writes at
            // most that much and reports the size it needs.
            let status = unsafe { NtQuerySystemInformation(SystemProcessInformation, words.as_mut_ptr().cast(), bytes, &mut needed) };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                words.resize((needed as usize + 64 * 1024) / 8 + 1, 0);
                continue;
            }
            if status < 0 {
                return Vec::new();
            }
            // SAFETY: plain bytes of the u64 buffer, within its length.
            let buf = unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), (needed as usize).min(words.len() * 8)) };
            return parse(buf, pids);
        }
        Vec::new()
    }
    #[cfg(not(all(windows, target_pointer_width = "64")))]
    {
        Vec::new()
    }
}

/// Made-up numbers for the demo, moving a little over time.
pub fn demo_sample(pids: &[u32], seconds: u64) -> Vec<Sample> {
    pids.iter()
        .map(|&pid| {
            let base = 150 * 1024 * 1024 + u64::from(pid % 97) * 1024 * 1024;
            Sample {
                pid,
                private_working_set: base / 3,
                working_set: base + (seconds % 7) * 2 * 1024 * 1024,
                private_bytes: base - 20 * 1024 * 1024,
                // About 3 % of one core, more on some pids.
                cpu_time: seconds * 300_000 * (1 + u64::from(pid % 3)),
            }
        })
        .collect()
}

/// `412 MB`, `1.4 GB`.
pub fn bytes(n: u64) -> String {
    let mb = n as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer of entries laid out as Windows writes them.
    fn entry(pid: u32, ws: u64, private: u64, user: u64, kernel: u64, last: bool) -> Vec<u8> {
        let mut e = vec![0u8; 256];
        let len = e.len() as u32;
        e[NEXT..NEXT + 4].copy_from_slice(&(if last { 0 } else { len }).to_le_bytes());
        e[PRIVATE_WORKING_SET..PRIVATE_WORKING_SET + 8].copy_from_slice(&(ws / 3).to_le_bytes());
        e[USER_TIME..USER_TIME + 8].copy_from_slice(&user.to_le_bytes());
        e[KERNEL_TIME..KERNEL_TIME + 8].copy_from_slice(&kernel.to_le_bytes());
        e[PID..PID + 8].copy_from_slice(&u64::from(pid).to_le_bytes());
        e[WORKING_SET..WORKING_SET + 8].copy_from_slice(&ws.to_le_bytes());
        e[PRIVATE..PRIVATE + 8].copy_from_slice(&private.to_le_bytes());
        e
    }

    #[test]
    fn the_pools_processes_are_read_out_of_the_list() {
        let mut buf = entry(4, 1, 1, 1, 1, false);
        buf.extend(entry(4812, 400 << 20, 350 << 20, 10_000_000, 5_000_000, false));
        buf.extend(entry(9000, 9, 9, 9, 9, true));
        let s = parse(&buf, &[4812]);
        assert_eq!(s, [Sample { pid: 4812, private_working_set: (400 << 20) / 3, working_set: 400 << 20, private_bytes: 350 << 20, cpu_time: 15_000_000 }]);
        assert!(parse(&buf[..100], &[4]).is_empty(), "a cut-off buffer is not read past");
    }

    #[test]
    fn cpu_is_a_share_of_every_core() {
        let before = Sample { pid: 1, private_working_set: 0, working_set: 0, private_bytes: 0, cpu_time: 0 };
        // One second of CPU time over 5 s on 4 cores: 5 %.
        let now = Sample { cpu_time: 10_000_000, ..before };
        assert!((cpu_percent(&before, &now, Duration::from_secs(5), 4) - 5.0).abs() < 0.01);
        let u = usage(&[before], &[now, Sample { pid: 2, ..now }], Duration::from_secs(5), 4);
        assert!(u[0].cpu_percent.is_some());
        assert_eq!(u[1].cpu_percent, None, "no earlier sample: no CPU yet");
        assert_eq!(bytes(412 << 20), "412 MB");
        assert_eq!(bytes(1536 << 20), "1.5 GB");
    }
}
