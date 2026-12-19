//! The background embedding pass a one-shot `basemind scan` hands its owed vectors to.
//!
//! A one-shot scan of the working tree writes the code map, the documents' text and chunks and the
//! keyword lane, and embeds nothing (`EmbedMode::Deferred`): it never downloads or runs the
//! embedding model. What it leaves owed is paid here, by `basemind embed-worker`, which the scan
//! starts detached ([`hand_off`]):
//!
//! - the documents the store records as owing vectors, [`BATCH_DOCUMENTS`] at a time, each batch a
//!   scoped `Inline` scan that holds the store write lock only while it runs;
//! - then, when code embedding is on (`[code_search] embed = true`), the embed policy changed, or
//!   owed documents lie beyond the batches' reach (a dependency's documentation), one whole
//!   working-tree `Inline` pass, which also settles the progress record.
//!
//! Before the embedding, and again after it, the worker builds the git-history index when a scan
//! handed it a from-scratch build ([`history`]): the minutes-long walk of a deep history that a
//! one-shot scan no longer runs before it returns.
//!
//! With a daemon up, the worker hands the whole pass to it instead: the daemon is the workspace's
//! writer.
//!
//! One worker runs per workspace: it holds `embed-worker.lock`, an advisory lock the OS drops with
//! the process, and a scan that finds it held starts none. The worker gives the store lock up to
//! any writer that asks (`crate::store_lock::embed_yield`), waits while a one-shot command holds
//! it, and stops when a long-lived writer (`serve`, `watch`, the daemon) takes it. What is owed
//! stays on disk (each document's entry and the record of `crate::embed_progress`), so a worker
//! that is killed is resumed by the next one, and `index_status` reports the progress meanwhile.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use fs2::FileExt;

use crate::config::Config;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{EmbedMode, NullObserver, ScanCancel, ScanSource};
use crate::store::{LockHolder, Store, StoreError, VIEW_WORKING, WriterProbe};

/// `false` stops `basemind scan` from starting the background embedding worker; the owed vectors
/// then wait for `basemind embed-worker`, a later scan without it, or a daemon, and the scan builds
/// the git-history index itself before it returns.
pub const EMBED_BACKGROUND_ENV: &str = "BASEMIND_EMBED_BACKGROUND";

/// The advisory lock the one worker of a workspace holds, in the workspace cache dir.
const WORKER_LOCK_FILE: &str = "embed-worker.lock";

/// The pid of the worker holding [`WORKER_LOCK_FILE`], written while it holds it and removed when it
/// lets go. A file of its own because Windows refuses every other handle a read of a byte range
/// the lock covers, so a pid kept in the lock file could not be read by the process asking.
const WORKER_PID_FILE: &str = "embed-worker.pid";

/// Where a detached worker writes its log, in the workspace cache dir.
#[cfg(all(feature = "comms", any(unix, windows)))]
const WORKER_LOG_FILE: &str = "embed-worker.log";

/// A log past this size is started afresh when the next worker is spawned.
#[cfg(all(feature = "comms", any(unix, windows)))]
const WORKER_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Owed documents a batch embeds: few enough that a writer asking for the lock waits for one
/// document, and the record advances often.
pub const BATCH_DOCUMENTS: usize = 32;

/// How long the worker sleeps before trying a store lock a one-shot command holds again.
const CONTENDED_RETRY: Duration = Duration::from_secs(1);

/// How long the worker keeps trying a store lock before it gives the pass up to whoever holds it.
const CONTENDED_GIVE_UP: Duration = Duration::from_secs(30 * 60);

/// How often the worker looks for a writer asking for the lock.
const YIELD_POLL: Duration = Duration::from_millis(100);

/// The nice value the worker runs at: it yields the CPU to the scans and queries it shares it with.
#[cfg(unix)]
const BACKGROUND_NICE: libc::c_int = 10;

/// What a scan left for the background pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    /// Documents indexed by their text that still owe their vectors.
    pub documents: usize,
    /// `[code_search] embed = true`: code chunk vectors are written by the background pass.
    pub code: bool,
    /// Vectors exist and the embed policy differs from the one the last whole embedding pass
    /// applied (or none was applied yet): the background pass rebuilds or removes vector rows.
    pub policy: bool,
}

impl Pending {
    /// What the scan that wrote `store` left owed under `config`. The store's own cache directory
    /// records the progress, so a scan under a caller-supplied id reads the right record.
    pub fn of(store: &Store, config: &Config) -> Self {
        let documents = crate::embed_progress::read(&store.basemind_dir)
            .map_or(0, |record| record.total.saturating_sub(record.done));
        Self {
            documents,
            code: code_embedding_on(config),
            policy: policy_changed(store, config),
        }
    }

    /// Whether the background pass has anything to do.
    pub fn any(self) -> bool {
        self.documents > 0 || self.code || self.policy
    }
}

fn code_embedding_on(config: &Config) -> bool {
    cfg!(feature = "code-search") && config.code_search.enabled && config.code_search.embed
}

/// Whether the whole pass owes the embed policy its reconciliation: the recorded policy differs
/// from the config's (none is recorded until a whole embedding pass runs) and vector rows may
/// exist for it to rebuild or remove. A repository nothing was ever embedded in owes none, so its
/// first scan starts no worker for the policy alone.
fn policy_changed(store: &Store, config: &Config) -> bool {
    store.index.embed_policy != crate::config::rules::embed_policy_digest(config)
        && (code_embedding_on(config) || documents_embedded(store))
}

/// Whether any document was embedded: it holds vectors a policy change may have to remove.
fn documents_embedded(store: &Store) -> bool {
    #[cfg(feature = "documents")]
    return store
        .index
        .doc_files
        .values()
        .any(|entry| entry.embedded && entry.embed_attempted);
    #[cfg(not(feature = "documents"))]
    {
        let _ = store;
        false
    }
}

/// What became of the pending work when the scan handed it off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    /// Nothing was owed.
    NotNeeded,
    /// A worker was started for it.
    Started,
    /// A worker already runs for this workspace and picks it up.
    AlreadyRunning,
    /// [`EMBED_BACKGROUND_ENV`] is false.
    Disabled,
    /// The worker could not be started (the log says why).
    Unavailable,
}

impl Background {
    /// The name `scan --json` reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotNeeded => "not_needed",
            Self::Started => "started",
            Self::AlreadyRunning => "already_running",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Hand `pending` to a background worker for `root`, starting one unless one runs or
/// [`EMBED_BACKGROUND_ENV`] says not to.
pub fn hand_off(root: &Path, pending: Pending) -> Background {
    hand_off_with_ids(root, None, None, pending)
}

/// [`hand_off`] naming the workspace and group ids the scan ran under, so the worker pays the
/// vectors of the workspace the id names.
pub fn hand_off_with_ids(
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    pending: Pending,
) -> Background {
    start_with_ids(root, workspace_id, group_id, pending.any())
}

/// Start a background worker for `root` when something is `owed`, unless one runs or
/// [`EMBED_BACKGROUND_ENV`] says not to.
pub fn start(root: &Path, owed: bool) -> Background {
    start_with_ids(root, None, None, owed)
}

/// [`start`] naming the workspace and group ids, whose cache directory holds the worker lock and
/// log and whose store the worker opens.
pub fn start_with_ids(root: &Path, workspace_id: Option<&str>, group_id: Option<&str>, owed: bool) -> Background {
    if !owed {
        return Background::NotNeeded;
    }
    if !background_enabled() {
        return Background::Disabled;
    }
    let Ok(target) = crate::workspace_target::WorkspaceTarget::with_ids(root, workspace_id, group_id) else {
        tracing::warn!("the background embedding worker was not started: the workspace id is invalid");
        return Background::Unavailable;
    };
    let cache_dir = target.cache_dir();
    if worker_running(&cache_dir) {
        return Background::AlreadyRunning;
    }
    match spawn_worker(root, workspace_id, group_id, &cache_dir) {
        Ok(()) => Background::Started,
        Err(error) => {
            tracing::warn!(%error, "could not start the background embedding worker");
            Background::Unavailable
        }
    }
}

/// Whether [`EMBED_BACKGROUND_ENV`] lets a scan start the worker.
pub fn background_enabled() -> bool {
    !background_disabled(std::env::var(EMBED_BACKGROUND_ENV).ok().as_deref())
}

/// Whether a raw [`EMBED_BACKGROUND_ENV`] value turns the worker off. The binary refuses a value
/// that is not a boolean when it starts, so one that reaches here is left at the default.
fn background_disabled(value: Option<&str>) -> bool {
    crate::config::engine::bool_env(EMBED_BACKGROUND_ENV, value) == Ok(Some(false))
}

/// The summary line a scan prints for what it left owed, or `None` when it left nothing.
pub fn summary_line(pending: Pending, background: Background) -> Option<String> {
    if !pending.any() {
        return None;
    }
    let what = match (pending.documents, pending.code) {
        (0, true) => "code chunk vectors".to_string(),
        (0, false) => "vector rows of the changed embed policy".to_string(),
        (documents, true) => format!("{documents} documents and code chunk vectors"),
        (documents, false) => format!("{documents} documents"),
    };
    let how = match background {
        Background::Started | Background::NotNeeded => {
            "embedding in the background (progress: `embeddings` in `basemind status`)"
        }
        Background::AlreadyRunning => "a background embedding pass is already running and takes them",
        Background::Disabled => "background embedding is off (BASEMIND_EMBED_BACKGROUND); run `basemind embed-worker`",
        Background::Unavailable => "the background pass did not start; run `basemind embed-worker`",
    };
    Some(format!("embeddings: pending {what}, {how}"))
}

/// The `embeddings` object `scan --json` reports.
pub fn json(pending: Pending, background: Background) -> serde_json::Value {
    serde_json::json!({
        "pending_documents": pending.documents,
        "pending_code": pending.code,
        "pending_policy": pending.policy,
        "background": background.as_str(),
    })
}

/// The worker lock of a workspace cache dir, held for the worker's life.
struct WorkerLock {
    lock: File,
    pid_file: PathBuf,
}

impl WorkerLock {
    /// Take the lock, or `None` when another worker holds it.
    fn take(cache_dir: &Path) -> anyhow::Result<Option<Self>> {
        let file = open_worker_lock(cache_dir)?;
        if file.try_lock_exclusive().is_err() {
            return Ok(None);
        }
        // Recorded under the lock, so a pid read while the lock is held names its holder.
        let pid_file = cache_dir.join(WORKER_PID_FILE);
        std::fs::write(&pid_file, std::process::id().to_string())
            .with_context(|| format!("record the worker pid in {}", pid_file.display()))?;
        Ok(Some(Self { lock: file, pid_file }))
    }
}

/// The pid a worker lock file records, `None` for anything but a positive integer.
fn parse_worker_pid(contents: &str) -> Option<u32> {
    contents.trim().parse::<u32>().ok().filter(|pid| *pid > 0)
}

/// The pid of the worker holding the lock of `cache_dir`. A pid a dead worker left behind is
/// never returned: the lock must be held now, and only its holder writes the file.
fn held_worker_pid(cache_dir: &Path) -> Option<u32> {
    if !worker_running(cache_dir) {
        return None;
    }
    // A worker started before the pid file existed records its pid in the lock file itself.
    [WORKER_PID_FILE, WORKER_LOCK_FILE]
        .into_iter()
        .find_map(|name| parse_worker_pid(&std::fs::read_to_string(cache_dir.join(name)).ok()?))
}

/// The pids of the embedding workers running under `workspaces_dir` (the `workspaces` directory of
/// a data home), one per workspace cache dir whose worker lock is held.
pub fn running_worker_pids(workspaces_dir: &Path) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(workspaces_dir) else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| held_worker_pid(&entry.path()))
        .collect();
    pids.sort_unstable();
    pids
}

impl Drop for WorkerLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pid_file);
        let _ = FileExt::unlock(&self.lock);
    }
}

fn open_worker_lock(cache_dir: &Path) -> anyhow::Result<File> {
    std::fs::create_dir_all(cache_dir).with_context(|| format!("create {}", cache_dir.display()))?;
    let path = cache_dir.join(WORKER_LOCK_FILE);
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))
}

/// Whether a worker holds the lock of `cache_dir`. A lock that cannot be opened is no worker.
fn worker_running(cache_dir: &Path) -> bool {
    // Windows resolves a byte-range lock conflict within one process permissively, so the process
    // that holds the lock cannot see it from a second handle. Only the holder writes the pid under
    // the lock, so a file naming this process is this process's own lock.
    #[cfg(windows)]
    if std::fs::read_to_string(cache_dir.join(WORKER_PID_FILE))
        .ok()
        .and_then(|contents| parse_worker_pid(&contents))
        == Some(std::process::id())
    {
        return true;
    }
    let Ok(file) = open_worker_lock(cache_dir) else {
        return false;
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

/// Start `basemind embed-worker` for `root`, detached so it outlives the scan, from the cache dir
/// (never from the repository or the caller's cwd), its output appended to the worker log.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn spawn_worker(
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    cache_dir: &Path,
) -> std::io::Result<()> {
    let mut command = worker_command(&std::env::current_exe()?, root, workspace_id, group_id, cache_dir);
    match open_log(cache_dir) {
        Some((out, err)) => command.stdout(out).stderr(err),
        None => command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    };
    crate::comms::singleton::spawn_detached_process(command)
}

/// The `embed-worker` command for `root`, run from the cache dir with the installed data home.
/// The environment is inherited as it is, `TRACEPARENT` and `TRACESTATE` included, so the worker's
/// spans join the trace of the scan that started it.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn worker_command(
    exe: &Path,
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    cache_dir: &Path,
) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.arg("--root").arg(root);
    if let Some(id) = workspace_id {
        command.args(["--workspace-id", id]);
    }
    if let Some(id) = group_id {
        command.args(["--group-id", id]);
    }
    command
        .arg("embed-worker")
        .current_dir(cache_dir)
        .stdin(std::process::Stdio::null())
        .env(
            crate::store::DATA_HOME_ENV,
            crate::data_root::DataRoot::current().path(),
        );
    command
}

/// A build without the detached spawn cannot start the worker; the summary names the command.
#[cfg(not(all(feature = "comms", any(unix, windows))))]
fn spawn_worker(
    _root: &Path,
    _workspace_id: Option<&str>,
    _group_id: Option<&str>,
    _cache_dir: &Path,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "this build cannot start a detached process",
    ))
}

#[cfg(all(feature = "comms", any(unix, windows)))]
fn open_log(cache_dir: &Path) -> Option<(File, File)> {
    let path = cache_dir.join(WORKER_LOG_FILE);
    let oversized = std::fs::metadata(&path).is_ok_and(|meta| meta.len() > WORKER_LOG_MAX_BYTES);
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(!oversized)
        .write(true)
        .truncate(oversized)
        .open(&path)
        .ok()?;
    let dup = log.try_clone().ok()?;
    Some((log, dup))
}

/// What a worker run did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerReport {
    /// Owed documents the run settled (embedded, or found unembeddable).
    pub documents_settled: usize,
    /// Documents still owing vectors when the run ended.
    pub documents_owed: usize,
    /// Whether the run ended with the whole working-tree `Inline` pass.
    pub whole_pass: bool,
    /// Whether a long-lived writer took the store lock, so the run left the rest to it.
    pub stopped: bool,
    /// Whether the run handed the pass to the daemon.
    pub daemon: bool,
    /// The commits a git-history build of the run stored, when it built the index.
    pub history_commits: Option<u32>,
}

/// `basemind embed-worker`: pay what the scans of `root` left owed. `None` when another worker of
/// the workspace runs.
pub fn run(root: &Path, config: &Config) -> anyhow::Result<Option<WorkerReport>> {
    run_with_ids(root, None, None, config)
}

/// [`run`] under the caller's workspace and group ids: the worker lock, the store it pays and the
/// daemon pass it may forward all name the workspace the id names.
pub fn run_with_ids(
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    config: &Config,
) -> anyhow::Result<Option<WorkerReport>> {
    let target = workspace_target(root, workspace_id, group_id)?;
    let Some(_worker) = WorkerLock::take(&target.cache_dir())? else {
        tracing::info!(root = %root.display(), "another embedding worker runs for this workspace");
        return Ok(None);
    };
    lower_priority();
    let _op = crate::spans::op("embed_worker", root).entered();
    #[cfg(feature = "intelligence")]
    let pass = crate::embeddings::begin_embed_pass();
    #[cfg(feature = "intelligence")]
    let _pass_span = pass.span().clone().entered();
    if super::rescan::daemon_takes_rescans() {
        return via_daemon(root, workspace_id, group_id).map(Some);
    }
    let asks = Asks::of_target(&target);
    let before = history::run(root, &asks);
    if before == history::Phase::Stopped {
        return Ok(Some(WorkerReport {
            stopped: true,
            ..WorkerReport::default()
        }));
    }
    let mut report = run_local_target(&target, config, retrieval_for(&target))?;
    // A scan may have handed a build to this run while it embedded.
    let after = if report.stopped {
        history::Phase::NotOwed
    } else {
        history::run(root, &asks)
    };
    report.stopped |= after == history::Phase::Stopped;
    report.history_commits = before.commits().or(after.commits());
    Ok(Some(report))
}

/// The store this worker's pass writes through: the host's when an installed component owns the
/// workspace's vectors (ADR-0065), this build's own otherwise.
fn retrieval_for(target: &crate::workspace_target::WorkspaceTarget) -> Retrieval {
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    {
        crate::retrieval_wiring::backend_for(&target.root, &target.identity.group)
    }
    #[cfg(not(any(feature = "memory", feature = "documents", feature = "code-search")))]
    {
        let _ = target;
        crate::retrieval_wiring::backend()
    }
}

/// The target the ids name, as the worker's `anyhow` result.
fn workspace_target(
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
) -> anyhow::Result<crate::workspace_target::WorkspaceTarget> {
    crate::workspace_target::WorkspaceTarget::with_ids(root, workspace_id, group_id)
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

/// Forward the whole pass to the daemon, the workspace's writer: one working-tree rescan that
/// embeds, which the daemon schedules beside its other work.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn via_daemon(root: &Path, workspace_id: Option<&str>, group_id: Option<&str>) -> anyhow::Result<WorkerReport> {
    super::rescan::rescan_via_daemon(root, workspace_id, group_id, None, true)
        .context("forward the embedding pass to the daemon")?;
    Ok(WorkerReport {
        whole_pass: true,
        daemon: true,
        ..WorkerReport::default()
    })
}

#[cfg(not(all(feature = "comms", any(unix, windows))))]
fn via_daemon(_root: &Path, _workspace_id: Option<&str>, _group_id: Option<&str>) -> anyhow::Result<WorkerReport> {
    anyhow::bail!("no daemon in this build")
}

/// The embedding pass in this process, with `retrieval`'s embedder. The worker's body, and the
/// seam a test drives with a stand-in embedder.
pub fn run_local(root: &Path, config: &Config, retrieval: Retrieval) -> anyhow::Result<WorkerReport> {
    run_local_with_ids(root, None, None, config, retrieval)
}

/// [`run_local`] under the caller's workspace and group ids.
pub fn run_local_with_ids(
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    config: &Config,
    retrieval: Retrieval,
) -> anyhow::Result<WorkerReport> {
    let target = workspace_target(root, workspace_id, group_id)?;
    run_local_target(&target, config, retrieval)
}

/// The embedding pass in this process over `target`'s store, with `retrieval`'s embedder.
fn run_local_target(
    target: &crate::workspace_target::WorkspaceTarget,
    config: &Config,
    retrieval: Retrieval,
) -> anyhow::Result<WorkerReport> {
    let asks = Asks::of_target(target);
    let mut report = WorkerReport::default();
    #[cfg(feature = "documents")]
    if !embed_owed_documents(target, config, retrieval.clone(), &asks, &mut report)? {
        report.stopped = true;
        return Ok(report);
    }
    let Some(mut store) = open_writer(target, &asks)? else {
        report.stopped = true;
        return Ok(report);
    };
    let owed_left = owed_documents(&store);
    if !(code_embedding_on(config) || policy_changed(&store, config) || owed_left > 0) {
        crate::embed_progress::clear(&target.cache_dir());
        return Ok(report);
    }
    report.whole_pass = true;
    loop {
        let cancel = ScanCancel::new();
        let yielded = {
            let _poll = YieldPoll::start(asks.clone(), cancel.clone());
            crate::scanner::scan_with_observer(
                &target.root,
                &mut store,
                config,
                ScanSource::WorkingTree,
                EmbedMode::Inline,
                &cancel,
                &mut NullObserver,
                retrieval.clone(),
            )
            .context("the background working-tree embedding pass")?
            .cancelled
        };
        if !yielded {
            break;
        }
        drop(store);
        store = match open_writer(target, &asks)? {
            Some(store) => store,
            None => {
                report.stopped = true;
                return Ok(report);
            }
        };
    }
    report.documents_owed = owed_documents(&store);
    Ok(report)
}

/// Embed the owed documents batch by batch. `false` when a long-lived writer took the lock.
#[cfg(feature = "documents")]
fn embed_owed_documents(
    target: &crate::workspace_target::WorkspaceTarget,
    config: &Config,
    retrieval: Retrieval,
    asks: &Asks,
    report: &mut WorkerReport,
) -> anyhow::Result<bool> {
    let settled = std::sync::atomic::AtomicUsize::new(0);
    let mut reporter = None;
    loop {
        let Some(mut store) = open_writer(target, asks)? else {
            return Ok(false);
        };
        let owed = reachable_owed_documents(&target.root, &store);
        let reporter = reporter.get_or_insert_with(|| {
            crate::embed_progress::EmbedReporter::begin(target.cache_dir(), owed.len(), &settled)
        });
        if owed.is_empty() {
            return Ok(true);
        }
        let batch = &owed[..owed.len().min(BATCH_DOCUMENTS)];
        let cancel = ScanCancel::new();
        let yielded = {
            let _poll = YieldPoll::start(asks.clone(), cancel.clone());
            crate::scanner::scan_paths_with_observer(
                &target.root,
                &mut store,
                config,
                batch,
                EmbedMode::Inline,
                &cancel,
                &mut NullObserver,
                retrieval.clone(),
            )
            .context("a background document embedding batch")?
            .cancelled
        };
        let still_owed: std::collections::HashSet<PathBuf> =
            reachable_owed_documents(&target.root, &store).into_iter().collect();
        drop(store);
        let paid = batch.iter().filter(|path| !still_owed.contains(*path)).count();
        report.documents_settled += paid;
        settled.store(report.documents_settled, Ordering::Relaxed);
        reporter.report();
        // A batch that settled nothing without being asked to stop cannot be paid by another one:
        // the whole pass after the batches gets what is left.
        if paid == 0 && !yielded {
            return Ok(true);
        }
    }
}

/// The owed documents a scoped scan can reach: in the working tree and still on disk, in path order.
#[cfg(feature = "documents")]
fn reachable_owed_documents(root: &Path, store: &Store) -> Vec<PathBuf> {
    crate::embed_progress::owed_doc_paths(store)
        .into_iter()
        .filter(|rel| !rel.is_external())
        .map(|rel| root.join(rel.to_path_buf()))
        .filter(|abs| abs.is_file())
        .collect()
}

fn owed_documents(store: &Store) -> usize {
    #[cfg(feature = "documents")]
    return crate::embed_progress::owed_doc_paths(store).len();
    #[cfg(not(feature = "documents"))]
    {
        let _ = store;
        0
    }
}

/// Open the working view for the worker. Waits while a writer asks for the lock or a one-shot
/// command holds it; `None` once a long-lived writer holds it, or after [`CONTENDED_GIVE_UP`].
fn open_writer(target: &crate::workspace_target::WorkspaceTarget, asks: &Asks) -> anyhow::Result<Option<Store>> {
    take_writer(asks, || {
        Store::open_with_identity(
            &target.root,
            VIEW_WORKING,
            LockHolder::EmbedWorker,
            target.identity.clone(),
        )
    })
    .context("open the store for the embedding worker")
}

/// `open` the store or its lock as the worker, as [`open_writer`] waits for it.
fn take_writer<T>(asks: &Asks, open: impl Fn() -> Result<T, StoreError>) -> Result<Option<T>, StoreError> {
    let started = Instant::now();
    loop {
        if !asks.root.is_dir() {
            tracing::info!(root = %asks.root.display(), "the workspace is gone; ending the background pass");
            return Ok(None);
        }
        asks.wait_while_asked();
        match open() {
            Ok(held) => return Ok(Some(held)),
            Err(error) if error.is_lock_contention() => {
                if held_by_long_lived_writer(&asks.workspace) || started.elapsed() >= CONTENDED_GIVE_UP {
                    tracing::info!(%error, "the store is held by another writer; leaving the background pass to it");
                    return Ok(None);
                }
                std::thread::sleep(CONTENDED_RETRY);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether the store lock of `basemind_dir` is held by a writer that keeps the index fresh itself.
fn held_by_long_lived_writer(basemind_dir: &Path) -> bool {
    let WriterProbe::Held { holder: Some(meta) } = crate::store::probe_writer_lock(basemind_dir) else {
        return false;
    };
    [LockHolder::Serve, LockHolder::Watch, LockHolder::Daemon]
        .iter()
        .any(|holder| holder.command() == meta.command)
}

/// The two locks a store open takes, each of which a writer may ask the worker to give up: the
/// workspace's and its repository group's.
#[derive(Clone, Debug)]
struct Asks {
    root: PathBuf,
    workspace: PathBuf,
    group: PathBuf,
}

impl Asks {
    /// The root's default locks, for a test that drives the worker without ids.
    #[cfg(test)]
    fn of(root: &Path) -> Self {
        Self::of_target(
            &crate::workspace_target::WorkspaceTarget::with_ids(root, None, None).expect("the default identity"),
        )
    }

    fn of_target(target: &crate::workspace_target::WorkspaceTarget) -> Self {
        Self {
            root: target.root.clone(),
            workspace: target.cache_dir(),
            group: target.group_dir(),
        }
    }

    fn asked(&self) -> bool {
        crate::store_lock::embed_yield::requested(&self.workspace)
            || crate::store_lock::embed_yield::requested(&self.group)
    }

    fn wait_while_asked(&self) {
        while self.asked() && self.root.is_dir() {
            std::thread::sleep(YIELD_POLL);
        }
    }
}

/// Trips a pass's cancel token once a writer asks for the lock, so the pass stops at the next file
/// boundary with what it completed committed. Stops polling when dropped.
struct YieldPoll {
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl YieldPoll {
    fn start(asks: Asks, cancel: ScanCancel) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let watching = Arc::clone(&done);
        let thread = std::thread::Builder::new()
            .name("bm-embed-yield".to_string())
            .spawn(crate::spans::carry(move || {
                while !watching.load(Ordering::Relaxed) {
                    if asks.asked() {
                        cancel.cancel();
                        return;
                    }
                    std::thread::sleep(YIELD_POLL);
                }
            }))
            .map_err(
                |error| tracing::warn!(%error, "no yield poll: the pass runs to its end before a writer gets the lock"),
            )
            .ok();
        Self { done, thread }
    }
}

impl Drop for YieldPoll {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Run the worker at a lower CPU priority than the scans and queries beside it.
#[cfg(unix)]
fn lower_priority() {
    // SAFETY: `setpriority` takes only integers and changes this process's own nice value.
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, BACKGROUND_NICE) };
    if rc != 0 {
        tracing::debug!(error = %std::io::Error::last_os_error(), "could not lower the embedding worker's priority");
    }
}

#[cfg(not(unix))]
fn lower_priority() {}

#[path = "embed_worker_history.rs"]
pub mod history;

#[cfg(test)]
#[path = "embed_worker_tests.rs"]
mod tests;
