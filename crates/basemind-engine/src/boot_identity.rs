//! Which boot of the machine this is, and which process holds a pid, so a file left by a process
//! can be told from one left by a process of the same pid before a restart.
//!
//! Each platform hands out an id per boot: Linux `boot_id`, macOS `kern.bootsessionuuid`, Windows
//! the `BootId` counter. Where none can be read the identity falls back to the time of boot, which
//! moves whenever the clock is stepped, so two readings of it are the same boot when they are within
//! `BOOT_TIME_SLACK_SECS` of each other: far less than a machine takes to restart, far more than a
//! clock correction moves it.

use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// Prefix of an identity that is a boot time in unix seconds.
const TIME_PREFIX: &str = "t:";
/// Prefix of an identity that is an opaque id.
const ID_PREFIX: &str = "id:";
/// Prefix of a host identity.
const HOST_PREFIX: &str = "host:";
/// How far apart two boot-time readings of one boot may be.
const BOOT_TIME_SLACK_SECS: u64 = 10;
/// The file under the data home holding the host identity generated where the platform gives none.
const HOST_ID_FILE: &str = "host-id";

/// The host identity, read once: a namespace inode alone does not say which machine wrote a record.
static HOST: OnceLock<Option<String>> = OnceLock::new();

/// The identity of the running boot, or `None` where the platform offers none or it cannot be read.
pub(crate) fn current() -> Option<String> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
    if let Some(id) = boot_id() {
        return Some(format!("{ID_PREFIX}{id}"));
    }
    let secs = boot_time()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{TIME_PREFIX}{secs}"))
}

/// Whether two identities name the same boot; `None` when they are of kinds that cannot be
/// compared (an id against a time).
pub(crate) fn same_boot(a: &str, b: &str) -> Option<bool> {
    let secs = |identity: &str| identity.strip_prefix(TIME_PREFIX)?.parse::<u64>().ok();
    match (secs(a), secs(b)) {
        (Some(a), Some(b)) => Some(a.abs_diff(b) <= BOOT_TIME_SLACK_SECS),
        (None, None) => Some(a == b),
        _ => None,
    }
}

/// The identity of the machine this process runs on, or `None` where none can be read or stored.
/// Namespace inodes are not host-unique: the initial pid namespace is the same inode on every
/// kernel and dynamic ones come from the same per-boot range, so a record must name its machine as
/// well as its namespace. Read from `/etc/machine-id` on Linux, the platform UUID on macOS and the
/// `MachineGuid` on Windows; elsewhere, or where those fail, a generated id is stored once under
/// the data home. Cached, so every record written and read by one process agrees.
pub fn host() -> Option<String> {
    HOST.get_or_init(platform_host_or_stored).clone()
}

/// Whether a record written on `record_host` is of another machine than `this_host`. A record that
/// names none, or a reader with no identity, cannot be told apart: it is judged by its pid
/// namespace and pid, exactly as a record of an older release was.
pub fn different_host(record_host: Option<&str>, this_host: Option<&str>) -> bool {
    record_host.zip(this_host).is_some_and(|(then, now)| then != now)
}

/// [`host`]'s first reading: the platform's id, else the one this data home generated before, else
/// a new generated id persisted there.
fn platform_host_or_stored() -> Option<String> {
    platform_host().or_else(stored_host)
}

/// The platform's machine id, prefixed so a value from one source is recognisable.
fn platform_host() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        ["/etc/machine-id", "/var/lib/dbus/machine-id"]
            .into_iter()
            .find_map(|path| {
                let id = std::fs::read_to_string(path).ok()?;
                let id = id.trim();
                (!id.is_empty()).then(|| format!("{HOST_PREFIX}{id}"))
            })
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        // `ioreg` is the supported way to read the platform UUID; it runs once per process, and a
        // missing or unparsable answer falls through to the stored id.
        let output = std::process::Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let id = text.lines().find_map(|line| {
            let (_, rest) = line.split_once("IOPlatformUUID")?;
            let (_, value) = rest.split_once('=')?;
            Some(value.trim().trim_matches('"'))
        })?;
        (!id.is_empty()).then(|| format!("{HOST_PREFIX}{id}"))
    }
    #[cfg(windows)]
    {
        win::machine_guid().map(|id| format!("{HOST_PREFIX}{id}"))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios", windows)))]
    {
        None
    }
}

/// The host id generated for this data home, created and stored on first use. An id that cannot be
/// persisted is not used: every reader must compute the same value for the record to mean anything.
fn stored_host() -> Option<String> {
    let path = crate::data_root::DataRoot::current().path().join(HOST_ID_FILE);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let id = text.trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    let id = fresh_host_id()?;
    let tmp = path.with_file_name(format!("{HOST_ID_FILE}.{}.tmp", std::process::id()));
    std::fs::create_dir_all(path.parent()?).ok()?;
    std::fs::write(&tmp, id.as_bytes()).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    Some(id)
}

/// A new opaque host id, unique enough for the two hosts that could share one data home. Drawn from
/// the clock and the pid rather than a random source so the engine keeps no extra dependency.
fn fresh_host_id() -> Option<String> {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&nanos.to_le_bytes());
    hasher.update(&std::process::id().to_le_bytes());
    let digest = hasher.finalize().to_hex();
    Some(format!("{HOST_PREFIX}{}", &digest[..32]))
}

pub(crate) fn boot_time() -> Option<SystemTime> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let secs = stat
            .lines()
            .find_map(|line| line.strip_prefix("btime "))?
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut boot = libc::timeval { tv_sec: 0, tv_usec: 0 };
        let mut len = std::mem::size_of::<libc::timeval>();
        // SAFETY: `kern.boottime` writes at most `len` bytes of a `timeval` into `boot`, and the
        // name is a NUL-terminated literal.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                std::ptr::addr_of_mut!(boot).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        let secs = u64::try_from(boot.tv_sec).ok().filter(|secs| rc == 0 && *secs > 0)?;
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }
    #[cfg(windows)]
    {
        // SAFETY: takes no arguments and reads no caller memory.
        let up = Duration::from_millis(unsafe { win::GetTickCount64() });
        SystemTime::now().checked_sub(up)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios", windows)))]
    {
        None
    }
}

/// The pid namespace this process runs in: on Linux the inode of `/proc/self/ns/pid`, which differs
/// for every namespace on the machine. `None` elsewhere, and where it cannot be read; a record that
/// names one is then judged by its pid exactly as before.
pub fn namespace() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata("/proc/self/ns/pid").ok().map(|meta| meta.ino())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Whether a record written in `record_namespace` is of another pid namespace than `this_namespace`.
/// A record that names none, or a process that has no identity to compare it with, cannot be told
/// apart from this namespace: it is judged by its pid, exactly as a record of an older release was.
pub fn different_namespace(record_namespace: Option<u64>, this_namespace: Option<u64>) -> bool {
    record_namespace
        .zip(this_namespace)
        .is_some_and(|(then, now)| then != now)
}

/// When the process holding `pid` started, as a value that is the same at every reading for one
/// process and differs for the next process given that pid in the same boot. `None` when there is
/// no such process or it cannot be read. Not comparable across platforms or with wall-clock time,
/// and on Linux repeated across boots (it counts from the boot): see [`is_recorded_process`].
pub(crate) fn process_start(pid: u32) -> Option<u64> {
    let pid = valid_pid(pid)?;
    #[cfg(target_os = "linux")]
    {
        u64::try_from(linux::start_ticks(pid)?).ok()
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let (secs, micros) = mac::start(pid)?;
        Some(secs.wrapping_mul(1_000_000).wrapping_add(micros))
    }
    #[cfg(windows)]
    {
        win::creation_time(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios", windows)))]
    {
        let _ = pid;
        None
    }
}

/// Unix seconds at which the process now running as `pid` started, by the wall clock. `None` when
/// there is no such process, it may not be inspected, or the platform gives no start time. On
/// Linux it is derived from the boot time, so it moves with every clock step: prefer
/// [`process_start`] wherever a recorded value can be compared.
pub(crate) fn process_started_unix(pid: u32) -> Option<i64> {
    let pid = valid_pid(pid)?;
    #[cfg(target_os = "linux")]
    {
        let ticks = linux::start_ticks(pid)?;
        let boot = boot_time()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
        // SAFETY: `sysconf` only reads a constant of the running system.
        let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if per_second <= 0 {
            return None;
        }
        // `c_long` is `i64` on 64-bit Linux but `i32` on 32-bit targets, where this widens.
        #[allow(clippy::useless_conversion)]
        let per_second = i64::from(per_second);
        Some(i64::try_from(boot).ok()? + ticks / per_second)
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        i64::try_from(mac::start(pid)?.0).ok()
    }
    #[cfg(windows)]
    {
        /// `FILETIME` intervals (100 ns) per second.
        const INTERVALS_PER_SECOND: u64 = 10_000_000;
        /// Seconds from the `FILETIME` epoch (1601-01-01) to the unix epoch.
        const SECONDS_FROM_1601_TO_1970: i64 = 11_644_473_600;
        let intervals = win::creation_time(pid)?;
        Some(i64::try_from(intervals / INTERVALS_PER_SECOND).ok()? - SECONDS_FROM_1601_TO_1970)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios", windows)))]
    {
        let _ = pid;
        None
    }
}

/// Whether the process now running as `pid` is the one that recorded `start` (its
/// [`process_start`]) in the boot `boot` names, `this_boot` being [`current`]. `Some(false)` when
/// two opaque boot ids differ, whatever the starts say: no process outlives its boot, and a Linux
/// start counts clock ticks from the boot, so a later boot can repeat it. `None` when it cannot be
/// told: no start recorded, or none readable now.
pub(crate) fn is_recorded_process(
    pid: u32,
    start: Option<u64>,
    boot: Option<&str>,
    this_boot: Option<&str>,
) -> Option<bool> {
    if boot
        .zip(this_boot)
        .is_some_and(|(then, now)| other_boot_by_id(then, now))
    {
        return Some(false);
    }
    let start = start?;
    Some(process_start(pid)? == start)
}

/// Whether `a` and `b` are two different opaque boot ids. Boot times are never told apart here: a
/// clock step moves them.
fn other_boot_by_id(a: &str, b: &str) -> bool {
    a.starts_with(ID_PREFIX) && b.starts_with(ID_PREFIX) && a != b
}

/// `pid` as the platform's signed pid, or `None` for one no process can have: `0` names the caller's
/// process group to `kill`, and a value past `i32::MAX` turns negative, naming a group or every
/// process.
fn valid_pid(pid: u32) -> Option<i32> {
    i32::try_from(pid).ok().filter(|pid| *pid > 0)
}

/// What runs as a pid, as far as this process may tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PidState {
    /// A process runs as the pid.
    Live,
    /// No process runs as the pid, or the one there has exited.
    Gone,
    /// Windows only: a process runs as the pid and refuses to be opened (`ERROR_ACCESS_DENIED`), so
    /// neither its exit nor its start time can be read.
    #[cfg_attr(
        not(any(windows, test)),
        allow(dead_code, reason = "only Windows refuses to open a process")
    )]
    Unopenable,
    /// The record was written in another pid namespace (see [`different_namespace`]): its pid names
    /// a process there that this one cannot see. Not alive here, and not gone: only a reader in
    /// that namespace can tell whether the process still runs.
    Foreign,
}

impl PidState {
    /// Whether the process a record names may still be running, for a caller that deletes the
    /// record when it is not: [`PidState::Unopenable`] and [`PidState::Foreign`] count as running.
    /// basemind processes of one account open each other, but one of another account sharing the
    /// data home, or one in a restricted-token or AppContainer sandbox, refuses; deleting its
    /// record would lose a live process. One of another pid namespace is invisible here, so a pid
    /// that reads gone says nothing about it. The cost is that a stale record whose pid Windows
    /// gave to such a process, or one left by a container that no longer runs, stays until a
    /// reader that can judge it removes it.
    pub fn may_be_live(self) -> bool {
        matches!(self, Self::Live | Self::Unopenable | Self::Foreign)
    }
}

/// What runs as `pid`. Unix: `kill(pid, 0)`, where `0` (signalable) and `EPERM` (exists, not ours)
/// are [`PidState::Live`] and `ESRCH` is [`PidState::Gone`]; Unix gives every process's start time
/// to anyone, so a stranger given a recorded pid is told apart by its start instead. A zombie (an
/// exited process its parent has not waited on) answers `kill` but runs nothing, so it is
/// [`PidState::Gone`] on Linux and macOS, where its state can be read. Windows: see `win::state`;
/// it has no zombies, an exited process reads its exit code. A pid no process can have (see
/// `valid_pid`) is gone. The answer is about this process's own pid namespace, so it never says
/// [`PidState::Foreign`]: a record of another namespace is judged by its holder before its pid is
/// asked (see [`different_namespace`]).
#[cfg(any(unix, windows))]
pub fn pid_state(pid: u32) -> PidState {
    let Some(pid) = valid_pid(pid) else {
        return PidState::Gone;
    };
    #[cfg(unix)]
    {
        // SAFETY: `kill` with signal 0 performs only an existence/permission check and sends no
        // signal; `pid` is positive, so it names one process, never a group.
        let rc = unsafe { libc::kill(pid, 0) };
        let exists = rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if exists && !is_zombie(pid) {
            PidState::Live
        } else {
            PidState::Gone
        }
    }
    #[cfg(windows)]
    {
        win::state(pid.unsigned_abs())
    }
}

/// Whether the process a basemind record names is running, for a caller whose wrong "no" costs a
/// delay or a retry, not a record. Every pid asked about here comes from a record basemind wrote
/// (a daemon or lock record, a scan breadcrumb, a hosting marker, a parked directory's name), and
/// basemind's processes of one account can open each other, so a process that refuses to be
/// opened is taken for not the one recorded: `PidState::Unopenable` is not live. Without this a
/// stale record whose pid Windows gave to a SYSTEM or another user's process would read live for
/// as long as that process ran. A caller that deletes the record asks `PidState::may_be_live`.
#[cfg(any(unix, windows))]
pub fn pid_is_live(pid: u32) -> bool {
    pid_state(pid) == PidState::Live
}

/// [`PidState`] from what Windows answered: `opened` is the exit code `GetExitCodeProcess` read
/// (`None` when it failed) of a process `OpenProcess` opened, or the error `OpenProcess` failed with.
#[cfg(any(windows, test))]
pub(crate) fn windows_state(opened: Result<Option<u32>, Option<i32>>) -> PidState {
    const ERROR_ACCESS_DENIED: i32 = 5;
    /// The exit code `GetExitCodeProcess` reports for a process that has not exited.
    const STILL_ACTIVE: u32 = 259;
    match opened {
        Ok(Some(STILL_ACTIVE) | None) => PidState::Live,
        Ok(Some(_)) => PidState::Gone,
        Err(Some(ERROR_ACCESS_DENIED)) => PidState::Unopenable,
        Err(_) => PidState::Gone,
    }
}

/// Whether `pid` is a zombie. `false` where its state cannot be read, which keeps the `kill`
/// answer.
#[cfg(unix)]
fn is_zombie(pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .is_some_and(|stat| linux::is_zombie_in(&stat))
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        mac::is_zombie(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "ios")))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "linux")]
mod linux {
    /// Whether a `stat` line's state, field 3 (the first after the command), is `Z`.
    pub(super) fn is_zombie_in(stat: &str) -> bool {
        stat.rsplit_once(')')
            .and_then(|(_, after_command)| after_command.split_ascii_whitespace().next())
            == Some("Z")
    }

    /// Field 22 of `/proc/<pid>/stat`, `starttime`: clock ticks from the boot to the start.
    pub(super) fn start_ticks(pid: i32) -> Option<i64> {
        start_ticks_in(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    /// [`start_ticks`] of a `stat` line. The command in field 2 may hold spaces and parentheses, so
    /// the fields are counted from its closing one.
    pub(super) fn start_ticks_in(stat: &str) -> Option<i64> {
        const FIELDS_AFTER_COMMAND_BEFORE_START: usize = 19;
        let (_, after_command) = stat.rsplit_once(')')?;
        after_command
            .split_ascii_whitespace()
            .nth(FIELDS_AFTER_COMMAND_BEFORE_START)?
            .parse()
            .ok()
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod mac {
    /// Whether `pid`, which `kill` found, is a zombie. `proc_pidinfo` refuses a zombie with
    /// `ESRCH` (measured on macOS 26), while it refuses a live process of another user with
    /// `EPERM`; an answer with `pbi_status` `SZOMB` is taken as one too.
    pub(super) fn is_zombie(pid: i32) -> bool {
        match bsd_info_or_errno(pid) {
            Ok(info) => info.pbi_status == libc::SZOMB,
            Err(errno) => errno == Some(libc::ESRCH),
        }
    }

    fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
        bsd_info_or_errno(pid).ok()
    }

    fn bsd_info_or_errno(pid: i32) -> Result<libc::proc_bsdinfo, Option<i32>> {
        // SAFETY: `proc_bsdinfo` is plain old data, so all zeroes is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).map_err(|_| None)?;
        // SAFETY: `info` is a live `proc_bsdinfo` and `size` its size, which is all
        // `PROC_PIDTBSDINFO` writes into it.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                std::ptr::addr_of_mut!(info).cast(),
                size,
            )
        };
        if written == size {
            Ok(info)
        } else {
            Err(std::io::Error::last_os_error().raw_os_error())
        }
    }

    /// The start of the process `pid`: unix seconds and the microseconds past them.
    pub(super) fn start(pid: i32) -> Option<(u64, u64)> {
        bsd_info(pid).map(|info| (info.pbi_start_tvsec, info.pbi_start_tvusec))
    }
}

/// The platform's per-boot id, without its prefix.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
fn boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_string())
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut buf = [0_u8; 64];
        let mut len = buf.len();
        // SAFETY: `kern.bootsessionuuid` writes at most `len` bytes into `buf`, and the name is a
        // NUL-terminated literal.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        let bytes = buf.get(..len)?;
        let id = std::str::from_utf8(bytes).ok()?.trim_end_matches('\0').trim();
        (!id.is_empty()).then(|| id.to_string())
    }
    #[cfg(windows)]
    {
        /// `HKEY_LOCAL_MACHINE`.
        const HKLM: isize = 0x8000_0002_u32 as i32 as isize;
        /// `RRF_RT_REG_DWORD`: accept only a `REG_DWORD`.
        const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
        let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management\PrefetchParameters");
        let value = wide("BootId");
        let mut id: u32 = 0;
        let mut size = u32::try_from(std::mem::size_of::<u32>()).ok()?;
        // SAFETY: both names are NUL-terminated UTF-16 buffers that outlive the call, and with
        // `RRF_RT_REG_DWORD` the call writes at most `size` (4) bytes into `id`.
        let status = unsafe {
            win::RegGetValueW(
                HKLM,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(id).cast(),
                &mut size,
            )
        };
        (status == 0).then(|| id.to_string())
    }
}

#[cfg(windows)]
mod win {
    /// `OpenProcess` access mask: query basic info only.
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    /// Win32 `FILETIME`: 100 ns intervals since 1601, split in two halves.
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    /// An open process handle, closed on drop.
    pub(super) struct Process(isize);

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a handle `OpenProcess` returned and nothing else closes.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// A handle to the live process `pid`, or `None` when there is none or it may not be queried.
    pub(super) fn open_process(pid: u32) -> Option<Process> {
        // SAFETY: `OpenProcess` takes only values and reads no caller memory.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        (handle != 0).then_some(Process(handle))
    }

    /// What runs as `pid`. One `OpenProcess` refuses with `ERROR_ACCESS_DENIED` exists and is not
    /// ours (the `EPERM` of `kill`): [`super::PidState::Unopenable`]. One it opens is live until it
    /// exits, not merely while it can be opened, because a handle anyone still holds keeps an
    /// exited process openable. Two cases read live although the process may have exited: one
    /// that exited with code 259, the code `GetExitCodeProcess` reserves for a running process,
    /// while a handle to it is open anywhere; and one whose exit code cannot be read.
    pub(super) fn state(pid: u32) -> super::PidState {
        let Some(process) = open_process(pid) else {
            return super::windows_state(Err(std::io::Error::last_os_error().raw_os_error()));
        };
        let mut code = 0;
        // SAFETY: `process` holds an open handle, and `GetExitCodeProcess` writes the `u32` it is
        // given, which lives until it returns.
        let read = unsafe { GetExitCodeProcess(process.0, &raw mut code) };
        super::windows_state(Ok((read != 0).then_some(code)))
    }

    /// When the process `pid` was created, in `FILETIME` intervals.
    pub(super) fn creation_time(pid: i32) -> Option<u64> {
        let process = open_process(pid.unsigned_abs())?;
        let mut created = FileTime::default();
        let mut exited = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: `process` holds an open handle, and `GetProcessTimes` writes one `FILETIME` into
        // each of the four out-pointers, which outlive the call.
        let ok = unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) };
        (ok != 0).then(|| (u64::from(created.high) << 32) | u64::from(created.low))
    }

    /// The machine's `MachineGuid`, the Windows equivalent of `/etc/machine-id`.
    pub(super) fn machine_guid() -> Option<String> {
        /// `HKEY_LOCAL_MACHINE`.
        const HKLM: isize = 0x8000_0002_u32 as i32 as isize;
        /// `RRF_RT_REG_SZ`: accept only a `REG_SZ`.
        const RRF_RT_REG_SZ: u32 = 0x0000_0002;
        let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let key = wide(r"SOFTWARE\Microsoft\Cryptography");
        let value = wide("MachineGuid");
        let mut buf = [0_u16; 128];
        let mut size = u32::try_from(std::mem::size_of_val(&buf)).ok()?;
        // SAFETY: both names are NUL-terminated UTF-16 buffers that outlive the call, and with
        // `RRF_RT_REG_SZ` the call writes at most `size` bytes into `buf`.
        let status = unsafe {
            RegGetValueW(
                HKLM,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return None;
        }
        let chars = (size as usize / 2).min(buf.len());
        let text = String::from_utf16_lossy(&buf[..chars]);
        let text = text.trim_end_matches('\0').trim();
        (!text.is_empty()).then(|| text.to_string())
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        /// Milliseconds since the system started.
        pub(super) fn GetTickCount64() -> u64;
        /// Returns a process handle (0 on failure).
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        /// Nonzero on success.
        fn GetProcessTimes(
            handle: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        /// `STILL_ACTIVE` until the process exits (0 on failure).
        fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        /// Returns `ERROR_SUCCESS` (0) on success.
        pub(super) fn RegGetValueW(
            key: isize,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut core::ffi::c_void,
            size: *mut u32,
        ) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pid no process has, and that every platform's pid type can carry.
    const UNUSED_PID: u32 = 0x7FFF_FFFE;

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn the_running_boot_has_an_identity_that_does_not_change() {
        let first = current().expect("this platform names its boot");
        let second = current().expect("still");
        // Windows keeps its boot id in the registry, where a server edition may not have it; the
        // identity is then the boot time. Elsewhere the id is always there. ~keep
        let id_expected = !cfg!(windows) || boot_id().is_some();
        if id_expected {
            assert!(
                first.starts_with(ID_PREFIX),
                "{first} is a per-boot id, not a time the clock moves"
            );
        } else {
            assert!(first.starts_with(TIME_PREFIX), "{first} falls back to the boot time");
        }
        assert_eq!(
            same_boot(&first, &second),
            Some(true),
            "{first} and {second} are one boot"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn a_process_start_is_stable_and_absent_for_a_pid_no_process_has() {
        let own = process_start(std::process::id()).expect("this process has a start");
        assert_eq!(process_start(std::process::id()), Some(own), "stable across readings");
        assert_eq!(process_start(UNUSED_PID), None, "no process has that pid");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_process_start_names_one_process() {
        let own = process_start(std::process::id()).expect("this process has a start");
        // Start times tick at 10 ms on Linux: a child spawned in the test process's first tick (each
        // test is its own process under nextest) would read as the same start.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn");
        let other = process_start(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(other.is_some_and(|other| other != own), "{other:?} vs {own}");
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn this_process_started_before_now_and_not_long_ago() {
        const A_DAY: i64 = 24 * 3600;
        let now = i64::try_from(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("a clock after 1970")
                .as_secs(),
        )
        .expect("seconds fit");
        let started = process_started_unix(std::process::id()).expect("this process has a start time");
        assert!(started <= now && started > now - A_DAY, "{started} against {now}");
        assert_eq!(process_started_unix(UNUSED_PID), None);
    }

    /// `kill(0, 0)` reaches the caller's process group and `kill(-1, 0)` every process it may
    /// signal: either reads as live, and a marker or record named by such a pid would never go.
    #[cfg(any(unix, windows))]
    #[test]
    fn a_pid_no_process_can_have_is_never_live() {
        assert!(pid_is_live(std::process::id()), "our own pid is live");
        assert!(!pid_is_live(UNUSED_PID), "an absent pid is not live");
        assert!(!pid_is_live(0), "pid 0 is the caller's process group");
        assert!(!pid_is_live(u32::MAX), "-1 is every process");
        assert!(!pid_is_live(u32::MAX - 11), "a negative pid is a process group");
        assert!(!pid_is_live(0x8000_0000), "past i32::MAX");
    }

    /// A child that exited and was never waited on is a zombie: `kill(pid, 0)` still succeeds on
    /// it, but nothing runs. Reading it as live made a takeover wait out its whole exit window and
    /// `force_terminate` report a daemon that had exited as surviving.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_zombie_child_is_gone() {
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let pid = child.id();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while pid_state(pid) == PidState::Live && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let state = pid_state(pid);
        let _ = child.wait();
        assert_eq!(state, PidState::Gone, "an exited, unreaped child runs nothing");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_stat_line_in_state_z_is_a_zombie() {
        assert!(linux::is_zombie_in("42 (a (b) c) Z 1 42 42 0 -1"));
        assert!(
            !linux::is_zombie_in("42 (Z) S 1 42 42 0 -1"),
            "the command is not the state"
        );
        assert!(!linux::is_zombie_in("garbage"));
    }

    /// Windows tells a pid's state by whether `OpenProcess` opens it and, once open, by its exit
    /// code. A process that refuses to be opened exists, and is read as not the one a record names
    /// ([`pid_is_live`]) but as possibly it by a caller that would delete the record.
    #[test]
    fn windows_answers_map_to_a_pid_state() {
        const STILL_ACTIVE: u32 = 259;
        assert_eq!(windows_state(Ok(Some(STILL_ACTIVE))), PidState::Live);
        assert_eq!(
            windows_state(Ok(None)),
            PidState::Live,
            "an unreadable exit code reads live"
        );
        assert_eq!(windows_state(Ok(Some(0))), PidState::Gone, "exited");
        assert_eq!(windows_state(Err(Some(5))), PidState::Unopenable, "ERROR_ACCESS_DENIED");
        assert_eq!(
            windows_state(Err(Some(87))),
            PidState::Gone,
            "ERROR_INVALID_PARAMETER: no such pid"
        );
        assert_eq!(windows_state(Err(None)), PidState::Gone);
    }

    /// A record of another pid namespace names a process this one cannot see: it is not gone, and
    /// only a reader in that namespace can say otherwise. An older record names no namespace and is
    /// judged by its pid exactly as before.
    #[test]
    fn a_foreign_record_may_be_live_and_an_absent_identity_is_not_foreign() {
        assert!(PidState::Foreign.may_be_live(), "a foreign holder may still run");
        assert!(!PidState::Gone.may_be_live());

        assert!(different_namespace(Some(1), Some(2)));
        assert!(!different_namespace(Some(1), Some(1)));
        assert!(
            !different_namespace(None, Some(2)),
            "a record without an identity is judged by its pid, as an older release's was"
        );
        assert!(
            !different_namespace(Some(2), None),
            "a platform with no identity cannot tell one namespace from another"
        );
    }

    /// Only a process that is surely gone loses its record: one that refuses to be opened may be a
    /// basemind of another account or sandbox sharing the data home.
    #[test]
    fn only_a_gone_process_may_lose_its_record() {
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: i32 = 5;
        assert!(windows_state(Ok(Some(STILL_ACTIVE))).may_be_live());
        assert!(windows_state(Err(Some(ERROR_ACCESS_DENIED))).may_be_live());
        assert!(!windows_state(Ok(Some(0))).may_be_live(), "exited");
        assert!(!windows_state(Err(Some(87))).may_be_live(), "no such pid");
    }

    /// A Linux start counts ticks from the boot, so a process of a later boot can carry the start
    /// a record holds. Two boot ids that differ settle it; boot times, which a clock step moves,
    /// do not.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn a_recorded_process_is_the_one_running_only_within_its_boot() {
        let pid = std::process::id();
        let own = process_start(pid);
        assert_eq!(is_recorded_process(pid, own, Some("id:a"), Some("id:a")), Some(true));
        assert_eq!(
            is_recorded_process(pid, own, Some("id:earlier"), Some("id:this")),
            Some(false),
            "a start of an earlier boot is not this process"
        );
        assert_eq!(
            is_recorded_process(pid, own, Some("t:1000"), Some("t:5000")),
            Some(true),
            "a boot time that moved is not a restart"
        );
        assert_eq!(
            is_recorded_process(pid, own.map(|start| start + 1), None, None),
            Some(false)
        );
        assert_eq!(is_recorded_process(pid, None, None, Some("id:a")), None);
        assert_eq!(is_recorded_process(UNUSED_PID, own, None, None), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_start_field_is_found_behind_a_command_with_spaces_and_parentheses() {
        let stat = "4242 (a (odd) name) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20 21";
        assert_eq!(linux::start_ticks_in(stat), Some(987_654));
        assert_eq!(linux::start_ticks_in("4242 (short) S 1 2"), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn the_boot_began_before_now() {
        let began = boot_time().expect("this platform dates its boot");
        assert!(began < SystemTime::now());
    }

    #[test]
    fn boot_times_a_clock_correction_apart_are_one_boot_and_a_restart_apart_are_two() {
        assert_eq!(same_boot("t:1000", "t:1000"), Some(true));
        assert_eq!(
            same_boot("t:1000", "t:1010"),
            Some(true),
            "a clock correction moves the boot time"
        );
        assert_eq!(same_boot("t:1010", "t:1000"), Some(true));
        assert_eq!(
            same_boot("t:1000", "t:1011"),
            Some(false),
            "a restart takes longer than the slack"
        );
    }

    #[test]
    fn opaque_ids_are_one_boot_only_when_equal_and_never_compared_with_a_time() {
        assert_eq!(same_boot("id:aa", "id:aa"), Some(true));
        assert_eq!(same_boot("id:aa", "id:ab"), Some(false));
        assert_eq!(same_boot("id:1000", "t:1000"), None);
    }

    /// A pid namespace inode is not unique across hosts, so every record also names its machine.
    /// A record of an older release names none and is judged by its namespace and pid, as before.
    #[test]
    fn a_record_of_another_host_is_foreign_and_one_without_a_host_is_not() {
        assert!(different_host(Some("host:a"), Some("host:b")));
        assert!(!different_host(Some("host:a"), Some("host:a")));
        assert!(
            !different_host(None, Some("host:b")),
            "an older record names no host and is judged as before"
        );
        assert!(
            !different_host(Some("host:a"), None),
            "a reader with no identity cannot tell one host from another"
        );
    }

    /// One process must compute one host identity, or records it writes would not name it.
    #[test]
    fn the_running_host_has_an_identity_that_does_not_change() {
        let first = host();
        assert_eq!(first, host(), "{first:?} is stable across readings");
        assert!(first.as_ref().is_none_or(|id| id.starts_with(HOST_PREFIX)), "{first:?}");
    }
}

#[cfg(test)]
#[path = "boot_identity_fuzz_tests.rs"]
mod fuzz_tests;
