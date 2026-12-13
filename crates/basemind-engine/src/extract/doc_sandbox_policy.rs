//! What an extraction worker may touch once it has sandboxed itself (issue #722).
//!
//! This module is the policy table and nothing else: which paths a worker may read or write, and
//! which capabilities it gives up. It makes no operating-system call, so every row is unit-testable
//! on any host. The per-platform modules ([`super::doc_sandbox_linux`], [`super::doc_sandbox_macos`],
//! [`super::doc_sandbox_windows`]) translate a [`SandboxPolicy`] into Landlock and seccomp, a Seatbelt
//! profile, or a restricted token and job object.
//!
//! The rule is the issue's: the worker reads its input and writes only its scratch directory, opens
//! no network connection and starts no process. The input is not named in the policy. A pooled worker
//! serves many documents and a sandbox cannot be widened, so the scanning process stages each
//! document into the worker's scratch directory ([`SandboxSpec::scratch`]) and the worker reads it
//! from there; the scratch directory is the only user data the worker can reach.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The operating system family a policy is built for. A parameter rather than a `cfg`, so the table
/// of each family can be tested on any host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Host {
    Linux,
    MacOs,
    Windows,
    Other,
}

impl Host {
    /// The family this binary was built for.
    pub(crate) const CURRENT: Self = if cfg!(target_os = "linux") {
        Self::Linux
    } else if cfg!(target_os = "macos") {
        Self::MacOs
    } else if cfg!(windows) {
        Self::Windows
    } else {
        Self::Other
    };

    /// Whether this family has a sandbox implementation.
    pub(crate) const fn is_supported(self) -> bool {
        !matches!(self, Self::Other)
    }
}

/// What the scanning process tells a worker about the sandbox it should build, sent with the first
/// request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SandboxSpec {
    /// Whether to sandbox at all, and what to do when a layer is missing.
    pub mode: crate::config::engine::DocSandbox,
    /// The worker's scratch directory: it reads and writes here, and the document it parses is staged
    /// here.
    pub scratch: PathBuf,
    /// Further directories the worker reads: the executable's directory (a lazily loaded library) and
    /// the operator's tessdata directory.
    pub read_roots: Vec<PathBuf>,
}

/// How much of a path a worker may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Read the file, or list and read everything under the directory.
    Read,
    /// Read, create, write and remove, under the directory (or write the file).
    ReadWrite,
}

/// One path and what a worker may do with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    pub path: PathBuf,
    pub access: Access,
}

/// Everything a sandboxed worker is allowed; anything not listed is denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxPolicy {
    /// The only paths the worker may touch.
    pub grants: Vec<Grant>,
    /// Refuse sockets: no connection, no listener.
    pub deny_network: bool,
    /// Refuse `fork`, `exec` and their relatives. Threads stay allowed.
    pub deny_process_creation: bool,
}

/// Paths every Linux process needs to run: the loader and its cache, the libraries, fonts, the time
/// zone, the CPU topology a thread pool reads, and the entropy and null devices.
const LINUX_READ: &[&str] = &[
    "/usr",
    "/lib",
    "/lib32",
    "/lib64",
    "/bin",
    "/sbin",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/fonts",
    "/etc/localtime",
    "/etc/os-release",
    "/proc/self",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/sys/devices/system/cpu",
    "/sys/fs/cgroup",
    "/dev/urandom",
    "/dev/random",
    "/dev/zero",
];

/// Device files a worker writes to.
const LINUX_READ_WRITE: &[&str] = &["/dev/null"];

/// What dyld, the system frameworks and the font and locale databases live in. The home directories
/// and mounted volumes are not here, and are denied by name in the profile.
const MACOS_READ: &[&str] = &[
    "/System",
    "/usr",
    "/Library/Fonts",
    "/Library/Frameworks",
    "/private/etc",
    "/private/var/db",
    "/dev/urandom",
    "/dev/random",
    "/dev/zero",
];

/// Directories a macOS worker is refused by name, because they hold the user's data.
pub(crate) const MACOS_DENIED_READ: &[&str] = &["/Users", "/Volumes", "/private/var/root", "/home"];

/// Device files a macOS worker writes to.
const MACOS_READ_WRITE: &[&str] = &["/dev/null"];

impl SandboxPolicy {
    /// The policy a worker applies on `host` for `spec`.
    pub(crate) fn for_host(host: Host, spec: &SandboxSpec) -> Self {
        let (system_read, system_read_write): (&[&str], &[&str]) = match host {
            Host::Linux => (LINUX_READ, LINUX_READ_WRITE),
            Host::MacOs => (MACOS_READ, MACOS_READ_WRITE),
            Host::Windows | Host::Other => (&[], &[]),
        };
        let grants = system_read
            .iter()
            .map(|path| (Path::new(path), Access::Read))
            .chain(
                system_read_write
                    .iter()
                    .map(|path| (Path::new(path), Access::ReadWrite)),
            )
            .map(|(path, access)| (path.to_path_buf(), access))
            .chain(spec.read_roots.iter().map(|root| (root.clone(), Access::Read)))
            .chain(std::iter::once((spec.scratch.clone(), Access::ReadWrite)))
            .map(|(path, access)| Grant { path, access })
            .collect();
        Self {
            grants,
            deny_network: true,
            deny_process_creation: true,
        }
    }

    /// The paths the worker may write.
    pub(crate) fn writable(&self) -> impl Iterator<Item = &Path> {
        self.grants
            .iter()
            .filter(|grant| grant.access == Access::ReadWrite)
            .map(|grant| grant.path.as_path())
    }

    /// Whether the worker may read `path`: it lies under a grant of either kind.
    pub(crate) fn may_read(&self, path: &Path) -> bool {
        self.grants.iter().any(|grant| path.starts_with(&grant.path))
    }

    /// Whether the worker may write `path`.
    pub(crate) fn may_write(&self, path: &Path) -> bool {
        self.writable().any(|root| path.starts_with(root))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SandboxSpec {
        SandboxSpec {
            mode: crate::config::engine::DocSandbox::Auto,
            scratch: PathBuf::from("/scratch/worker-1"),
            read_roots: vec![PathBuf::from("/opt/basemind/bin"), PathBuf::from("/srv/tessdata")],
        }
    }

    #[test]
    fn the_scratch_directory_is_the_only_writable_user_path() {
        for host in [Host::Linux, Host::MacOs, Host::Windows, Host::Other] {
            let policy = SandboxPolicy::for_host(host, &spec());
            assert!(policy.may_write(Path::new("/scratch/worker-1/input/a.pdf")), "{host:?}");
            assert!(!policy.may_write(Path::new("/home/user/a.pdf")), "{host:?}");
            assert!(
                !policy.may_write(Path::new("/srv/tessdata/eng.traineddata")),
                "{host:?}"
            );
            assert!(!policy.may_write(Path::new("/usr/lib/libc.so.6")), "{host:?}");
        }
    }

    #[test]
    fn a_worker_reads_its_scratch_the_extra_roots_and_the_system_but_not_the_home_directory() {
        let policy = SandboxPolicy::for_host(Host::Linux, &spec());
        for allowed in [
            "/scratch/worker-1/input/a.pdf",
            "/opt/basemind/bin/libpdfium.so",
            "/srv/tessdata/eng.traineddata",
            "/usr/lib/x86_64-linux-gnu/libc.so.6",
            "/etc/ld.so.cache",
        ] {
            assert!(policy.may_read(Path::new(allowed)), "{allowed}");
        }
        for denied in [
            "/home/user/.ssh/id_ed25519",
            "/etc/shadow",
            "/etc/passwd",
            "/root",
            "/tmp/other",
        ] {
            assert!(!policy.may_read(Path::new(denied)), "{denied}");
        }
    }

    #[test]
    fn the_only_writable_system_path_is_the_null_device() {
        for (host, null) in [(Host::Linux, "/dev/null"), (Host::MacOs, "/dev/null")] {
            let policy = SandboxPolicy::for_host(host, &spec());
            assert!(policy.may_write(Path::new(null)), "{host:?}");
            let writable: Vec<_> = policy.writable().collect();
            assert_eq!(writable, [Path::new(null), Path::new("/scratch/worker-1")], "{host:?}");
        }
    }

    #[test]
    fn every_policy_denies_the_network_and_process_creation() {
        for host in [Host::Linux, Host::MacOs, Host::Windows, Host::Other] {
            let policy = SandboxPolicy::for_host(host, &spec());
            assert!(policy.deny_network && policy.deny_process_creation, "{host:?}");
        }
    }

    #[test]
    fn a_macos_policy_never_grants_a_directory_it_also_denies_by_name() {
        let policy = SandboxPolicy::for_host(Host::MacOs, &spec());
        for denied in MACOS_DENIED_READ {
            assert!(
                policy
                    .grants
                    .iter()
                    .all(|grant| !Path::new(denied).starts_with(&grant.path) || grant.path == Path::new("/")),
                "{denied}"
            );
        }
    }

    #[test]
    fn an_unsupported_host_is_reported_as_such() {
        assert!(Host::Linux.is_supported() && Host::MacOs.is_supported() && Host::Windows.is_supported());
        assert!(!Host::Other.is_supported());
    }

    #[test]
    fn a_spec_survives_the_wire() {
        let encoded = rmp_serde::to_vec_named(&spec()).expect("encode");
        assert_eq!(rmp_serde::from_slice::<SandboxSpec>(&encoded).expect("decode"), spec());
    }
}
