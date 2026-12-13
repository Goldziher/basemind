//! The two filter languages the sandbox speaks, built as plain data so they are testable on any
//! host (issue #722): the classic-BPF program Linux's seccomp loads, and the Seatbelt profile macOS's
//! `sandbox_init` takes. Neither function makes a system call; the platform modules load what these
//! return.

use std::path::Path;

use super::doc_sandbox_policy::{Access, MACOS_DENIED_READ, SandboxPolicy};

/// One classic-BPF instruction, laid out as the kernel's `struct sock_filter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct BpfInsn {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JEQ_K: u16 = 0x15;
const BPF_JSET_K: u16 = 0x45;
const BPF_RET_K: u16 = 0x06;

/// Offsets into the kernel's `struct seccomp_data`.
const OFFSET_NR: u32 = 0;
const OFFSET_ARCH: u32 = 4;
/// Low half of the first argument on a little-endian host, which is every architecture this filter
/// is built for.
const OFFSET_ARG0_LOW: u32 = 16;

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_ERRNO: u32 = 0x0005_0000;

/// `clone` flag that makes the new task a thread of the caller rather than a process.
pub(crate) const CLONE_THREAD: u32 = 0x0001_0000;

/// What the filter does to one system call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeccompRule {
    /// Fail the call with `errno`.
    Deny { nr: u32, errno: u32 },
    /// Fail `clone` with `errno` unless its flags ask for a thread, so a worker still starts threads
    /// but never a process.
    DenyProcessClone { nr: u32, errno: u32 },
}

/// A program that kills the process when it runs under another architecture's syscall numbering (the
/// 32-bit compatibility entry point would otherwise bypass every number below), applies `rules`, and
/// allows everything else.
pub(crate) fn seccomp_program(arch: u32, rules: &[SeccompRule]) -> Vec<BpfInsn> {
    let ins = |code, jt, jf, k| BpfInsn { code, jt, jf, k };
    let mut program = vec![
        ins(BPF_LD_W_ABS, 0, 0, OFFSET_ARCH),
        ins(BPF_JEQ_K, 1, 0, arch),
        ins(BPF_RET_K, 0, 0, RET_KILL_PROCESS),
        ins(BPF_LD_W_ABS, 0, 0, OFFSET_NR),
    ];
    for rule in rules {
        match *rule {
            SeccompRule::Deny { nr, errno } => {
                program.push(ins(BPF_JEQ_K, 0, 1, nr));
                program.push(ins(BPF_RET_K, 0, 0, RET_ERRNO | (errno & 0xffff)));
            }
            SeccompRule::DenyProcessClone { nr, errno } => {
                program.push(ins(BPF_JEQ_K, 0, 4, nr));
                program.push(ins(BPF_LD_W_ABS, 0, 0, OFFSET_ARG0_LOW));
                program.push(ins(BPF_JSET_K, 1, 0, CLONE_THREAD));
                program.push(ins(BPF_RET_K, 0, 0, RET_ERRNO | (errno & 0xffff)));
                program.push(ins(BPF_LD_W_ABS, 0, 0, OFFSET_NR));
            }
        }
    }
    program.push(ins(BPF_RET_K, 0, 0, RET_ALLOW));
    program
}

/// A path as a Seatbelt string literal, or `None` when it cannot be written as one: not UTF-8, or
/// holding a control character that would let a path end the string early.
fn sbpl_string(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// The Seatbelt profile for `policy`: everything is allowed except the network, new processes, every
/// write, and the user's home and volumes; the grants then re-allow exactly what the policy names.
/// Later rules win in Seatbelt, which is why the allows come last. A path that cannot be quoted is
/// an error rather than a silently narrower profile.
pub(crate) fn seatbelt_profile(policy: &SandboxPolicy) -> Result<String, String> {
    let quote = |path: &Path| {
        sbpl_string(path).ok_or_else(|| format!("{} cannot be written in a sandbox profile", path.display()))
    };
    let mut lines = vec!["(version 1)".to_string(), "(allow default)".to_string()];
    if policy.deny_network {
        lines.push("(deny network*)".to_string());
    }
    if policy.deny_process_creation {
        lines.push("(deny process-fork)".to_string());
        lines.push("(deny process-exec*)".to_string());
    }
    lines.push("(deny file-write*)".to_string());
    for denied in MACOS_DENIED_READ {
        lines.push(format!("(deny file-read* (subpath {}))", quote(Path::new(denied))?));
    }
    for grant in &policy.grants {
        let path = quote(&grant.path)?;
        lines.push(format!("(allow file-read* (subpath {path}))"));
        if grant.access == Access::ReadWrite {
            lines.push(format!("(allow file-write* (subpath {path}))"));
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::doc_sandbox_policy::{Host, SandboxSpec};
    use super::*;

    const ARCH: u32 = 0xC000_003E;
    const SOCKET: u32 = 41;
    const EXECVE: u32 = 59;
    const CLONE: u32 = 56;
    const READ: u32 = 0;
    const EPERM: u32 = 1;

    /// What a seccomp program returns for a call, by interpreting the BPF it holds.
    fn run(program: &[BpfInsn], arch: u32, nr: u32, arg0: u32) -> u32 {
        let (mut acc, mut pc) = (0u32, 0usize);
        loop {
            let insn = program[pc];
            pc += 1;
            match insn.code {
                BPF_LD_W_ABS => {
                    acc = match insn.k {
                        OFFSET_NR => nr,
                        OFFSET_ARCH => arch,
                        OFFSET_ARG0_LOW => arg0,
                        other => panic!("unexpected load offset {other}"),
                    };
                }
                BPF_JEQ_K => pc += usize::from(if acc == insn.k { insn.jt } else { insn.jf }),
                BPF_JSET_K => pc += usize::from(if acc & insn.k != 0 { insn.jt } else { insn.jf }),
                BPF_RET_K => return insn.k,
                other => panic!("unexpected opcode {other:#x}"),
            }
        }
    }

    fn program() -> Vec<BpfInsn> {
        seccomp_program(
            ARCH,
            &[
                SeccompRule::Deny {
                    nr: SOCKET,
                    errno: EPERM,
                },
                SeccompRule::Deny {
                    nr: EXECVE,
                    errno: EPERM,
                },
                SeccompRule::DenyProcessClone {
                    nr: CLONE,
                    errno: EPERM,
                },
            ],
        )
    }

    #[test]
    fn a_denied_call_fails_with_its_errno_and_any_other_call_is_allowed() {
        let program = program();
        assert_eq!(run(&program, ARCH, SOCKET, 0), RET_ERRNO | EPERM);
        assert_eq!(run(&program, ARCH, EXECVE, 0), RET_ERRNO | EPERM);
        assert_eq!(run(&program, ARCH, READ, 0), RET_ALLOW);
    }

    #[test]
    fn clone_is_refused_for_a_process_and_allowed_for_a_thread() {
        let program = program();
        assert_eq!(run(&program, ARCH, CLONE, 0x11), RET_ERRNO | EPERM, "SIGCHLD: a fork");
        assert_eq!(run(&program, ARCH, CLONE, CLONE_THREAD | 0x100), RET_ALLOW, "a thread");
    }

    #[test]
    fn a_rule_after_clone_still_sees_the_syscall_number() {
        let program = rules_after_clone();
        assert_eq!(run(&program, ARCH, SOCKET, 0), RET_ERRNO | EPERM);
        assert_eq!(run(&program, ARCH, CLONE, CLONE_THREAD), RET_ALLOW);
    }

    fn rules_after_clone() -> Vec<BpfInsn> {
        seccomp_program(
            ARCH,
            &[
                SeccompRule::DenyProcessClone {
                    nr: CLONE,
                    errno: EPERM,
                },
                SeccompRule::Deny {
                    nr: SOCKET,
                    errno: EPERM,
                },
            ],
        )
    }

    #[test]
    fn another_architecture_kills_the_process() {
        assert_eq!(run(&program(), 0x4000_0003, READ, 0), RET_KILL_PROCESS);
    }

    fn policy() -> SandboxPolicy {
        SandboxPolicy::for_host(
            Host::MacOs,
            &SandboxSpec {
                scratch: PathBuf::from("/private/var/folders/x/scratch"),
                read_roots: vec![PathBuf::from("/Users/me/.cargo/bin")],
                ..SandboxSpec::default()
            },
        )
    }

    #[test]
    fn the_profile_denies_before_it_allows() {
        let profile = seatbelt_profile(&policy()).expect("profile");
        let position = |needle: &str| profile.find(needle).unwrap_or_else(|| panic!("{needle} in\n{profile}"));
        for denial in [
            "(deny network*)",
            "(deny process-fork)",
            "(deny process-exec*)",
            "(deny file-write*)",
        ] {
            assert!(position(denial) < position("(allow file-write*"), "{denial}");
        }
        assert!(
            position("(deny file-read* (subpath \"/Users\"))")
                < position("(allow file-read* (subpath \"/Users/me/.cargo/bin\"))")
        );
        assert!(profile.contains("(allow file-write* (subpath \"/private/var/folders/x/scratch\"))"));
        assert!(
            !profile.contains("(allow file-write* (subpath \"/Users"),
            "the extra read root is not writable"
        );
    }

    #[test]
    fn a_path_that_could_end_the_string_is_refused() {
        let mut policy = policy();
        policy.grants[0].path = PathBuf::from("/tmp/a\"))(allow default)(\"");
        let profile = seatbelt_profile(&policy).expect("quotes are escaped");
        assert!(profile.contains("\\\"))(allow default)(\\\""), "{profile}");
        policy.grants[0].path = PathBuf::from("/tmp/a\nb");
        assert!(seatbelt_profile(&policy).is_err());
    }
}
