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
//! ([`super::doc_worker_limits`]); a worker ended by one is reported as
//! [`ExtractError::DocWorkerLimit`] and replaced, and its resident set is counted in the footprint the
//! admission gates sample ([`crate::worker_footprint`]).
//!
//! What it does not: the worker runs with this process's privileges, environment and filesystem view.
//! It isolates faults, not hostile input. See the manual's "Isolating document extraction".

use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use super::ExtractError;
use super::doc::{DocConfig, Extracted};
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

/// Extraction attempts one request may make in the worker: the document, then the `text/plain`
/// retry of [`super::doc::extract_doc`].
const ATTEMPTS_PER_REQUEST: u32 = 2;

/// Why a worker could not deliver a document.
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

/// One worker process and the pipes to it.
struct Worker {
    child: Child,
    stdin: ChildStdin,
    /// Frames read from the worker's stdout by a reader thread, so a wait for an answer can time out.
    /// `Ok(None)` is the worker closing its stdout.
    answers: mpsc::Receiver<io::Result<Option<Vec<u8>>>>,
    served: usize,
    /// Keeps the pid in the footprint registry for as long as the process lives.
    _footprint: WorkerFootprint,
}

impl Worker {
    fn spawn(program: &Path) -> io::Result<Self> {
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
            served: 0,
            _footprint: footprint,
        })
    }

    /// Whether the process still runs.
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Kill the process and collect its exit status, for the failure's detail.
    fn reap(&mut self) -> Result<ExitStatus, String> {
        let _ = self.child.kill();
        self.child
            .wait()
            .map_err(|error| format!("exit status unavailable: {error}"))
    }

    /// Send `request` and wait at most `limit` for the answer's frame. A worker that fails here is
    /// killed: its state is unknown.
    fn call(&mut self, request: &[u8], limit: Duration, limits: WorkerLimits) -> Result<Vec<u8>, Failure> {
        if let Err(error) = write_frame(&mut self.stdin, request) {
            return Err(exit_failure(
                limits,
                format!("the worker closed its pipe ({error})"),
                self.reap(),
            ));
        }
        match self.answers.recv_timeout(limit) {
            Ok(Ok(Some(frame))) => {
                self.served += 1;
                Ok(frame)
            }
            Ok(Ok(None)) | Err(RecvTimeoutError::Disconnected) => {
                Err(exit_failure(limits, "the worker closed its answer pipe", self.reap()))
            }
            Ok(Err(error)) => Err(exit_failure(
                limits,
                format!("reading the worker's answer failed ({error})"),
                self.reap(),
            )),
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

/// The failure a worker's exit status reports, after `context`. A signal that only a resource limit
/// sends (or an abort/OOM kill while a ceiling is armed) is a typed limit failure; anything else is
/// `worker_crashed`.
fn exit_failure(limits: WorkerLimits, context: impl Into<String>, reaped: Result<ExitStatus, String>) -> Failure {
    let context = context.into();
    let status = match reaped {
        Ok(status) => status,
        Err(detail) => return Failure::new(CRASHED, format!("{context}; {detail}")),
    };
    match limit_hit(&status, limits) {
        Some(limit) => Failure::limited(
            limit,
            format!("{context}; the worker was ended by its {limit} limit ({status})"),
        ),
        None => Failure::new(CRASHED, format!("{context}; it exited with {status}")),
    }
}

/// The ceiling that ended the worker, from its exit status, when one did.
#[cfg(unix)]
fn limit_hit(status: &ExitStatus, limits: WorkerLimits) -> Option<&'static str> {
    use std::os::unix::process::ExitStatusExt;

    match status.signal()? {
        // The signal `RLIMIT_CPU` raises at the soft ceiling.
        libc::SIGXCPU => Some("cpu"),
        // The allocator aborts when an allocation passes `RLIMIT_AS`; the OOM killer sends SIGKILL.
        // Either is a memory kill only while a ceiling is armed.
        signal if limits.is_armed() && matches!(signal, libc::SIGABRT | libc::SIGKILL) => {
            Some(if limits.memory_bytes.is_some() { "memory" } else { "cpu" })
        }
        _ => None,
    }
}

/// On Windows a job-object ceiling terminates the worker with an exit code that does not distinguish
/// it from a parser crash, so any abnormal exit while a ceiling is armed is reported as a limit kill.
#[cfg(windows)]
fn limit_hit(status: &ExitStatus, limits: WorkerLimits) -> Option<&'static str> {
    (!status.success() && limits.is_armed()).then_some("resource")
}

#[cfg(not(any(unix, windows)))]
fn limit_hit(_status: &ExitStatus, _limits: WorkerLimits) -> Option<&'static str> {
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
    state: Mutex<State>,
    available: Condvar,
}

impl Pool {
    fn new(program: PathBuf, size: usize, limits: WorkerLimits) -> Self {
        Self {
            program,
            size: size.max(1),
            limits,
            state: Mutex::new(State {
                idle: Vec::new(),
                live: 0,
            }),
            available: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// An idle worker, else a new one while the pool has room, else the first one returned.
    fn checkout(&self) -> Result<Worker, Failure> {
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
                return Worker::spawn(&self.program).map_err(|error| {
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

    /// Take `worker` back for the next document, unless it has served its share.
    fn checkin(&self, worker: Worker) {
        if worker.served >= DOCUMENTS_PER_WORKER {
            self.discard(worker);
            return;
        }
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
        let policy = crate::config::engine::with(|engine| engine.doc_isolation.clone());
        let limits = WorkerLimits::from_policy(&policy);
        let program = match policy.program {
            Some(program) => program,
            None => std::env::current_exe().map_err(|error| format!("locate this executable: {error}"))?,
        };
        Ok(Pool::new(program, policy.workers, limits))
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
    let request = encode(&RequestRef {
        path,
        mime_type,
        config,
        limits: pool.limits,
    })
    .map_err(|error| ExtractError::Document(format!("encode the extraction request: {error}")))?;
    let mut worker = pool.checkout().map_err(|failure| failure.into_error(path))?;
    let answer = match worker.call(&request, answer_limit(config), pool.limits) {
        Ok(frame) => frame,
        Err(failure) => {
            pool.discard(worker);
            return Err(failure.into_error(path));
        }
    };
    match decode::<Response>(&answer) {
        Ok(Response::Extracted(extracted)) => {
            pool.checkin(worker);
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

    /// The signal `RLIMIT_CPU` raises is a typed limit failure, not a crash.
    #[cfg(unix)]
    #[test]
    fn a_cpu_limit_signal_is_reported_as_a_limit_not_a_crash() {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("kill -s XCPU $$")
            .status()
            .expect("spawn a shell that raises SIGXCPU");
        assert_eq!(status.signal(), Some(libc::SIGXCPU));

        let armed = WorkerLimits {
            memory_bytes: None,
            cpu_secs: Some(1),
        };
        assert_eq!(limit_hit(&status, armed), Some("cpu"));
        assert_eq!(
            limit_hit(&status, WorkerLimits::default()),
            Some("cpu"),
            "SIGXCPU is a CPU-limit kill whether or not this process armed the ceiling"
        );

        let failure = exit_failure(armed, "the worker stopped", Ok(status));
        let error = failure.into_error(Path::new("a/b.md"));
        assert!(
            matches!(error, ExtractError::DocWorkerLimit { limit: "cpu", .. }),
            "got {error:?}"
        );
    }

    /// Abort while a memory ceiling is armed is how a failed allocation ends a worker.
    #[cfg(unix)]
    #[test]
    fn an_abort_with_a_memory_ceiling_is_reported_as_a_memory_limit() {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("kill -s ABRT $$")
            .status()
            .expect("spawn a shell that aborts");
        let armed = WorkerLimits {
            memory_bytes: Some(64 << 20),
            cpu_secs: None,
        };
        assert_eq!(limit_hit(&status, armed), Some("memory"));
    }
}
