//! The macOS sandbox layer (issue #722): a Seatbelt profile loaded with `sandbox_init`, the call
//! behind `sandbox-exec`. It is deprecated in Apple's headers and has no replacement for a process
//! confining itself, which is why `sandbox-exec` and Chromium still use it. The profile text comes
//! from [`super::doc_sandbox_filters::seatbelt_profile`]; this module canonicalises the paths (the
//! profile matches real paths, and `/var` is a link to `/private/var`) and makes the call.

use std::ffi::{CStr, CString, c_char, c_int};

use super::doc_sandbox::Enforcement;
use super::doc_sandbox_filters::seatbelt_profile;
use super::doc_sandbox_policy::SandboxPolicy;

unsafe extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

/// Load the Seatbelt profile for `policy` into this process.
pub(super) fn apply(policy: &SandboxPolicy) -> Enforcement {
    let mut enforcement = Enforcement::default();
    match load(policy) {
        Ok(()) => enforcement.enforced.push("seatbelt".to_string()),
        Err(notice) => enforcement.notices.push(notice),
    }
    enforcement
}

/// `policy` with every grant that exists replaced by its canonical path; a grant for a path this
/// machine lacks stays as written, and matches nothing.
fn canonical(policy: &SandboxPolicy) -> SandboxPolicy {
    let mut policy = policy.clone();
    for grant in &mut policy.grants {
        if let Ok(real) = grant.path.canonicalize() {
            grant.path = real;
        }
    }
    policy
}

fn load(policy: &SandboxPolicy) -> Result<(), String> {
    let profile = seatbelt_profile(&canonical(policy))?;
    let profile = CString::new(profile).map_err(|_| "the sandbox profile holds a NUL byte".to_string())?;
    let mut error: *mut c_char = std::ptr::null_mut();
    // SAFETY: `profile` is a NUL-terminated string that outlives the call; flags `0` means the first
    // argument is profile text, not a named profile; `error` is a valid out-parameter.
    let status = unsafe { sandbox_init(profile.as_ptr(), 0, &raw mut error) };
    if status == 0 {
        return Ok(());
    }
    let detail = if error.is_null() {
        "no detail".to_string()
    } else {
        // SAFETY: on failure `sandbox_init` stores a NUL-terminated message in `error`, which
        // `sandbox_free_error` releases once.
        unsafe {
            let message = CStr::from_ptr(error).to_string_lossy().into_owned();
            sandbox_free_error(error);
            message
        }
    };
    Err(format!(
        "the macOS sandbox refused its profile ({detail}); the worker can read and write whatever the user can"
    ))
}

#[cfg(test)]
mod tests {
    use super::super::doc_sandbox_policy::{Host, SandboxSpec};
    use super::*;

    /// Run `probe` in a forked child and return its exit code; the child only makes direct calls.
    fn in_forked_child(probe: impl FnOnce() -> i32) -> i32 {
        // SAFETY: `fork` has no precondition; the child ends with `_exit`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", std::io::Error::last_os_error());
        if pid == 0 {
            let code = probe();
            // SAFETY: `_exit` ends the child without destructors or locks.
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        // SAFETY: `status` is a valid out-parameter and `pid` is this test's child.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(
            libc::WIFEXITED(status),
            "the probe child did not exit normally ({status})"
        );
        libc::WEXITSTATUS(status)
    }

    #[test]
    fn a_sandboxed_process_cannot_use_the_network_or_write_outside_its_scratch_directory() {
        let scratch = tempfile::tempdir().expect("scratch");
        let other = tempfile::tempdir().expect("other directory");
        let outside = CString::new(other.path().join("out.txt").to_str().expect("utf-8")).expect("path");
        let inside = CString::new(scratch.path().join("out.txt").to_str().expect("utf-8")).expect("path");
        let spec = SandboxSpec {
            scratch: scratch.path().to_path_buf(),
            ..SandboxSpec::default()
        };
        let policy = SandboxPolicy::for_host(Host::MacOs, &spec);
        let held = in_forked_child(|| {
            if !apply(&policy).notices.is_empty() {
                return 128;
            }
            // SAFETY: plain system calls on live, NUL-terminated paths.
            unsafe {
                let mut held = 0;
                // Seatbelt leaves `socket` itself alone and refuses the network operations on it, so
                // the restriction shows as `EPERM` from `connect` (an open port would answer, a closed
                // one would say `ECONNREFUSED`).
                let socket = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
                if socket < 0 {
                    held |= 1;
                } else {
                    let mut address: libc::sockaddr_in = std::mem::zeroed();
                    address.sin_family = libc::AF_INET as libc::sa_family_t;
                    address.sin_port = 9u16.to_be();
                    address.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
                    let size = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
                    let connected = libc::connect(socket, (&raw const address).cast(), size);
                    if connected < 0 && *libc::__error() == libc::EPERM {
                        held |= 1;
                    }
                    libc::close(socket);
                }
                if libc::open(outside.as_ptr(), libc::O_WRONLY | libc::O_CREAT, 0o600) < 0 {
                    held |= 2;
                }
                let fd = libc::open(inside.as_ptr(), libc::O_WRONLY | libc::O_CREAT, 0o600);
                if fd >= 0 {
                    held |= 4;
                    libc::close(fd);
                }
                if libc::fork() < 0 {
                    held |= 8;
                }
                held
            }
        });
        assert_ne!(held, 128, "sandbox_init refused the profile");
        assert_eq!(held, 1 | 2 | 4 | 8, "restrictions that held: {held:#06b}");
    }
}
