//! The scanning process's side of `[documents] isolate = "process"`: a pool of extraction worker
//! processes (the hidden `basemind extract-worker` command, see [`super::doc_worker`]) and the call
//! that runs one extraction in one of them.
//!
//! What this contains: a worker that dies, whether from a native crash in a parser or from the
//! operating system killing it, costs the one document it was extracting. That document is reported
//! failed (`worker_crashed`) and the pass goes on with a fresh worker. A worker that does not answer
//! within twice the extraction budget (the extractor may make two attempts) plus a grace period is
//! killed and the document reported failed (`worker_timeout`). A worker that reported its own
//! timeout is killed too, so the extraction thread it abandoned stops burning a core.
//!
//! Each worker applies the operator's memory and CPU ceilings to itself before it reads a document
//! ([`super::doc_worker_limits`]) and announces, in its first answer, which ones the platform really
//! accepted. A death is attributed to a ceiling only when that ceiling was applied and the worker's
//! peak memory or CPU time reached it; a parser abort far below a ceiling stays `worker_crashed`. A
//! worker ended by a ceiling is reported as [`ExtractError::DocWorkerLimit`] and replaced, and its
//! resident set is counted in the footprint the admission gates sample ([`crate::worker_footprint`])
//! until the worker is reaped, including when an idle one outlives its TTL.
//!
//! Each worker also sandboxes itself ([`super::doc_sandbox`], `[documents] worker_sandbox`): it reads
//! a fixed set of system paths and its own scratch directory, writes only that directory, and has
//! no network or process creation. The pool stages each document into the worker's scratch
//! directory before the request, so the sandbox, which cannot be widened, never has to name a
//! document. A layer the platform lacks is reported in the worker's first answer and logged once.
//!
//! What it does not: the sandbox is per platform and partial where the platform has no mechanism, and
//! the worker keeps this process's environment. See the manual's "Isolating document extraction".

use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::ExtractError;
use super::doc::{DocConfig, Extracted};
use super::doc_sandbox::{SandboxSetting, note_sandbox};
use super::doc_sandbox_policy::SandboxSpec;
use super::doc_worker::{RequestRef, Response, WORKER_SUBCOMMAND, decode, encode, read_frame, write_frame};
use super::doc_worker_limits::WorkerLimits;
use crate::worker_footprint::WorkerFootprint;

/// `reason` of a failure: the worker exited, or its pipe broke, while it held a document.
const CRASHED: &str = "worker_crashed";
/// `reason` of a failure: the worker did not answer in time and was killed.
const TIMED_OUT: &str = "worker_timeout";
/// `reason` of a failure: the worker answered with something that is not a response.
const PROTOCOL: &str = "worker_protocol";
/// `reason` of a failure: no worker could be started.
const UNAVAILABLE: &str = "worker_unavailable";
/// `reason` of a failure: the worker was ended by one of its own resource ceilings.
const LIMIT: &str = "worker_limit";

/// Documents one worker serves before it is replaced. Allocator arenas and loaded models only grow,
/// so a long-lived worker would drift toward the footprint of a whole scan.
const DOCUMENTS_PER_WORKER: usize = 256;

/// Time a worker gets beyond its own extraction budgets to deliver an answer.
const KILL_GRACE: Duration = Duration::from_secs(5);

/// How long an idle worker is kept before the next checkout reaps it. A worker that finishes a
/// document stays warm for the next one, but a daemon that stops scanning must not hold children (and
/// their pids, which the footprint charges) for its whole life.
const IDLE_TTL: Duration = Duration::from_secs(60);

/// Extraction attempts one request may make in the worker: the document, then the `text/plain`
/// retry of [`super::doc::extract_doc`].
const ATTEMPTS_PER_REQUEST: u32 = 2;

/// Why a worker could not deliver a document.
#[derive(Debug)]
struct Failure {
    reason: &'static str,
    detail: String,
    /// The ceiling that ended the worker, when one did; `None` for every other failure.
    limit: Option<&'static str>,
}

impl Failure {
    fn new(reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
            limit: None,
        }
    }

    fn limited(limit: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason: LIMIT,
            detail: detail.into(),
            limit: Some(limit),
        }
    }

    fn into_error(self, path: &Path) -> ExtractError {
        tracing::warn!(
            path = %path.display(),
            reason = self.reason,
            detail = %self.detail,
            "document extraction worker failed; the document is reported failed and the worker replaced"
        );
        match self.limit {
            Some(limit) => ExtractError::DocWorkerLimit {
                limit,
                detail: self.detail,
            },
            None => ExtractError::DocWorker {
                reason: self.reason,
                detail: self.detail,
            },
        }
    }
}

/// What a reaped worker left behind.
#[derive(Debug, Clone)]
struct Reaped {
    status: ExitStatus,
    /// Peak resident set and CPU time, from `wait4`; `None` when the exit could not be observed
    /// here (it was already reaped by a liveness check).
    #[cfg(unix)]
    usage: Option<Usage>,
}

/// The resources a worker used, from `wait4`.
#[cfg(unix)]
#[derive(Debug, Clone, Copy)]
struct Usage {
    /// `ru_maxrss`, in bytes.
    peak_rss_bytes: u64,
    /// `ru_utime + ru_stime`.
    cpu: Duration,
}

/// One worker process and the pipes to it.
struct Worker {
    child: Child,
    stdin: ChildStdin,
    /// Frames read from the worker's stdout by a reader thread, so a wait for an answer can time out.
    /// `Ok(None)` is the worker closing its stdout.
    answers: mpsc::Receiver<io::Result<Option<Vec<u8>>>>,
    /// The ceilings the worker reported it really applied, from its first answer. `None` until the
    /// handshake arrives: without it a death cannot be attributed to a limit.
    applied: Option<WorkerLimits>,
    /// What this worker is told to confine itself to: its scratch directory and the extra read roots.
    sandbox: SandboxSpec,
    /// Holds the scratch directory for as long as the worker lives.
    _scratch: Option<tempfile::TempDir>,
    /// Set once the process has been reaped here, so a second reap never touches a reused pid.
    reaped: Option<Reaped>,
    served: usize,
    /// When the worker was last returned to the pool; the idle sweep reaps on it.
    idle_since: Instant,
    /// Keeps the pid in the footprint registry for as long as the process lives.
    _footprint: WorkerFootprint,
}

impl Worker {
    fn spawn(program: &Path, sandbox: &SandboxSetting) -> io::Result<Self> {
        let (spec, scratch) = sandbox.spec_for_new_worker()?;
        let mut child = Command::new(program)
            .arg(WORKER_SUBCOMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let footprint = WorkerFootprint::register(child.id());
        let pipes = child.stdin.take().zip(child.stdout.take());
        let Some((stdin, stdout)) = pipes else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("the worker's pipes were not created"));
        };
        let (sender, answers) = mpsc::channel();
        let reader = std::thread::Builder::new()
            .name("basemind-doc-worker-reader".to_string())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    let frame = read_frame(&mut stdout);
                    let more = matches!(frame, Ok(Some(_)));
                    if sender.send(frame).is_err() || !more {
                        break;
                    }
                }
            });
        if let Err(error) = reader {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self {
            child,
            stdin,
            answers,
            applied: None,
            sandbox: spec,
            _scratch: scratch,
            reaped: None,
            served: 0,
            idle_since: Instant::now(),
            _footprint: footprint,
        })
    }

    /// Whether the process still runs. A dead one is reaped here and remembered, so the idle sweep
    /// and `Drop` never `wait4` a pid that has already been reaped (and may have been reused).
    fn alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                self.reaped = Some(Reaped {
                    status,
                    #[cfg(unix)]
                    usage: None,
                });
                false
            }
            Err(_) => false,
        }
    }

    /// Kill the process (when it still runs) and collect its exit status and the resources it used.
    /// Idempotent: a second call returns the first result instead of touching a pid the kernel may
    /// already have handed to another process.
    fn reap(&mut self) -> Result<Reaped, String> {
        if let Some(reaped) = &self.reaped {
            return Ok(reaped.clone());
        }
        let _ = self.child.kill();
        let reaped = self.collect_exit()?;
        self.reaped = Some(reaped.clone());
        Ok(reaped)
    }

    /// `wait4` on this exact child, so the exit status and the rusage that tells a limit kill from a
    /// parser abort come from one call.
    #[cfg(unix)]
    fn collect_exit(&mut self) -> Result<Reaped, String> {
        use std::os::unix::process::ExitStatusExt;

        let pid = libc::pid_t::try_from(self.child.id()).map_err(|error| format!("no child pid: {error}"))?;
        let mut status = 0;
        // SAFETY: `wait4` fills the two out-params; both are plain integers and `rusage`.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: `status` and `usage` are valid out-params and `pid` is this worker's child.
            let rc = unsafe { libc::wait4(pid, &mut status, 0, &mut usage) };
            if rc == pid {
                return Ok(Reaped {
                    status: ExitStatus::from_raw(status),
                    usage: Some(usage_of(&usage)),
                });
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            // Already reaped by a liveness check: `Child` caches the status `try_wait` collected.
            let status = self
                .child
                .wait()
                .map_err(|error| format!("exit status unavailable: {error}"))?;
            return Ok(Reaped { status, usage: None });
        }
    }

    #[cfg(not(unix))]
    fn collect_exit(&mut self) -> Result<Reaped, String> {
        let status = self
            .child
            .wait()
            .map_err(|error| format!("exit status unavailable: {error}"))?;
        Ok(Reaped { status })
    }

    /// Read the worker's first frame, the ceilings it really applied. The process may be killed
    /// here: a worker that cannot announce its limits is not one to send a document to.
    fn read_ready(&mut self, limit: Duration) -> Result<(), Failure> {
        match self.answers.recv_timeout(limit) {
            Ok(Ok(Some(frame))) => match decode::<Response>(&frame) {
                Ok(Response::Ready { applied, sandbox }) => {
                    self.applied = Some(applied);
                    note_sandbox(&sandbox);
                    Ok(())
                }
                Ok(_) => {
                    let reaped = self.reap();
                    Err(Failure::new(
                        PROTOCOL,
                        format!("the worker did not announce its limits first ({reaped:?})"),
                    ))
                }
                Err(error) => {
                    let reaped = self.reap();
                    Err(Failure::new(
                        PROTOCOL,
                        format!("the worker's limit announcement could not be decoded ({error}; {reaped:?})"),
                    ))
                }
            },
            Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => {
                let reaped = self.reap();
                Err(exit_failure(
                    self.applied,
                    "the worker closed its pipe before announcing its limits",
                    reaped,
                ))
            }
            Ok(Err(error)) => {
                let reaped = self.reap();
                Err(exit_failure(
                    self.applied,
                    format!("reading the worker's limit announcement failed ({error})"),
                    reaped,
                ))
            }
            Err(RecvTimeoutError::Timeout) => {
                // We killed it, so its exit status says nothing about why it was slow.
                let _ = self.reap();
                Err(Failure::new(
                    TIMED_OUT,
                    format!(
                        "the worker did not announce its limits within {}s; it was killed",
                        limit.as_secs()
                    ),
                ))
            }
        }
    }

    /// Send `request` and wait at most `limit` for the answer's frame. A worker that fails here is
    /// killed: its state is unknown.
    fn call(&mut self, request: &[u8], limit: Duration) -> Result<Vec<u8>, Failure> {
        if let Err(error) = write_frame(&mut self.stdin, request) {
            let reaped = self.reap();
            return Err(exit_failure(
                self.applied,
                format!("the worker closed its pipe ({error})"),
                reaped,
            ));
        }
        if self.applied.is_none() {
            self.read_ready(limit)?;
        }
        match self.answers.recv_timeout(limit) {
            Ok(Ok(Some(frame))) => {
                self.served += 1;
                Ok(frame)
            }
            Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => {
                let reaped = self.reap();
                Err(exit_failure(self.applied, "the worker closed its answer pipe", reaped))
            }
            Ok(Err(error)) => {
                let reaped = self.reap();
                Err(exit_failure(
                    self.applied,
                    format!("reading the worker's answer failed ({error})"),
                    reaped,
                ))
            }
            Err(RecvTimeoutError::Timeout) => {
                // We killed it, so its exit status says nothing about why it was slow.
                let _ = self.reap();
                Err(Failure::new(
                    TIMED_OUT,
                    format!("no answer within {}s; the worker was killed", limit.as_secs()),
                ))
            }
        }
    }
}

/// The failure a worker's exit status and resource usage report, after `context`. `applied` is what
/// the worker itself said it was running under, never what the operator asked for: a ceiling the
/// platform refused cannot explain a death.
fn exit_failure(applied: Option<WorkerLimits>, context: impl Into<String>, reaped: Result<Reaped, String>) -> Failure {
    let context = context.into();
    let reaped = match reaped {
        Ok(reaped) => reaped,
        Err(detail) => return Failure::new(CRASHED, format!("{context}; {detail}")),
    };
    match limit_hit(&reaped, applied) {
        Some(limit) => Failure::limited(
            limit,
            format!(
                "{context}; the worker was ended by its {limit} limit ({})",
                reaped.status
            ),
        ),
        None => Failure::new(CRASHED, format!("{context}; it exited with {}", reaped.status)),
    }
}

/// The ceiling that ended the worker, from its exit status *and* the resources it used. `SIGXCPU`
/// names the CPU ceiling on its own. An abort or `SIGKILL` names the memory ceiling only when the
/// worker was actually running near it: the same signal from a parser that called `abort()` at a
/// fraction of the ceiling is a crash, which is the common case at the 4 GiB default.
#[cfg(unix)]
fn limit_hit(reaped: &Reaped, applied: Option<WorkerLimits>) -> Option<&'static str> {
    use std::os::unix::process::ExitStatusExt;

    let signal = reaped.status.signal()?;
    if signal == libc::SIGXCPU {
        return Some("cpu");
    }
    if !matches!(signal, libc::SIGABRT | libc::SIGKILL) {
        return None;
    }
    let applied = applied?;
    if !applied.is_armed() {
        return None;
    }
    let usage = reaped.usage?;
    // A CPU hard ceiling sends SIGKILL when the soft one was ignored.
    if applied.cpu_secs.is_some_and(|secs| usage.cpu >= cpu_near(secs)) {
        return Some("cpu");
    }
    let ceiling = applied.memory_bytes?;
    (usage.peak_rss_bytes >= memory_near(ceiling)).then_some("memory")
}

/// Peak RSS at or above this share of the address-space ceiling counts as running into it. Below
/// it, an abort is a parser bug: 4 GiB is the default and a parser rarely aborts in its last 20 %.
#[cfg(unix)]
fn memory_near(ceiling: u64) -> u64 {
    ceiling.saturating_sub(ceiling / 5)
}

/// `secs` less a tenth, the point past which consumed CPU time means the ceiling was reached.
#[cfg(unix)]
fn cpu_near(secs: u64) -> Duration {
    Duration::from_secs(secs.saturating_sub(secs / 10))
}

/// `ru_maxrss` and `ru_utime + ru_stime` in this platform's units.
#[cfg(unix)]
fn usage_of(usage: &libc::rusage) -> Usage {
    let raw = u64::try_from(usage.ru_maxrss.max(0)).unwrap_or(0);
    // `ru_maxrss` is bytes on macOS and kilobytes everywhere else `libc` defines it this way.
    #[cfg(target_os = "macos")]
    let peak_rss_bytes = raw;
    #[cfg(not(target_os = "macos"))]
    let peak_rss_bytes = raw.saturating_mul(1024);
    let seconds = |time: libc::timeval| time.tv_sec.max(0) as f64 + time.tv_usec.max(0) as f64 / 1_000_000.0;
    let cpu = Duration::from_secs_f64(seconds(usage.ru_utime) + seconds(usage.ru_stime));
    Usage { peak_rss_bytes, cpu }
}

/// The exit code `std::process::abort` produces on Windows (`STATUS_STACK_BUFFER_OVERRUN`, raised by
/// `__fastfail`). A job-object ceiling does not end a worker this way, and with no usage figures to
/// show the worker was near a ceiling it is a parser abort.
#[cfg(any(windows, test))]
const WINDOWS_ABORT_EXIT_CODE: u32 = 0xc000_0409;

/// On Windows a job-object ceiling terminates the worker with an exit code that does not distinguish
/// it from other crashes, so an abnormal exit under a ceiling the worker applied is a limit kill,
/// except the abort exit code, which stays a crash.
#[cfg(any(windows, test))]
fn windows_limit_hit(exit_code: Option<u32>, applied: Option<WorkerLimits>) -> Option<&'static str> {
    let abnormal = exit_code.is_none_or(|code| code != 0 && code != WINDOWS_ABORT_EXIT_CODE);
    (abnormal && applied.is_some_and(WorkerLimits::is_armed)).then_some("resource")
}

#[cfg(windows)]
fn limit_hit(reaped: &Reaped, applied: Option<WorkerLimits>) -> Option<&'static str> {
    windows_limit_hit(reaped.status.code().map(|code| code as u32), applied)
}

#[cfg(not(any(unix, windows)))]
fn limit_hit(_reaped: &Reaped, _applied: Option<WorkerLimits>) -> Option<&'static str> {
    None
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.reap();
    }
}

struct State {
    idle: Vec<Worker>,
    /// Workers alive: idle ones and the ones checked out.
    live: usize,
}

/// At most `size` workers, started as documents need them.
struct Pool {
    program: PathBuf,
    size: usize,
    /// The ceilings every worker applies to itself.
    limits: WorkerLimits,
    /// How each worker sandboxes itself.
    sandbox: SandboxSetting,
    state: Mutex<State>,
    available: Condvar,
}

impl Pool {
    fn new(program: PathBuf, size: usize, limits: WorkerLimits) -> Self {
        Self {
            program,
            size: size.max(1),
            limits,
            sandbox: SandboxSetting::default(),
            state: Mutex::new(State {
                idle: Vec::new(),
                live: 0,
            }),
            available: Condvar::new(),
        }
    }

    fn with_sandbox(mut self, sandbox: SandboxSetting) -> Self {
        self.sandbox = sandbox;
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An idle worker, else a new one while the pool has room, else the first one returned. Idle
    /// workers older than [`IDLE_TTL`] are reaped here, so a pool that stops serving documents does
    /// not hold children (and their pids) for the life of the daemon.
    fn checkout(&self) -> Result<Worker, Failure> {
        self.reap_idle(IDLE_TTL);
        let mut state = self.lock();
        loop {
            while let Some(mut worker) = state.idle.pop() {
                if worker.alive() {
                    return Ok(worker);
                }
                state.live -= 1;
            }
            if state.live < self.size {
                state.live += 1;
                drop(state);
                return Worker::spawn(&self.program, &self.sandbox).map_err(|error| {
                    self.release_slot();
                    Failure::new(
                        UNAVAILABLE,
                        format!(
                            "could not start {} {WORKER_SUBCOMMAND}: {error}",
                            self.program.display()
                        ),
                    )
                });
            }
            state = self.available.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Kill every idle worker that has been idle for at least `older_than` and unregister it from the
    /// footprint. Dropping the `Worker` closes its pipes and reaps the exact child it spawned.
    fn reap_idle(&self, older_than: Duration) {
        let mut state = self.lock();
        Self::sweep_idle(&mut state, older_than);
    }

    fn sweep_idle(state: &mut State, older_than: Duration) {
        let mut index = 0;
        while index < state.idle.len() {
            if state.idle[index].idle_since.elapsed() >= older_than {
                let worker = state.idle.swap_remove(index);
                drop(worker);
                state.live -= 1;
            } else {
                index += 1;
            }
        }
    }

    /// Take `worker` back for the next document, unless it has served its share.
    fn checkin(&self, worker: Worker) {
        if worker.served >= DOCUMENTS_PER_WORKER {
            self.discard(worker);
            return;
        }
        let mut worker = worker;
        worker.idle_since = Instant::now();
        self.lock().idle.push(worker);
        self.available.notify_one();
    }

    /// Kill `worker` and free its place for a new one.
    fn discard(&self, worker: Worker) {
        drop(worker);
        self.release_slot();
    }

    fn release_slot(&self) {
        self.lock().live -= 1;
        self.available.notify_one();
    }
}

/// The process-wide pool, built on first use from the installed engine configuration. Like the rest
/// of that configuration it is fixed for the life of the process.
fn pool() -> Result<&'static Pool, Failure> {
    static POOL: OnceLock<Result<Pool, String>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (policy, tessdata) =
            crate::config::engine::with(|engine| (engine.doc_isolation.clone(), engine.ocr.tessdata_dir.clone()));
        let limits = WorkerLimits::from_policy(&policy);
        let program = match policy.program {
            Some(program) => program,
            None => std::env::current_exe().map_err(|error| format!("locate this executable: {error}"))?,
        };
        let sandbox = SandboxSetting::new(policy.sandbox, &program, tessdata);
        Ok(Pool::new(program, policy.workers, limits).with_sandbox(sandbox))
    })
    .as_ref()
    .map_err(|detail| Failure::new(UNAVAILABLE, detail.clone()))
}

/// How long a request may run before its worker is killed.
fn answer_limit(config: &DocConfig) -> Duration {
    Duration::from_secs(config.extraction_timeout_secs)
        .saturating_mul(ATTEMPTS_PER_REQUEST)
        .saturating_add(KILL_GRACE)
}

/// Extract and chunk the document at `path` in a worker process, as [`super::doc::extract_doc`] does
/// in this one, short of embedding.
pub(crate) fn extract(path: &Path, mime_type: Option<&str>, config: &DocConfig) -> Result<Extracted, ExtractError> {
    let pool = pool().map_err(|failure| failure.into_error(path))?;
    let mut worker = pool.checkout().map_err(|failure| failure.into_error(path))?;
    let staged = match pool.sandbox.stage(&worker.sandbox, path) {
        Ok(staged) => staged,
        Err(error) => {
            pool.checkin(worker);
            return Err(ExtractError::Document(format!(
                "stage {} into the worker's sandbox: {error}",
                path.display()
            )));
        }
    };
    let encoded = encode(&RequestRef {
        path: staged.as_ref().map_or(path, |staged| staged.path()),
        mime_type,
        config,
        limits: pool.limits,
        sandbox: &worker.sandbox,
    });
    let request = match encoded {
        Ok(request) => request,
        Err(error) => {
            pool.checkin(worker);
            return Err(ExtractError::Document(format!(
                "encode the extraction request: {error}"
            )));
        }
    };
    let answer = match worker.call(&request, answer_limit(config)) {
        Ok(frame) => frame,
        Err(failure) => {
            pool.discard(worker);
            return Err(failure.into_error(path));
        }
    };
    match decode::<Response>(&answer) {
        Ok(Response::Extracted(mut extracted)) => {
            pool.checkin(worker);
            if let Some(staged) = &staged {
                staged.unstage(path, &mut extracted.doc);
            }
            Ok(*extracted)
        }
        Ok(Response::Failed(failure)) => {
            let error = ExtractError::from(failure);
            // A timed-out extraction left a thread running in the worker; ending the process ends it.
            if matches!(error, ExtractError::DocTimeout(_)) {
                pool.discard(worker);
            } else {
                pool.checkin(worker);
            }
            Err(error)
        }
        Ok(Response::Ready { .. }) => {
            pool.discard(worker);
            Err(Failure::new(PROTOCOL, "the worker announced its limits a second time").into_error(path))
        }
        Err(error) => {
            pool.discard(worker);
            Err(Failure::new(PROTOCOL, format!("the answer could not be decoded: {error}")).into_error(path))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn a_request_may_run_for_both_attempts_plus_the_grace() {
        let config = DocConfig {
            extraction_timeout_secs: 120,
            ..DocConfig::default()
        };
        assert_eq!(answer_limit(&config), Duration::from_secs(245));
    }

    #[test]
    fn a_windows_abort_under_a_ceiling_is_a_crash_and_other_abnormal_exits_are_limit_kills() {
        let armed = Some(WorkerLimits {
            memory_bytes: Some(1 << 30),
            cpu_secs: None,
        });
        assert_eq!(windows_limit_hit(Some(WINDOWS_ABORT_EXIT_CODE), armed), None);
        assert_eq!(windows_limit_hit(Some(0), armed), None);
        assert_eq!(windows_limit_hit(Some(1), armed), Some("resource"));
        assert_eq!(windows_limit_hit(None, armed), Some("resource"));
        assert_eq!(windows_limit_hit(Some(1), Some(WorkerLimits::default())), None);
        assert_eq!(windows_limit_hit(Some(1), None), None);
    }

    #[test]
    fn a_pool_always_has_room_for_one_worker() {
        let limits = WorkerLimits::default();
        assert_eq!(Pool::new(PathBuf::from("basemind"), 0, limits).size, 1);
        assert_eq!(Pool::new(PathBuf::from("basemind"), 3, limits).size, 3);
    }

    #[test]
    fn a_missing_worker_program_is_unavailable_and_frees_its_slot() {
        let pool = Pool::new(
            PathBuf::from("/nonexistent/basemind-worker"),
            1,
            WorkerLimits::default(),
        );
        for _ in 0..2 {
            let failure = pool.checkout().err().expect("no such program");
            assert_eq!(failure.reason, UNAVAILABLE);
            assert_eq!(pool.lock().live, 0, "a failed start must not hold a slot");
        }
    }

    /// The status of a shell that sends itself `signal`.
    #[cfg(unix)]
    fn killed_by(signal: &str) -> ExitStatus {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("kill -s {signal} $$"))
            .status()
            .expect("spawn a shell that signals itself")
    }

    /// The evidence a worker that used `peak_rss` and `cpu` before it died leaves.
    #[cfg(unix)]
    fn reaped(status: ExitStatus, peak_rss: u64, cpu: Duration) -> Reaped {
        Reaped {
            status,
            usage: Some(Usage {
                peak_rss_bytes: peak_rss,
                cpu,
            }),
        }
    }

    /// The signal `RLIMIT_CPU` raises is a typed limit failure, not a crash.
    #[cfg(unix)]
    #[test]
    fn a_cpu_limit_signal_is_reported_as_a_limit_not_a_crash() {
        let status = killed_by("XCPU");
        assert_eq!(status.signal(), Some(libc::SIGXCPU));

        let armed = WorkerLimits {
            memory_bytes: None,
            cpu_secs: Some(1),
        };
        assert_eq!(limit_hit(&reaped(status, 0, Duration::ZERO), Some(armed)), Some("cpu"));
        assert_eq!(
            limit_hit(&reaped(status, 0, Duration::ZERO), None),
            Some("cpu"),
            "SIGXCPU is a CPU-limit kill whatever the handshake said"
        );

        let failure = exit_failure(Some(armed), "the worker stopped", Ok(reaped(status, 0, Duration::ZERO)));
        let error = failure.into_error(Path::new("a/b.md"));
        assert!(
            matches!(error, ExtractError::DocWorkerLimit { limit: "cpu", .. }),
            "got {error:?}"
        );
    }

    /// A parser abort near the memory ceiling is a failed allocation: a memory-limit kill.
    #[cfg(unix)]
    #[test]
    fn an_abort_near_the_memory_ceiling_is_reported_as_a_memory_limit() {
        let status = killed_by("ABRT");
        let applied = WorkerLimits {
            memory_bytes: Some(64 << 20),
            cpu_secs: None,
        };
        let usage = reaped(status, 60 << 20, Duration::ZERO);
        assert_eq!(limit_hit(&usage, Some(applied)), Some("memory"));

        let failure = exit_failure(Some(applied), "the worker stopped", Ok(usage));
        let error = failure.into_error(Path::new("a/b.md"));
        assert!(
            matches!(error, ExtractError::DocWorkerLimit { limit: "memory", .. }),
            "got {error:?}"
        );
    }

    /// The defaults arm 4 GiB; a parser that calls `abort()` at 64 MiB is a crash, not a memory kill.
    /// Before this, any abort under an armed ceiling was misreported as a limit (finding #1).
    #[cfg(unix)]
    #[test]
    fn an_abort_far_below_the_memory_ceiling_is_a_crash() {
        let status = killed_by("ABRT");
        let applied = WorkerLimits {
            memory_bytes: Some(4096 << 20),
            cpu_secs: Some(600),
        };
        let usage = reaped(status, 64 << 20, Duration::from_secs(2));
        assert_eq!(limit_hit(&usage, Some(applied)), None);

        let failure = exit_failure(Some(applied), "the worker stopped", Ok(usage));
        let error = failure.into_error(Path::new("a/b.md"));
        assert!(
            matches!(
                error,
                ExtractError::DocWorker {
                    reason: "worker_crashed",
                    ..
                }
            ),
            "got {error:?}"
        );
    }

    /// Finding #2: when the platform refused the memory ceiling (macOS `RLIMIT_AS`), an abort is a
    /// crash even if the CPU ceiling is armed and the peak resident set is huge.
    #[cfg(unix)]
    #[test]
    fn an_abort_without_an_applied_memory_ceiling_is_a_crash() {
        let status = killed_by("ABRT");
        let applied = WorkerLimits {
            memory_bytes: None,
            cpu_secs: Some(600),
        };
        let usage = reaped(status, u64::MAX, Duration::from_secs(2));
        assert_eq!(limit_hit(&usage, Some(applied)), None);
    }

    /// Finding #4: an idle worker is reaped, its pid leaves the footprint registry, and the pool's
    /// live count returns to zero. A shell script stands in for the worker, so no real extraction
    /// process is needed.
    #[cfg(unix)]
    #[test]
    fn an_idle_worker_is_reaped_and_leaves_the_footprint() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("worker.sh");
        std::fs::write(&program, "#!/bin/sh\ncat >/dev/null\n").expect("write the stand-in worker");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let pool = Pool::new(program, 1, WorkerLimits::default());
        let worker = pool.checkout().expect("start the stand-in worker");
        // Count only this worker: the footprint registry is process-wide and other tests register
        // stub pids in parallel.
        let pid = worker.child.id();
        let footprint = |p: u32| (p == pid).then_some(1 << 20);
        assert_eq!(
            crate::worker_footprint::resident_bytes_with(footprint),
            Some(1 << 20),
            "a checked-out worker is in the footprint"
        );
        pool.checkin(worker);
        pool.reap_idle(Duration::ZERO);
        assert_eq!(
            crate::worker_footprint::resident_bytes_with(footprint),
            None,
            "a reaped idle worker must not be counted"
        );
        assert_eq!(pool.lock().live, 0, "reaping frees the slot");
    }

    #[cfg(unix)]
    #[test]
    fn an_idle_worker_younger_than_the_ttl_is_kept() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("worker.sh");
        std::fs::write(&program, "#!/bin/sh\ncat >/dev/null\n").expect("write the stand-in worker");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let pool = Pool::new(program, 1, WorkerLimits::default());
        let worker = pool.checkout().expect("start the stand-in worker");
        pool.checkin(worker);
        pool.reap_idle(Duration::from_secs(3600));
        assert_eq!(pool.lock().idle.len(), 1, "a warm worker is kept for the next document");
        assert_eq!(pool.lock().live, 1);
    }
}
