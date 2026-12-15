//! The supervisor's failure handling against the real fault component (#852).
//!
//! The published suites drive an in-process fake (`fake.rs`); this module spawns
//! `basemind-component-fault` and drives it through the real [`Supervisor`], so a crash, a hang, a
//! leak and a sibling component are exercised over a real pipe, a real process and the OS's own
//! resident-set reading. The conformance suite proves each fault is *visible* to a client; these
//! tests prove the host does what it promises when it sees one.
//!
//! Every test is `#[ignore]`d: it needs the binary the conformance crate builds, named by
//! `BASEMIND_COMPONENT_FAULT_BIN`, and CI sets it. Running `--ignored` with the variable unset
//! fails with the command that builds it, because a test that quietly spawned nothing would be the
//! vacuous pass these tests exist to prevent.
//!
//! What the opener models: a real install is one verified executable spawned by alef with a cleared
//! environment, so the fault is per *spawn*, not per component. [`FaultOpener`] is a
//! [`HelperOpener`] that starts a fresh [`Session`] for each spawn with the fault the plan names,
//! which is what lets a crash be observed once and then let a healthy child serve the rest of the
//! batch.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ahash::AHashMap;
use basemind_component_conformance::{CaseError, Identity, Launcher, Session};
use basemind_component_protocol::Describe;
use basemind_component_protocol::FileOutcome;
use basemind_component_protocol::sidecar::{METHOD_CALL, pack_call};

use super::supervisor::{BatchInput, SupervisorOptions};
use super::{HelperOpener, HostError, Limits, OpenRequest, Sidecar, Supervisor};
use crate::components::Installed;

/// The variable naming the fault binary the conformance crate builds.
const BIN_ENV: &str = "BASEMIND_COMPONENT_FAULT_BIN";

/// The variable the fault binary reads to select its behaviour.
const FAULT_ENV: &str = "BASEMIND_COMPONENT_FAULT";

/// The variable that overrides the component id the fault binary describes itself as, so two of
/// them can run in one supervisor under two installed identities.
const ID_ENV: &str = "BASEMIND_COMPONENT_FAULT_ID";

/// The component id the single-component tests install.
const COMPONENT: &str = "fault";

/// The version the fault binary describes itself with. It is the conformance crate's
/// `CARGO_PKG_VERSION`, and that crate is `publish = false` at `0.0.0` like every in-tree
/// component; a mismatch is refused by the supervisor's identity rule and fails the test loudly.
const FAULT_VERSION: &str = "0.0.0";

/// Whether the host's resident-set probe can read a child on this platform. The leak arm needs it
/// and skips itself where it cannot be measured, rather than passing as though it had been.
const RSS_READABLE: bool = cfg!(any(target_os = "macos", target_os = "linux"));

/// The ignored tests spawn real children, and the memory probe sums every child started from the
/// binary's directory: two of them reading it at once would read each other's helper. They run one
/// at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// The one-at-a-time guard the ignored tests hold for their whole body.
fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The fault binary, or a failure naming how to build it.
fn fault_binary() -> PathBuf {
    let value = std::env::var(BIN_ENV).unwrap_or_else(|_| {
        panic!(
            "{BIN_ENV} is not set, so the real fault component was never spawned. Build it with \
             `cargo build -p basemind-component-conformance` and run the ignored tests with \
             `{BIN_ENV}=target/debug/basemind-component-fault cargo test -p basemind --lib \
             components::host -- --ignored`."
        )
    });
    let path = PathBuf::from(value);
    path.canonicalize()
        .unwrap_or_else(|error| panic!("{BIN_ENV} names {path:?}, which cannot be resolved: {error}"))
}

/// One spawn of the fault binary, as the opener served it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spawn {
    component: String,
    fault: &'static str,
    pid: u32,
}

/// A [`HelperOpener`] that starts the fault binary: one process per spawn, each with the fault its
/// component's plan names for that generation.
struct FaultOpener {
    binary: PathBuf,
    /// The directory the memory probe matches a child's executable against: the binary's own, which
    /// is where a real install would put the verified executable of this component.
    object_dir: PathBuf,
    /// Per component, the fault each spawn runs; the last entry repeats, and an absent entry is
    /// `ok`.
    plan: AHashMap<String, Vec<&'static str>>,
    /// The supervisor's call deadline. The transport's own read deadline is twice it, so the
    /// supervisor's is the one that fires and the transport's is only the backstop for a platform
    /// where `stop` cannot signal the child.
    timeout: Duration,
    spawns: Mutex<Vec<Spawn>>,
}

impl FaultOpener {
    /// An opener for `binary` whose spawns carry the supervisor's `timeout`.
    fn new(binary: &Path, timeout: Duration) -> Self {
        let binary = binary
            .canonicalize()
            .unwrap_or_else(|error| panic!("the fault binary {binary:?} cannot be resolved: {error}"));
        let object_dir = binary
            .parent()
            .expect("the fault binary has a parent directory")
            .to_path_buf();
        Self {
            binary,
            object_dir,
            plan: AHashMap::new(),
            timeout,
            spawns: Mutex::new(Vec::new()),
        }
    }

    /// Give `component` a fault per spawn, the last repeating.
    fn plan(mut self, component: &str, faults: &[&'static str]) -> Self {
        self.plan.insert(component.to_owned(), faults.to_vec());
        self
    }

    /// Every spawn served so far, in order.
    fn spawns(&self) -> Vec<Spawn> {
        self.spawns.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// How many children `component` has been given.
    fn spawned(&self, component: &str) -> usize {
        self.spawns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|spawn| spawn.component == component)
            .count()
    }

    /// The process id of `component`'s latest child.
    fn last_pid(&self, component: &str) -> Option<u32> {
        self.spawns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|spawn| spawn.component == component)
            .map(|spawn| spawn.pid)
    }

    /// The fault the next child of `component` runs.
    fn fault_for(&self, component: &str) -> &'static str {
        let index = self.spawned(component);
        let plan = self.plan.get(component).map_or(&[][..], Vec::as_slice);
        plan.get(index.min(plan.len().saturating_sub(1)))
            .copied()
            .unwrap_or("ok")
    }
}

impl HelperOpener for FaultOpener {
    fn open(&self, request: &OpenRequest<'_>) -> Result<Box<dyn Sidecar>, HostError> {
        let fault = self.fault_for(request.component);
        let launcher = Launcher::new(self.binary.clone(), Identity::new(request.component, FAULT_VERSION))
            .deadline(self.timeout.saturating_mul(2))
            .env(FAULT_ENV, fault)
            .env(ID_ENV, request.component);
        // Alef's own opener spawns and runs its describe handshake before the supervisor sees a
        // sidecar; the session's handshake is the same step, so a child that will not start fails
        // here and spends a restart like a real one.
        let mut session = launcher
            .start()
            .map_err(|error| transport(request.component, error, self.timeout))?;
        session
            .handshake()
            .map_err(|error| transport(request.component, error, self.timeout))?;
        let spawn = Spawn {
            component: request.component.to_owned(),
            fault,
            pid: session.pid(),
        };
        let generation = u32::try_from(self.spawned(request.component)).unwrap_or(u32::MAX);
        self.spawns.lock().unwrap_or_else(PoisonError::into_inner).push(spawn);
        Ok(Box::new(FaultSidecar {
            component: request.component.to_owned(),
            object_dir: self.object_dir.clone(),
            timeout: self.timeout,
            generation,
            #[cfg(unix)]
            pid: AtomicU32::new(session.pid()),
            next_id: AtomicU64::new(1),
            session: Mutex::new(Some(session)),
        }))
    }
}

/// One spawned fault child, adapted to the supervisor's [`Sidecar`].
///
/// A real sidecar answers from a connection alef keeps; this one answers from the conformance
/// session, and maps the session's own vocabulary onto the supervisor's: a read past the deadline
/// is [`HostError::Timeout`], everything else that ended the connection is a
/// [`HostError::Transport`] crash the next call respawns from.
struct FaultSidecar {
    component: String,
    object_dir: PathBuf,
    /// The supervisor's deadline, so a timeout names the bound the caller set.
    timeout: Duration,
    /// How many of this component's children came before this one.
    generation: u32,
    /// Read without the session lock, so `stop` can signal a child whose call is still blocked.
    #[cfg(unix)]
    pid: AtomicU32,
    next_id: AtomicU64,
    session: Mutex<Option<Session>>,
}

impl FaultSidecar {
    /// Run one request on the session, or explain why there is no child to run it on.
    fn with_session<T>(&self, call: impl FnOnce(&mut Session, u64) -> Result<T, CaseError>) -> Result<T, HostError> {
        let mut guard = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(session) = guard.as_mut() else {
            return Err(HostError::Transport {
                component: self.component.clone(),
                detail: "the fault child is stopped".to_owned(),
            });
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        call(session, id).map_err(|error| transport(&self.component, error, self.timeout))
    }

    /// Kill the child without waiting for the session lock, then reap it if the lock is free.
    fn kill(&self) {
        #[cfg(unix)]
        self.signal();
        if let Ok(mut session) = self.session.try_lock() {
            session.take();
        }
    }

    /// `SIGKILL` the child by pid. A child that already exited is `ESRCH`, which the discarded
    /// result covers.
    #[cfg(unix)]
    fn signal(&self) {
        let pid = self.pid.load(Ordering::Acquire);
        // SAFETY: `kill` only reads the pid and the signal number; a child that already exited is
        // ESRCH, which the ignored result already covers.
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

impl Sidecar for FaultSidecar {
    fn describe(&self) -> Result<Describe, HostError> {
        self.with_session(|session, id| session.describe_call(id))
    }

    fn invoke(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, HostError> {
        let payload = pack_call(header, body).map_err(|error| HostError::Refused(error.to_string()))?;
        self.with_session(|session, id| {
            session.send_call(id, METHOD_CALL, &payload)?;
            session.answer_for(id)?.ok()
        })
    }

    fn restart_count(&self) -> u32 {
        self.generation
    }

    fn rss_mb(&self) -> Option<u64> {
        super::rss::resident_mb(&self.object_dir)
    }

    fn stop(&self) {
        self.kill();
    }
}

impl Drop for FaultSidecar {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.signal();
        // The last owner reaps without the lock: a worker thread that never returned would hold the
        // guard, and a drop that waited for it would hang the host on the way out. `get_mut` is
        // safe because no other `Arc` to this sidecar exists once `drop` runs.
        if let Some(session) = self.session.get_mut().unwrap_or_else(PoisonError::into_inner).take() {
            drop(session);
        }
    }
}

/// Map the session's failure onto the supervisor's vocabulary. A read past its deadline is a
/// timeout; everything else that ended the connection is a transport failure the next call
/// respawns from.
fn transport(component: &str, error: CaseError, timeout: Duration) -> HostError {
    match error {
        CaseError::Timeout { .. } => HostError::Timeout {
            component: component.to_owned(),
            timeout,
        },
        error => HostError::Transport {
            component: component.to_owned(),
            detail: error.to_string(),
        },
    }
}

/// A supervisor over `opener` with `limits`, where every component in `components` is installed at
/// the fault binary's identity.
fn supervisor(opener: &Arc<FaultOpener>, limits: Limits, components: &[&str]) -> Arc<Supervisor> {
    let installed: Vec<Installed> = components
        .iter()
        .map(|component| Installed {
            component: (*component).to_owned(),
            version: FAULT_VERSION.to_owned(),
            root: opener.object_dir.clone(),
            path: opener.object_dir.clone(),
            digest: "ab".repeat(32),
            from_store: false,
        })
        .collect();
    let mut options = SupervisorOptions::new("/fault-repo");
    options.limits = limits;
    let concrete: Arc<FaultOpener> = Arc::clone(opener);
    let opener: Arc<dyn HelperOpener> = concrete;
    Supervisor::for_test(options, opener, installed)
}

fn input<'a>(path: &str, source: &'a [u8]) -> BatchInput<'a> {
    BatchInput {
        path: path.to_owned(),
        language: "python",
        source,
    }
}

/// The degraded reason a file failed with, or `None` when the component answered it.
fn failure(item: &FileOutcome) -> Option<&str> {
    match item {
        FileOutcome::Failed(reason) => Some(reason.as_str()),
        _ => None,
    }
}

/// Whether the component answered the file at all. The fault binary declines every file (it has no
/// resolver), which is an answer, not a failure.
fn answered(item: &FileOutcome, path: &str) -> bool {
    matches!(item, FileOutcome::Declined(reason) if reason.contains(path))
}

/// Whether `pid` has exited and been reaped. A platform with no signal to send cannot ask, and the
/// test says so rather than asserting on a guess.
#[cfg(unix)]
fn reaped(pid: u32) -> bool {
    // SAFETY: `kill` with signal 0 only checks that the pid exists; it sends nothing.
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) };
    alive != 0
}

#[cfg(not(unix))]
fn reaped(pid: u32) -> bool {
    eprintln!("skipped the reap check for pid {pid}: this platform cannot signal another process");
    true
}

/// Wait for `pid` to be gone, which the supervisor's kill and the sidecar's drop do between them.
fn wait_reaped(pid: u32, deadline: Duration) -> bool {
    let until = Instant::now() + deadline;
    loop {
        if reaped(pid) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The crash that #848 promises not to spread: the call in flight dies, its one retry dies, and the
/// fresh child spawned after the retry serves the remaining files.
///
/// The fault binary exits on *every* call, so the plan gives the first two children `crash` and the
/// child after them the healthy default: the retry is proven to have happened (it was a child of its
/// own, and it died), and the third and fourth calls prove one fresh child answered both files.
#[test]
#[ignore = "spawns the real fault binary; set BASEMIND_COMPONENT_FAULT_BIN"]
fn a_crash_over_the_real_pipe_fails_only_the_member_in_flight() {
    let _serial = serial();
    let opener =
        Arc::new(FaultOpener::new(&fault_binary(), Duration::from_secs(10)).plan(COMPONENT, &["crash", "crash", "ok"]));
    let supervisor = supervisor(
        &opener,
        Limits {
            max_batch_files: 1,
            max_in_flight: 1,
            restart_budget: 2,
            ..Limits::default()
        },
        &[COMPONENT],
    );

    let files = [input("a.py", b"a"), input("b.py", b"b"), input("c.py", b"c")];
    let reply = supervisor.resolve(COMPONENT, "ty", &files);

    assert_eq!(reply.items.len(), 3, "one outcome per file");
    assert_eq!(
        failure(&reply.items[0]),
        Some("error"),
        "the crashed member is the only failure: {:?}",
        reply.items
    );
    assert!(
        answered(&reply.items[1], "b.py"),
        "the scan continues: {:?}",
        reply.items
    );
    assert!(
        answered(&reply.items[2], "c.py"),
        "the scan continues: {:?}",
        reply.items
    );

    let spawns = opener.spawns();
    assert_eq!(
        spawns.iter().map(|spawn| spawn.fault).collect::<Vec<_>>(),
        ["crash", "crash", "ok"],
        "the crashed call and its one retry, then the fresh child that serves the rest"
    );
    assert_eq!(
        spawns.len(),
        3,
        "one fresh child answers both remaining files, within the restart budget"
    );
}

/// A hang is killed at its deadline: the call answers a timeout inside a bounded wall time, and the
/// child the supervisor killed is really gone.
#[test]
#[ignore = "spawns the real fault binary; set BASEMIND_COMPONENT_FAULT_BIN"]
fn a_hang_is_killed_at_its_deadline() {
    let _serial = serial();
    let timeout = Duration::from_millis(750);
    let opener = Arc::new(FaultOpener::new(&fault_binary(), timeout).plan(COMPONENT, &["hang"]));
    let supervisor = supervisor(
        &opener,
        Limits {
            request_timeout: timeout,
            max_in_flight: 1,
            ..Limits::default()
        },
        &[COMPONENT],
    );

    let started = Instant::now();
    let reply = supervisor.resolve(COMPONENT, "ty", &[input("a.py", b"a")]);
    let elapsed = started.elapsed();

    assert_eq!(
        failure(&reply.items[0]),
        Some("timeout"),
        "a child that let the deadline pass degrades with a timeout: {:?}",
        reply.items
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "the deadline bounds the call, not the child's ten-minute sleep: {elapsed:?}"
    );
    let pid = opener.last_pid(COMPONENT).expect("the hung child was spawned");
    assert!(
        wait_reaped(pid, Duration::from_secs(10)),
        "the hung child must be killed and reaped, not left running"
    );
}

/// A leak is killed at its ceiling: the call that allocates answers, the next call's watchdog
/// reading is over the ceiling, and the batch degrades with the memory reason.
#[test]
#[ignore = "spawns the real fault binary; set BASEMIND_COMPONENT_FAULT_BIN"]
fn a_leak_is_killed_at_its_ceiling() {
    let _serial = serial();
    if !RSS_READABLE {
        eprintln!(
            "skipped: this platform cannot read another process's resident set, so the supervisor's \
             memory watchdog cannot be driven"
        );
        return;
    }
    let opener = Arc::new(FaultOpener::new(&fault_binary(), Duration::from_secs(10)).plan(COMPONENT, &["leak"]));
    let supervisor = supervisor(
        &opener,
        Limits {
            max_batch_files: 1,
            max_in_flight: 1,
            // Well under the 256 MiB the fault keeps, and well over a freshly started binary's own
            // resident set, so the first call measures comfortably and the second is over.
            memory_mb: Some(64),
            ..Limits::default()
        },
        &[COMPONENT],
    );

    let files = [input("a.py", b"a"), input("b.py", b"b")];
    let reply = supervisor.resolve(COMPONENT, "ty", &files);

    assert!(
        answered(&reply.items[0], "a.py"),
        "the call that allocated still answers: {:?}",
        reply.items
    );
    assert_eq!(
        failure(&reply.items[1]),
        Some("memory"),
        "the watchdog kills the child before the next call: {:?}",
        reply.items
    );
    let pid = opener.last_pid(COMPONENT).expect("the leaking child was spawned");
    assert!(
        wait_reaped(pid, Duration::from_secs(10)),
        "the over-budget child must be killed and reaped"
    );
}

/// A sibling component keeps serving through another component's restart: the healthy child is not
/// restarted, and it answers again after the faulting component has respawned and degraded.
#[test]
#[ignore = "spawns the real fault binary; set BASEMIND_COMPONENT_FAULT_BIN"]
fn a_sibling_component_keeps_serving() {
    const PEER: &str = "fault-peer";
    let _serial = serial();
    let opener = Arc::new(
        FaultOpener::new(&fault_binary(), Duration::from_secs(10))
            .plan(COMPONENT, &["crash"])
            .plan(PEER, &["ok"]),
    );
    let supervisor = supervisor(
        &opener,
        Limits {
            max_in_flight: 1,
            restart_budget: 2,
            ..Limits::default()
        },
        &[COMPONENT, PEER],
    );

    let files = [input("a.py", b"a")];
    let before = supervisor.resolve(PEER, "ty", &files);
    assert!(answered(&before.items[0], "a.py"), "{:?}", before.items);
    let peer_pid = opener.last_pid(PEER).expect("the sibling was spawned");
    assert_eq!(opener.spawned(PEER), 1);

    // The faulting component crashes and its one retry crashes, so it respawns inside its budget.
    let crashed = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(failure(&crashed.items[0]), Some("error"), "{:?}", crashed.items);
    assert_eq!(
        opener.spawned(COMPONENT),
        2,
        "the crashed child and the child its retry spawned"
    );

    let after = supervisor.resolve(PEER, "ty", &files);
    assert!(answered(&after.items[0], "a.py"), "{:?}", after.items);
    assert_eq!(
        opener.spawned(PEER),
        1,
        "the sibling was never restarted by the other component's crash"
    );
    assert_eq!(
        opener.last_pid(PEER),
        Some(peer_pid),
        "the same healthy child answered both calls"
    );
}
