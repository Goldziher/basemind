//! Per-worker resource limits for `[documents] isolate = "process"` (issue #721).
//!
//! A worker parses one untrusted document at a time. Isolation contains a crash; it does not by itself
//! stop a parser from allocating or computing without bound, so the worker applies two ceilings before
//! it reads the document:
//!
//! - **Memory.** On Unix the ceiling is `RLIMIT_AS`; on Windows the worker creates a job object with
//!   `ProcessMemoryLimit` and assigns itself to it. An allocation that would pass it fails inside the
//!   worker instead of growing the machine.
//! - **CPU.** On Unix the ceiling is `RLIMIT_CPU`, which raises `SIGXCPU` (and then `SIGKILL`) when the
//!   process reaches it; on Windows the job object's `PerProcessUserTimeLimit` terminates the worker.
//!
//! The limits arrive in each request from the scanning process, which reads them from the operator's
//! engine configuration ([`super::doc_pool`]). They are applied once, on the first request, and held
//! for the life of the worker. Applying after start rather than in `pre_exec` is deliberate: a limit
//! the platform refuses (macOS rejects a finite `RLIMIT_AS` with `EINVAL`) can be logged and skipped
//! without turning every document into a spawn failure, and lowering the address-space limit after
//! the runtime has mapped its own pages still bounds everything extraction allocates.
//!
//! A worker that hits a limit dies; the parent sees the signal (or the job-object exit code) and
//! reports the document as [`crate::extract::ExtractError::DocWorkerLimit`], then continues with a
//! fresh worker. The worker reads its ceilings back from the platform after setting them and reports
//! them in its first frame: a ceiling the platform refused is not one the parent can blame a death
//! on. Unlike the rest of this tier's settings, these are operator-only: a repository's
//! `basemind.toml` cannot set them (see `config::trust::OPERATOR_DOCUMENT_KEYS`).

use serde::{Deserialize, Serialize};

use crate::config::engine::DocIsolationPolicy;

/// MiB, the unit the memory setting is stated in.
const BYTES_PER_MB: u64 = 1024 * 1024;

/// The limits one worker applies to itself. `None` disables that ceiling; `[documents] worker_* = 0`
/// is how an operator spells it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkerLimits {
    /// Address space (Unix) or committed memory (Windows) the worker may use.
    pub memory_bytes: Option<u64>,
    /// CPU seconds the worker may consume before the kernel ends it.
    pub cpu_secs: Option<u64>,
}

impl WorkerLimits {
    /// The limits `policy` states. A zero count is the documented "no limit".
    pub(crate) fn from_policy(policy: &DocIsolationPolicy) -> Self {
        Self {
            memory_bytes: (policy.worker_memory_mb > 0).then(|| policy.worker_memory_mb.saturating_mul(BYTES_PER_MB)),
            cpu_secs: (policy.worker_cpu_secs > 0).then_some(policy.worker_cpu_secs),
        }
    }

    /// Whether either ceiling is armed, which is what makes a signal a limit kill rather than a
    /// parser crash.
    pub(crate) fn is_armed(self) -> bool {
        self.memory_bytes.is_some() || self.cpu_secs.is_some()
    }
}

/// The guard a worker holds for its lifetime. On Unix it is a marker (a limit cannot be released); on
/// Windows it owns the job object, without which the kernel drops the limits. Either way it carries
/// the ceilings the platform really accepted, which is what the parent classifies a death against:
/// a ceiling this platform refused is not one a death can be blamed on.
#[derive(Debug)]
pub(crate) struct AppliedLimits {
    /// The ceilings that are really in force, read back from the platform after applying them.
    applied: WorkerLimits,
    #[cfg(windows)]
    job: Option<std::ptr::NonNull<core::ffi::c_void>>,
}

impl AppliedLimits {
    /// Apply `limits` to this process. A ceiling the platform refuses is logged and left unarmed:
    /// limits are a hardening measure, and a worker that runs without one is still isolated from a
    /// crash.
    pub(crate) fn apply(limits: WorkerLimits) -> Self {
        #[cfg(unix)]
        {
            let outcome = limits.apply_unix();
            log_unix(limits, &outcome);
            Self {
                applied: outcome.applied,
            }
        }
        #[cfg(windows)]
        {
            let job = limits.apply_windows();
            Self {
                applied: if job.is_some() { limits } else { WorkerLimits::default() },
                job,
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            if limits.is_armed() {
                tracing::warn!("document-extraction worker limits are not implemented on this platform");
            }
            Self {
                applied: WorkerLimits::default(),
            }
        }
    }

    /// The ceilings this process is really running under, as the platform reports them. `None` for a
    /// ceiling the platform refused (macOS and a finite `RLIMIT_AS`, a job object that could not be
    /// configured).
    pub(crate) fn applied(&self) -> WorkerLimits {
        self.applied
    }
}

/// What `setrlimit` accepted, and the failure for each ceiling it did not. Returned rather than
/// logged so the probe test can call this in a forked child without touching the tracing locks.
#[cfg(unix)]
#[derive(Default)]
struct UnixOutcome {
    applied: WorkerLimits,
    memory_error: Option<std::io::Error>,
    cpu_error: Option<std::io::Error>,
}

/// Report the ceilings `apply_unix` could not set.
#[cfg(unix)]
fn log_unix(requested: WorkerLimits, outcome: &UnixOutcome) {
    if let Some(error) = &outcome.memory_error {
        if error.raw_os_error() == Some(libc::EINVAL) {
            // macOS rejects a finite address-space limit; the platform does not implement it.
            tracing::debug!(
                limit_mb = requested.memory_bytes.unwrap_or(0) / BYTES_PER_MB,
                "this platform does not support a per-process address-space limit; the worker runs without one"
            );
        } else {
            tracing::warn!(
                limit_mb = requested.memory_bytes.unwrap_or(0) / BYTES_PER_MB,
                %error,
                "could not apply the document-extraction worker memory limit; the worker runs without it"
            );
        }
    }
    if let Some(error) = &outcome.cpu_error {
        tracing::warn!(
            limit_secs = requested.cpu_secs.unwrap_or(0),
            %error,
            "could not apply the document-extraction worker CPU limit; the worker runs without it"
        );
    }
}

#[cfg(unix)]
impl WorkerLimits {
    /// Set each ceiling and read back what the kernel accepted, so `applied` reflects reality rather
    /// than the request. No logging, so the probe test can run it in a forked child.
    fn apply_unix(self) -> UnixOutcome {
        let mut outcome = UnixOutcome::default();
        if let Some(bytes) = self.memory_bytes {
            let rlim = rlimit_for(bytes);
            // SAFETY: `setrlimit` reads a `rlimit` of the size the kernel expects; both fields are
            // plain integers, and the call has no other precondition.
            if unsafe { libc::setrlimit(libc::RLIMIT_AS, &raw const rlim) } == 0 {
                outcome.applied.memory_bytes = current_limit(libc::RLIMIT_AS);
            } else {
                outcome.memory_error = Some(std::io::Error::last_os_error());
            }
        }
        if let Some(secs) = self.cpu_secs {
            let rlim = rlimit_for(secs);
            // SAFETY: see the memory limit above.
            if unsafe { libc::setrlimit(libc::RLIMIT_CPU, &raw const rlim) } == 0 {
                outcome.applied.cpu_secs = current_limit(libc::RLIMIT_CPU);
            } else {
                outcome.cpu_error = Some(std::io::Error::last_os_error());
            }
        }
        outcome
    }
}

/// The type `getrlimit` takes a resource in: glibc declares its own enum-sized integer, every other
/// libc a plain `int`.
#[cfg(all(unix, target_os = "linux", target_env = "gnu"))]
type Resource = libc::__rlimit_resource_t;
#[cfg(all(unix, not(all(target_os = "linux", target_env = "gnu"))))]
type Resource = libc::c_int;

/// The current soft ceiling of `resource`, or `None` when the platform will not report it.
#[cfg(unix)]
fn current_limit(resource: Resource) -> Option<u64> {
    // SAFETY: `getrlimit` fills a `rlimit` of the size the kernel expects; it is plain integers.
    let mut rlim: libc::rlimit = unsafe { std::mem::zeroed() };
    (unsafe { libc::getrlimit(resource, &mut rlim) } == 0).then_some(rlim.rlim_cur as u64)
}

/// The `rlimit` carrying `value` in both fields.
#[cfg(unix)]
fn rlimit_for(value: u64) -> libc::rlimit {
    let value = libc::rlim_t::try_from(value).unwrap_or(libc::rlim_t::MAX);
    libc::rlimit {
        rlim_cur: value,
        rlim_max: value,
    }
}

#[cfg(windows)]
impl WorkerLimits {
    fn apply_windows(self) -> Option<std::ptr::NonNull<core::ffi::c_void>> {
        windows::create_job(self.memory_bytes, self.cpu_secs)
    }
}

#[cfg(windows)]
mod windows {
    //! The small slice of the Windows job-object API this needs, declared by hand to keep the engine
    //! free of a `windows-sys` dependency (the same choice `sysres` makes for its process counters).

    use std::ffi::c_void;
    use std::ptr::NonNull;

    const JOB_OBJECT_LIMIT_PROCESS_TIME: u32 = 0x0000_0002;
    const JOB_OBJECT_LIMIT_PROCESS_MEMORY: u32 = 0x0000_0100;
    const JOBOBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;
    /// `PerProcessUserTimeLimit` is in 100-nanosecond units.
    const TICKS_PER_SECOND: u64 = 10_000_000;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io_info: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *mut c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: isize) -> i32;
    }

    /// Create a job object with `memory_bytes` and `cpu_secs` ceilings and assign this process to it.
    /// `None` when the job could not be created or configured; the worker then runs unarmed.
    pub(super) fn create_job(memory_bytes: Option<u64>, cpu_secs: Option<u64>) -> Option<NonNull<c_void>> {
        if memory_bytes.is_none() && cpu_secs.is_none() {
            return None;
        }
        let mut info = ExtendedLimitInformation::default();
        if let Some(bytes) = memory_bytes {
            info.basic.limit_flags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.process_memory_limit = usize::try_from(bytes).unwrap_or(usize::MAX);
        }
        if let Some(secs) = cpu_secs {
            info.basic.limit_flags |= JOB_OBJECT_LIMIT_PROCESS_TIME;
            info.basic.per_process_user_time_limit =
                i64::try_from(secs.saturating_mul(TICKS_PER_SECOND)).unwrap_or(i64::MAX);
        }
        // SAFETY: the job name is null (anonymous job); `info` is a correctly sized
        // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` whose length is declared; the process pseudo-handle
        // needs no closing.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            let Some(job) = NonNull::new(job) else {
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "could not create the document-extraction worker job object; the worker runs without limits"
                );
                return None;
            };
            let length = std::mem::size_of::<ExtendedLimitInformation>() as u32;
            if SetInformationJobObject(
                job.as_ptr(),
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&raw mut info).cast(),
                length,
            ) == 0
                || AssignProcessToJobObject(job.as_ptr(), GetCurrentProcess()) == 0
            {
                tracing::warn!(
                    error = %std::io::Error::last_os_error(),
                    "could not configure the document-extraction worker job object; the worker runs without limits"
                );
                CloseHandle(job.as_ptr() as isize);
                return None;
            }
            Some(job)
        }
    }

    impl Drop for super::AppliedLimits {
        fn drop(&mut self) {
            // SAFETY: `job` is a handle this process created and still owns.
            if let Some(job) = self.job.take() {
                unsafe {
                    CloseHandle(job.as_ptr() as isize);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(worker_memory_mb: u64, worker_cpu_secs: u64) -> DocIsolationPolicy {
        DocIsolationPolicy {
            worker_memory_mb,
            worker_cpu_secs,
            ..DocIsolationPolicy::default()
        }
    }

    #[test]
    fn zero_disables_a_limit_and_a_positive_value_is_converted() {
        let limits = WorkerLimits::from_policy(&policy(2048, 600));
        assert_eq!(limits.memory_bytes, Some(2048 * BYTES_PER_MB));
        assert_eq!(limits.cpu_secs, Some(600));
        assert!(limits.is_armed());

        let off = WorkerLimits::from_policy(&policy(0, 0));
        assert_eq!(off, WorkerLimits::default());
        assert!(!off.is_armed());
    }

    #[cfg(unix)]
    #[test]
    fn an_rlimit_carries_the_value_in_both_ceilings() {
        let rlim = rlimit_for(4096 * BYTES_PER_MB);
        assert_eq!(rlim.rlim_cur, 4096 * BYTES_PER_MB as libc::rlim_t);
        assert_eq!(rlim.rlim_max, rlim.rlim_cur);
    }

    /// Run `probe` in a forked child and return its exit code. The child must only take direct
    /// syscalls: the test harness is multi-threaded, so allocating or logging after `fork` can
    /// deadlock on a lock another thread held at the fork.
    #[cfg(unix)]
    fn in_forked_child(probe: impl FnOnce() -> bool) -> i32 {
        // SAFETY: `fork` has no precondition; the child makes no allocation before `_exit`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
        if pid == 0 {
            let ok = probe();
            // SAFETY: `_exit` terminates without running destructors or taking locks.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid, "waitpid: {}", std::io::Error::last_os_error());
        assert!(libc::WIFEXITED(status), "the probe child did not exit normally");
        libc::WEXITSTATUS(status)
    }

    /// Finding #1/#5: the CPU ceiling is really set, and `applied` reports what the kernel accepted
    /// rather than what was asked for.
    #[cfg(unix)]
    #[test]
    fn the_cpu_ceiling_is_applied_and_read_back() {
        let requested = 7_u64;
        let code = in_forked_child(|| {
            let applied = WorkerLimits {
                memory_bytes: None,
                cpu_secs: Some(requested),
            }
            .apply_unix()
            .applied;
            applied.cpu_secs == Some(requested)
        });
        assert_eq!(code, 0, "the kernel must report the CPU ceiling the worker set");
    }

    /// Finding #2: macOS refuses a finite `RLIMIT_AS` with `EINVAL`; the worker must report no memory
    /// ceiling so the parent cannot blame a later abort on one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refused_address_space_ceiling_is_not_reported_as_applied() {
        let code = in_forked_child(|| {
            let applied = WorkerLimits {
                memory_bytes: Some(64 * BYTES_PER_MB),
                cpu_secs: None,
            }
            .apply_unix();
            applied.memory_error.is_some() && applied.applied.memory_bytes.is_none()
        });
        assert_eq!(
            code, 0,
            "macOS refuses RLIMIT_AS and the worker must report no memory ceiling"
        );
    }

    #[test]
    fn the_limits_survive_the_request_wire() {
        let limits = WorkerLimits {
            memory_bytes: Some(2048 * BYTES_PER_MB),
            cpu_secs: Some(600),
        };
        let encoded = rmp_serde::to_vec_named(&limits).expect("encode");
        let back: WorkerLimits = rmp_serde::from_slice(&encoded).expect("decode");
        assert_eq!(back, limits);
    }
}
