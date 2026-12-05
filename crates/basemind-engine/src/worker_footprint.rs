//! Resident memory of the document-extraction worker processes, folded into the footprint reading.
//!
//! Under `[documents] isolate = "process"` the parsers run in child processes whose memory belongs to
//! a different address space, so the parent's [`crate::sysres`] reading would otherwise miss it and the
//! admission gates would keep admitting documents while the workers grew. The pool registers each
//! worker's pid here for as long as it lives, and [`crate::sysres`] adds [`resident_bytes`] to the
//! process-local readings it reports (on Linux an enforced cgroup limit already charges the children,
//! so it is not added there).
//!
//! A platform whose per-process reader is not implemented contributes nothing: the footprint gate
//! treats an unreadable number as "skip throttling", never as zero. The reader is a plain function so
//! a test can substitute one instead of allocating a real resident set.

use std::sync::{PoisonError, RwLock};

/// Pids of the live workers. Sampled at most once per [`crate::sysres`] cache interval, so a handful
/// of entries costs nothing; the registration and removal are the only writers.
static WORKERS: RwLock<Vec<u32>> = RwLock::new(Vec::new());

/// A registered worker's place in [`WORKERS`]; dropping it removes the pid. Held by the pool's
/// `Worker` for the life of the process.
#[derive(Debug)]
pub(crate) struct WorkerFootprint {
    pid: u32,
}

impl WorkerFootprint {
    /// Start counting `pid`'s resident memory in the footprint reading.
    pub(crate) fn register(pid: u32) -> Self {
        WORKERS.write().unwrap_or_else(PoisonError::into_inner).push(pid);
        Self { pid }
    }
}

impl Drop for WorkerFootprint {
    fn drop(&mut self) {
        WORKERS
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|pid| *pid != self.pid);
    }
}

/// The resident set of every registered worker, summed, or `None` when no worker is registered or
/// none can be read.
pub(crate) fn resident_bytes() -> Option<u64> {
    resident_bytes_with(platform_reader)
}

/// [`resident_bytes`] over `reader`, for tests that must not touch a real process.
pub(crate) fn resident_bytes_with(reader: impl Fn(u32) -> Option<u64>) -> Option<u64> {
    let pids = WORKERS.read().unwrap_or_else(PoisonError::into_inner);
    let mut total: Option<u64> = None;
    for pid in pids.iter().copied() {
        if let Some(bytes) = reader(pid) {
            total = Some(total.unwrap_or(0).saturating_add(bytes));
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn platform_reader(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages = statm.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    // SAFETY: `sysconf` only reads a constant; `_SC_PAGESIZE` is a valid name.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (page_size > 0).then(|| pages.saturating_mul(page_size as u64))
}

#[cfg(target_os = "macos")]
fn platform_reader(pid: u32) -> Option<u64> {
    use std::mem;

    let mut info = mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let size = mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: `proc_pidinfo` fills at most `size` bytes of `info`, which is exactly the size of a
    // `proc_taskinfo`; the return value is the number of bytes written.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::c_int::try_from(pid).ok()?,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    (written == size).then(|| {
        // SAFETY: the call above filled the whole struct, or we do not read it.
        unsafe { info.assume_init() }.pti_resident_size
    })
}

#[cfg(windows)]
fn platform_reader(pid: u32) -> Option<u64> {
    windows::resident_bytes_of(pid)
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    /// `PROCESS_QUERY_LIMITED_INFORMATION`.
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    /// `PROCESS_MEMORY_COUNTERS`; `usize` stands in for `SIZE_T`.
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// The working set of the process `pid`, read through its pid rather than a handle the caller
    /// already holds.
    pub(super) fn resident_bytes_of(pid: u32) -> Option<u64> {
        // SAFETY: `OpenProcess` returns either a valid handle or null; a null handle is never passed
        // to `K32GetProcessMemoryInfo` or `CloseHandle`.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut counters = ProcessMemoryCounters {
                cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
                ..ProcessMemoryCounters::default()
            };
            let ok = K32GetProcessMemoryInfo(handle, &mut counters, counters.cb);
            CloseHandle(handle);
            (ok != 0).then_some(counters.working_set_size as u64)
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn platform_reader(_pid: u32) -> Option<u64> {
    None
}

#[cfg(test)]
#[path = "worker_footprint_tests.rs"]
mod tests;
