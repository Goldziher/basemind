//! The resident set of the helper children, read from the OS.
//!
//! Alef owns the sidecar's stdio transport and keeps the [`std::process::Child`] private, so the
//! supervisor finds its children the portable way: the direct children of this process whose
//! executable lives in the verified component object directory. That directory is unique per
//! component and digest, so no other child of the daemon can match it. A reading the platform cannot
//! provide is `None`, and an unmeasurable helper is never killed (the same rule the scan's own
//! footprint gates follow).

use std::path::Path;

/// The resident set of every child running an executable under `object_dir`, in MiB, and how many
/// children were found. `None` when the platform cannot read it, or when no child is running.
///
/// `object_dir` is the verified cache object directory ([`crate::components::Installed::path`]),
/// not the executable file: alef keeps the executable's name inside it.
pub fn resident_mb(object_dir: &Path) -> Option<u64> {
    let pids = helper_pids(object_dir);
    if pids.is_empty() {
        return None;
    }
    let readings: Vec<u64> = pids.iter().filter_map(|pid| resident_bytes(*pid)).collect();
    // Every read can fail on a locked-down host; that is an unmeasured helper, not a 0 MiB one,
    // and the watchdog must not read it as comfortably under the ceiling.
    (!readings.is_empty()).then(|| readings.iter().sum::<u64>() / (1024 * 1024))
}

/// Every direct child of this process whose executable lives under `object_dir`.
#[cfg(target_os = "macos")]
pub fn helper_pids(object_dir: &Path) -> Vec<u32> {
    let wanted = [object_dir.to_path_buf(), object_dir.canonicalize().unwrap_or_default()];
    file_children()
        .into_iter()
        .filter(|pid| {
            executable_path(*pid).is_some_and(|path| {
                wanted
                    .iter()
                    .any(|dir| !dir.as_os_str().is_empty() && path.starts_with(dir))
            })
        })
        .collect()
}

/// Every direct child of this process whose executable lives under `object_dir`.
#[cfg(target_os = "linux")]
pub fn helper_pids(object_dir: &Path) -> Vec<u32> {
    let wanted = [object_dir.to_path_buf(), object_dir.canonicalize().unwrap_or_default()];
    file_children()
        .into_iter()
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/exe")).ok().is_some_and(|path| {
                wanted
                    .iter()
                    .any(|dir| !dir.as_os_str().is_empty() && path.starts_with(dir))
            })
        })
        .collect()
}

/// Every direct child of this process whose executable lives under `object_dir`.
#[cfg(not(unix))]
pub fn helper_pids(object_dir: &Path) -> Vec<u32> {
    let _ = object_dir;
    Vec::new()
}

/// Kill the children running an executable under `object_dir`; empty when the platform cannot
/// enumerate them. Alef reaps the exited child on its next call or when its manager is dropped.
#[cfg(unix)]
pub fn kill_helpers(object_dir: &Path) {
    for pid in helper_pids(object_dir) {
        // A child may have exited between the listing and the signal; ESRCH is fine. ~keep
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

/// Kill the children running an executable under `object_dir`.
#[cfg(not(unix))]
pub fn kill_helpers(object_dir: &Path) {
    let _ = object_dir;
}

/// The resident size of `pid` in bytes.
#[cfg(target_os = "macos")]
fn resident_bytes(pid: u32) -> Option<u64> {
    // SAFETY: `proc_taskinfo` is a plain C struct; `proc_pidinfo` writes at most the size given and
    // reports how many bytes it wrote, which is compared below.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut info).cast::<libc::c_void>(),
            size,
        )
    };
    (written == size).then_some(info.pti_resident_size)
}

/// The resident size of `pid` in bytes.
#[cfg(target_os = "linux")]
fn resident_bytes(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` reads a process constant and cannot fail for `_SC_PAGESIZE` on Linux.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    (page > 0).then(|| pages * page as u64)
}

/// The resident size of `pid` in bytes.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn resident_bytes(pid: u32) -> Option<u64> {
    let _ = pid;
    None
}

/// The executable a running process was started from.
#[cfg(target_os = "macos")]
fn executable_path(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let written = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            buffer.len() as u32,
        )
    };
    let length = usize::try_from(written).ok()?;
    (length > 0 && length < buffer.len())
        .then(|| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..length])))
}

/// The direct children of this process, on macOS.
///
/// `proc_listchildpids` reports a **count of pids**, not bytes: with a null buffer it returns a
/// capacity hint (681 in practice, independent of the child count), so the buffer is sized from a
/// sane floor and grown when a call fills it completely. Dividing its return by `size_of::<pid_t>()`
/// — or trusting the null-buffer hint as a byte count — yields no children at all for a small
/// process tree, which silently disarms the memory watchdog and the kill.
#[cfg(target_os = "macos")]
fn file_children() -> Vec<u32> {
    let parent = std::process::id() as libc::pid_t;
    let mut buffer: Vec<libc::pid_t> = vec![0; 64];
    loop {
        // SAFETY: the buffer is at least `buffer.len() * size_of::<pid_t>()` bytes and the call
        // writes at most that many.
        let filled = unsafe {
            libc::proc_listchildpids(
                parent,
                buffer.as_mut_ptr().cast::<libc::c_void>(),
                (buffer.len() * size_of::<libc::pid_t>()) as libc::c_int,
            )
        };
        let count = usize::try_from(filled).unwrap_or(0).min(buffer.len());
        if count < buffer.len() || buffer.len() >= 4096 {
            buffer.truncate(count);
            break;
        }
        buffer.resize(buffer.len() * 2, 0);
    }
    buffer
        .into_iter()
        .filter(|pid| *pid > 0)
        .map(|pid| pid as u32)
        .collect()
}

/// The direct children of this process, on Linux: every thread's `children` list, because the
/// sidecar is spawned by whichever worker thread first needs it.
#[cfg(target_os = "linux")]
fn file_children() -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return pids;
    };
    for task in tasks.flatten() {
        let path = task.path().join("children");
        let Ok(list) = std::fs::read_to_string(path) else {
            continue;
        };
        pids.extend(list.split_whitespace().filter_map(|pid| pid.parse::<u32>().ok()));
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant};

    use super::{helper_pids, kill_helpers, resident_mb};

    /// A real child is found by its executable's directory and can be killed.
    ///
    /// The published tests drive an in-process fake, so nothing exercised the OS calls: on macOS
    /// `proc_listchildpids` was read as a byte count, which found no child at all and left the
    /// watchdog and the deadline kill disarmed.
    #[test]
    fn a_child_running_from_the_object_dir_is_found_measured_and_killed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let executable = dir.path().join("helper");
        std::fs::copy("/bin/sleep", &executable).expect("copy a real executable");
        let mut child = std::process::Command::new(&executable)
            .arg("60")
            .spawn()
            .expect("spawn the helper");

        // Both reads walk the same process table, so poll them together: a reading taken in the
        // instant between the kernel publishing the child and its executable being readable is a
        // shrug in production (an unmeasurable helper is never killed), not a failure.
        let deadline = Instant::now() + Duration::from_secs(10);
        let (found, resident) = loop {
            let pids = helper_pids(dir.path());
            let resident = resident_mb(dir.path());
            if (!pids.is_empty() && resident.is_some()) || Instant::now() > deadline {
                break (pids, resident);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(found, vec![child.id()], "the child runs this directory's executable");
        assert!(
            resident.is_some(),
            "a live child has a resident set (found {found:?}, wait {:?})",
            child.try_wait()
        );

        kill_helpers(dir.path());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match child.try_wait().expect("try_wait") {
                Some(status) => {
                    assert!(!status.success(), "the kill reached the child");
                    break;
                }
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                None => {
                    child.kill().ok();
                    panic!("the kill did not reach the child");
                }
            }
        }
    }
}
