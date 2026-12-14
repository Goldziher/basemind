//! The Linux sandbox layers (issue #722): Landlock confines the filesystem, seccomp removes the
//! network and process creation. Both are applied by the worker to itself, before it parses
//! anything, and neither can be lifted afterwards. Threads started after that inherit both; the
//! seccomp filter is also synchronised onto threads that already exist, Landlock is not (the worker
//! parses on threads it starts per document, after the sandbox is in place).
//!
//! Each layer is independent and optional. Landlock needs Linux 5.13 and the `landlock` LSM enabled;
//! seccomp needs only `no_new_privs`. A layer the kernel refuses is returned as a notice, not an
//! error, and the worker carries on with the layers it has (`[documents] worker_sandbox = "require"`
//! turns a notice into a refusal, see [`super::doc_sandbox`]). No crate is used: the three Landlock
//! calls and `prctl` go through `libc::syscall` and `libc::prctl`, and the seccomp program is built by
//! [`super::doc_sandbox_filters`].

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::doc_sandbox::Enforcement;
use super::doc_sandbox_filters::{SeccompRule, seccomp_program};
use super::doc_sandbox_policy::{Access, SandboxPolicy};

/// Landlock's system calls. These numbers are the same on every architecture (they postdate the
/// per-architecture tables).
const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

const LANDLOCK_CREATE_RULESET_VERSION: libc::c_ulong = 1;
const LANDLOCK_RULE_PATH_BENEATH: libc::c_int = 1;

const FS_WRITE_FILE: u64 = 1 << 1;
const FS_READ_FILE: u64 = 1 << 2;
const FS_READ_DIR: u64 = 1 << 3;
const FS_REFER: u64 = 1 << 13;
const FS_TRUNCATE: u64 = 1 << 14;
/// Every filesystem right Landlock's first ABI defines except `EXECUTE`: `execve` is removed by
/// seccomp, and handling `EXECUTE` would stop the loader mapping a library it has already opened.
const FS_ABI1: u64 = (1 << 13) - 1 - 1;
const NET_BIND_CONNECT_TCP: u64 = 0b11;

const SECCOMP_SET_MODE_FILTER: libc::c_uint = 1;
const SECCOMP_FILTER_FLAG_TSYNC: libc::c_ulong = 1;

/// `struct landlock_ruleset_attr`: the first field is all ABI 1 knows; the second, from ABI 4, is
/// passed only when the kernel's version is at least that.
#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

/// `struct landlock_path_beneath_attr`, which the kernel declares packed.
#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

/// Apply every layer this kernel offers.
pub(super) fn apply(policy: &SandboxPolicy) -> Enforcement {
    let mut enforcement = Enforcement::default();
    // SAFETY: `prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)` takes five integers and changes only this
    // process's flag.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        enforcement.notices.push(format!(
            "the Linux sandbox is off: no_new_privs could not be set ({})",
            io::Error::last_os_error()
        ));
        return enforcement;
    }
    match restrict_filesystem(policy) {
        Ok(abi) => enforcement.enforced.push(format!("landlock (ABI {abi})")),
        Err(notice) => enforcement.notices.push(notice),
    }
    match install_seccomp(policy) {
        Ok(()) => enforcement.enforced.push("seccomp".to_string()),
        Err(notice) => enforcement.notices.push(notice),
    }
    enforcement
}

/// The rights Landlock can enforce at `abi`, and the ones a grant of `access` hands out.
fn handled_fs(abi: i32) -> u64 {
    let mut handled = FS_ABI1;
    if abi >= 2 {
        handled |= FS_REFER;
    }
    if abi >= 3 {
        handled |= FS_TRUNCATE;
    }
    handled
}

/// What `access` allows on a path that is a directory or a plain file. A rule on a file may carry
/// only the file rights, or the kernel refuses it.
fn allowed_rights(access: Access, is_dir: bool, handled: u64) -> u64 {
    let rights = match (access, is_dir) {
        (Access::Read, true) => FS_READ_FILE | FS_READ_DIR,
        (Access::Read, false) => FS_READ_FILE,
        (Access::ReadWrite, true) => handled,
        (Access::ReadWrite, false) => FS_READ_FILE | FS_WRITE_FILE | FS_TRUNCATE,
    };
    rights & handled
}

/// Confine the filesystem to the policy's grants. Returns the ABI version enforced.
fn restrict_filesystem(policy: &SandboxPolicy) -> Result<i32, String> {
    // SAFETY: with a null attribute and the VERSION flag the call only reports the ABI version.
    let abi = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            std::ptr::null::<RulesetAttr>(),
            0 as libc::size_t,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    let abi = i32::try_from(abi).unwrap_or(-1);
    if abi < 1 {
        return Err(format!(
            "Landlock is unavailable ({}); the worker can read and write whatever the user can",
            io::Error::last_os_error()
        ));
    }
    let handled = handled_fs(abi);
    let attr = RulesetAttr {
        handled_access_fs: handled,
        handled_access_net: if abi >= 4 && policy.deny_network {
            NET_BIND_CONNECT_TCP
        } else {
            0
        },
    };
    let size = if abi >= 4 {
        std::mem::size_of::<RulesetAttr>()
    } else {
        std::mem::size_of::<u64>()
    };
    // SAFETY: `attr` is a live `landlock_ruleset_attr` and `size` is no larger than it.
    let ruleset = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, &raw const attr, size, 0 as libc::c_ulong) };
    if ruleset < 0 {
        return Err(format!("Landlock refused a ruleset ({})", io::Error::last_os_error()));
    }
    let ruleset =
        libc::c_int::try_from(ruleset).map_err(|_| "Landlock returned an out-of-range descriptor".to_string())?;
    let outcome = add_grants(ruleset, policy, handled).and_then(|()| {
        // SAFETY: `ruleset` is the descriptor created above; the call takes no pointers.
        if unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset, 0 as libc::c_ulong) } == 0 {
            Ok(())
        } else {
            Err(format!(
                "Landlock refused to restrict the worker ({})",
                io::Error::last_os_error()
            ))
        }
    });
    // SAFETY: `ruleset` is a descriptor this function owns and has not closed.
    unsafe { libc::close(ruleset) };
    outcome.map(|()| abi)
}

/// Add one path-beneath rule per grant that exists on this machine.
fn add_grants(ruleset: libc::c_int, policy: &SandboxPolicy, handled: u64) -> Result<(), String> {
    for grant in &policy.grants {
        let Some(fd) = open_path(&grant.path) else { continue };
        let rule = PathBeneathAttr {
            allowed_access: allowed_rights(grant.access, grant.path.is_dir(), handled),
            parent_fd: fd,
        };
        // SAFETY: `rule` is a live `landlock_path_beneath_attr` and `ruleset` and `fd` are open.
        let added = unsafe {
            libc::syscall(
                SYS_LANDLOCK_ADD_RULE,
                ruleset,
                LANDLOCK_RULE_PATH_BENEATH,
                &raw const rule,
                0 as libc::c_uint,
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: `fd` was opened by `open_path` and is closed once.
        unsafe { libc::close(fd) };
        if added != 0 {
            return Err(format!(
                "Landlock refused a rule for {} ({error})",
                grant.path.display()
            ));
        }
    }
    Ok(())
}

/// A descriptor naming `path` for a Landlock rule, or `None` when it does not exist on this machine
/// (a grant for a directory this distribution lacks is not an error).
fn open_path(path: &Path) -> Option<libc::c_int> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    (fd >= 0).then_some(fd)
}

/// The syscalls the filter refuses, with `errno`.
fn seccomp_rules(policy: &SandboxPolicy) -> Vec<SeccompRule> {
    let deny = |nr: libc::c_long, errno: libc::c_int| SeccompRule::Deny {
        nr: nr as u32,
        errno: errno as u32,
    };
    let mut rules = Vec::new();
    if policy.deny_network {
        rules.extend(
            [
                libc::SYS_socket,
                libc::SYS_connect,
                libc::SYS_bind,
                libc::SYS_listen,
                libc::SYS_accept,
                libc::SYS_accept4,
            ]
            .map(|nr| deny(nr, libc::EPERM)),
        );
    }
    if policy.deny_process_creation {
        rules.extend([libc::SYS_execve, libc::SYS_execveat].map(|nr| deny(nr, libc::EPERM)));
        #[cfg(target_arch = "x86_64")]
        rules.extend([libc::SYS_fork, libc::SYS_vfork].map(|nr| deny(nr, libc::EPERM)));
        // glibc starts threads with `clone3` and falls back to `clone` on ENOSYS; `clone3`'s flags sit
        // behind a pointer a filter cannot read, so it is refused outright and `clone` is filtered.
        rules.push(deny(libc::SYS_clone3, libc::ENOSYS));
        rules.push(SeccompRule::DenyProcessClone {
            nr: libc::SYS_clone as u32,
            errno: libc::EPERM as u32,
        });
    }
    rules.extend(
        [
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_bpf,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_setns,
            libc::SYS_unshare,
            libc::SYS_chroot,
            libc::SYS_pivot_root,
            libc::SYS_kexec_load,
            libc::SYS_perf_event_open,
            libc::SYS_keyctl,
        ]
        .map(|nr| deny(nr, libc::EPERM)),
    );
    rules
}

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: Option<u32> = Some(0xC000_003E);
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: Option<u32> = Some(0xC000_00B7);
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const AUDIT_ARCH: Option<u32> = None;

/// Load the seccomp filter for `policy`.
fn install_seccomp(policy: &SandboxPolicy) -> Result<(), String> {
    let Some(arch) = AUDIT_ARCH else {
        return Err(
            "seccomp is not configured for this CPU architecture; the worker keeps network and process creation"
                .to_string(),
        );
    };
    let program = seccomp_program(arch, &seccomp_rules(policy));
    let filter = libc::sock_fprog {
        len: u16::try_from(program.len()).map_err(|_| "the seccomp program is too long".to_string())?,
        filter: program.as_ptr().cast_mut().cast::<libc::sock_filter>(),
    };
    // SAFETY: `filter` points at `len` instructions of the kernel's `sock_filter` layout (`BpfInsn`
    // is `repr(C)` with the same fields), and the kernel copies them before the call returns. The
    // TSYNC flag applies the filter to every thread the worker already has, not only this one.
    let loaded = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_TSYNC,
            &raw const filter,
        )
    };
    if loaded == 0 {
        Ok(())
    } else {
        Err(format!(
            "seccomp refused the filter ({}); the worker keeps network and process creation",
            io::Error::last_os_error()
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::doc_sandbox_policy::{Host, SandboxSpec};
    use super::*;

    #[test]
    fn a_file_rule_carries_only_file_rights() {
        let handled = handled_fs(3);
        let file = allowed_rights(Access::ReadWrite, false, handled);
        assert_eq!(file, FS_READ_FILE | FS_WRITE_FILE | FS_TRUNCATE);
        assert_eq!(allowed_rights(Access::Read, false, handled), FS_READ_FILE);
        assert_eq!(allowed_rights(Access::Read, true, handled), FS_READ_FILE | FS_READ_DIR);
        assert_eq!(allowed_rights(Access::ReadWrite, true, handled), handled);
    }

    #[test]
    fn rights_a_kernel_does_not_know_are_not_requested() {
        assert_eq!(handled_fs(1) & (FS_REFER | FS_TRUNCATE), 0);
        assert_eq!(handled_fs(2) & FS_TRUNCATE, 0);
        assert_ne!(handled_fs(3) & FS_TRUNCATE, 0);
        assert_eq!(
            allowed_rights(Access::ReadWrite, false, handled_fs(1)),
            FS_READ_FILE | FS_WRITE_FILE
        );
    }

    /// Run `probe` in a forked child and return its exit code. The child makes only direct system
    /// calls: the test harness is multi-threaded, so allocating after `fork` can deadlock.
    fn in_forked_child(probe: impl FnOnce() -> i32) -> i32 {
        // SAFETY: `fork` has no precondition; the child allocates nothing before `_exit`.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork: {}", io::Error::last_os_error());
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

    /// Exit codes of the probe, so a failure names which restriction did not hold.
    const SOCKET_DENIED: i32 = 1;
    const OUTSIDE_READ_DENIED: i32 = 2;
    const OUTSIDE_WRITE_DENIED: i32 = 4;
    const SCRATCH_WRITABLE: i32 = 8;
    const FORK_DENIED: i32 = 16;

    /// Sandbox this process and report which restrictions held. `outside` is a readable file the
    /// policy does not grant; `inside` is a file under the granted scratch directory.
    fn probe(spec: &SandboxSpec, outside: &CString, inside: &CString) -> i32 {
        let policy = SandboxPolicy::for_host(Host::Linux, spec);
        let applied = apply(&policy);
        if !applied.notices.is_empty() {
            return 128;
        }
        let mut held = 0;
        // SAFETY: plain system calls on live, NUL-terminated paths.
        unsafe {
            if libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) < 0 {
                held |= SOCKET_DENIED;
            }
            if libc::open(outside.as_ptr(), libc::O_RDONLY) < 0 {
                held |= OUTSIDE_READ_DENIED;
            }
            if libc::open(outside.as_ptr(), libc::O_WRONLY | libc::O_APPEND) < 0 {
                held |= OUTSIDE_WRITE_DENIED;
            }
            let fd = libc::open(inside.as_ptr(), libc::O_WRONLY | libc::O_CREAT, 0o600);
            if fd >= 0 {
                held |= SCRATCH_WRITABLE;
                libc::close(fd);
            }
            if libc::fork() < 0 {
                held |= FORK_DENIED;
            }
        }
        held
    }

    #[test]
    fn a_sandboxed_process_cannot_open_a_socket_or_reach_outside_its_scratch_directory() {
        let scratch = tempfile::tempdir().expect("scratch");
        let other = tempfile::tempdir().expect("other directory");
        let outside_path = other.path().join("secret.txt");
        std::fs::write(&outside_path, "secret").expect("write");
        let outside = CString::new(outside_path.as_os_str().as_bytes()).expect("path");
        let inside = CString::new(scratch.path().join("out.txt").as_os_str().as_bytes()).expect("path");
        let spec = SandboxSpec {
            scratch: PathBuf::from(scratch.path()),
            ..SandboxSpec::default()
        };
        let held = in_forked_child(|| probe(&spec, &outside, &inside));
        if held == 128 {
            eprintln!("skipped: this kernel offers no complete sandbox (see the worker notices)");
            return;
        }
        let all = SOCKET_DENIED | OUTSIDE_READ_DENIED | OUTSIDE_WRITE_DENIED | SCRATCH_WRITABLE | FORK_DENIED;
        assert_eq!(held, all, "restrictions that held: {held:#07b}, wanted {all:#07b}");
    }
}
