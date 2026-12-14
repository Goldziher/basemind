//! The Windows sandbox layers (issue #722), declared by hand like the job-object code in
//! [`super::doc_worker_limits`] so the engine takes no `windows-sys` dependency:
//!
//! - **Low integrity.** The worker lowers its own token's integrity level to Low. A Low process can
//!   write only to Low-labelled locations, which is the scratch directory the scanning process
//!   labels before it starts the worker ([`prepare_scratch`]) and nothing else of the user's. It
//!   can still read what the user can read.
//! - **A job object** that allows one active process (the worker itself, so no child process) and
//!   forbids UI access to the desktop, clipboard and system parameters.
//!
//! Not isolated on Windows: **reads** are not confined (Windows has no unprivileged way to narrow
//! them short of an AppContainer, which would also change how the worker is spawned) and the
//! **network** stays open for the same reason. Those two gaps are reported as notices so
//! `worker_sandbox = "require"` refuses to run here, rather than claiming a confinement that is not
//! there.

use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::process::Command;

use super::doc_sandbox::Enforcement;
use super::doc_sandbox_policy::SandboxPolicy;

const SID_LOW_INTEGRITY: &str = "S-1-16-4096";
const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_INTEGRITY_LEVEL_CLASS: i32 = 25;
const SE_GROUP_INTEGRITY: u32 = 0x0000_0020;

const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0000_0008;
const JOB_BASIC_LIMIT_CLASS: i32 = 2;
const JOB_BASIC_UI_RESTRICTIONS_CLASS: i32 = 4;
/// Handles, both clipboard rights, system parameters, display settings, global atoms, the desktop
/// and exiting Windows: every `JOB_OBJECT_UILIMIT_*` flag.
const JOB_ALL_UI_LIMITS: u32 = 0x0000_00FF;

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
struct BasicUiRestrictions {
    ui_restrictions_class: u32,
}

#[repr(C)]
struct TokenMandatoryLabel {
    sid: *mut c_void,
    attributes: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(job: *mut c_void, class: i32, info: *mut c_void, length: u32) -> i32;
    fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn SetTokenInformation(token: *mut c_void, class: i32, info: *mut c_void, length: u32) -> i32;
    fn ConvertStringSidToSidW(text: *const u16, sid: *mut *mut c_void) -> i32;
    fn GetLengthSid(sid: *mut c_void) -> u32;
}

/// Label `scratch` Low integrity, inherited by what it will hold, so a Low worker can write there.
/// Run by the scanning process before it starts the worker, with the `icacls` that ships with
/// Windows.
pub(super) fn prepare_scratch(scratch: &Path) -> io::Result<()> {
    let status = Command::new("icacls")
        .arg(scratch)
        .args(["/setintegritylevel", "(OI)(CI)L"])
        .stdout(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("icacls exited with {status}")))
    }
}

/// Apply the layers; the policy's paths are not used (see the module documentation).
pub(super) fn apply(policy: &SandboxPolicy) -> Enforcement {
    let mut enforcement = Enforcement::default();
    match lower_integrity() {
        Ok(()) => enforcement.enforced.push("low integrity".to_string()),
        Err(error) => enforcement.notices.push(format!(
            "could not lower the worker to low integrity ({error}); it can write wherever the user can"
        )),
    }
    if policy.deny_process_creation {
        match limit_job() {
            Ok(()) => enforcement.enforced.push("job object (no child process)".to_string()),
            Err(error) => enforcement.notices.push(format!(
                "could not limit the worker's job object ({error}); it can start processes"
            )),
        }
    }
    enforcement
        .notices
        .push("Windows does not confine the worker's reads or network access".to_string());
    enforcement
}

fn lower_integrity() -> io::Result<()> {
    let sid_text: Vec<u16> = SID_LOW_INTEGRITY.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sid: *mut c_void = std::ptr::null_mut();
    let mut token: *mut c_void = std::ptr::null_mut();
    // SAFETY: `sid_text` is NUL-terminated UTF-16; the out-parameters are valid pointers; the
    // process pseudo-handle needs no closing; `sid` is released with `LocalFree` and `token` with
    // `CloseHandle` before returning; the label struct and length describe the SID the call reads.
    unsafe {
        if ConvertStringSidToSidW(sid_text.as_ptr(), &raw mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_DEFAULT | TOKEN_QUERY, &raw mut token) == 0 {
            Err(io::Error::last_os_error())
        } else {
            let mut label = TokenMandatoryLabel {
                sid,
                attributes: SE_GROUP_INTEGRITY,
            };
            let length = std::mem::size_of::<TokenMandatoryLabel>() as u32 + GetLengthSid(sid);
            let set = SetTokenInformation(token, TOKEN_INTEGRITY_LEVEL_CLASS, (&raw mut label).cast(), length);
            let result = if set == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            };
            CloseHandle(token);
            result
        };
        LocalFree(sid);
        result
    }
}

fn limit_job() -> io::Result<()> {
    let mut basic = BasicLimitInformation {
        limit_flags: JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        active_process_limit: 1,
        ..BasicLimitInformation::default()
    };
    let mut ui = BasicUiRestrictions {
        ui_restrictions_class: JOB_ALL_UI_LIMITS,
    };
    // SAFETY: an anonymous job; each information struct is the size its class declares; the job
    // handle is kept open on purpose (closing it would not lift the limits, but the process stays in
    // the job either way) and is closed on failure.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let configured = SetInformationJobObject(
            job,
            JOB_BASIC_LIMIT_CLASS,
            (&raw mut basic).cast(),
            std::mem::size_of::<BasicLimitInformation>() as u32,
        ) != 0
            && SetInformationJobObject(
                job,
                JOB_BASIC_UI_RESTRICTIONS_CLASS,
                (&raw mut ui).cast(),
                std::mem::size_of::<BasicUiRestrictions>() as u32,
            ) != 0
            && AssignProcessToJobObject(job, GetCurrentProcess()) != 0;
        if configured {
            Ok(())
        } else {
            let error = io::Error::last_os_error();
            CloseHandle(job);
            Err(error)
        }
    }
}
