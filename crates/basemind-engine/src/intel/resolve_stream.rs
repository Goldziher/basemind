//! Resolve warm-up: per-file resolution that runs while the primary scan is still extracting.
//!
//! A cold scan used to run its phases strictly one after another: extract kept roughly two thirds of
//! the cores busy, then the resolve pass (`resolve_pass`) started and spent most of its time building
//! stack graphs, file by file. Resolving one file reads nothing but that file ([`resolve_file`] is a
//! pure function of its bytes, language, `precise` switch and dialect), so it does not have to wait for
//! the other files: it only has to wait for its own extraction to say which content it holds.
//!
//! ## What streams, and what does not
//!
//! The warm-up streams **only the content-addressed per-file stage**. As the drive absorbs a chunk, each
//! file that was just (re)extracted is offered here; a few worker threads resolve it and store the
//! result in the per-file cache ([`crate::intel::resolve_cache`]) under the key the pass itself would
//! use. Nothing else moves: no resolved row is staged, no probe row written, no join run, and the
//! resolve decision (`skipped`, `incremental` or `wholesale`, with its recorded inputs and stamps) is
//! taken exactly as before, from the finished scan. The pass that follows is unchanged; it finds the
//! warmed files in the cache and skips their engines. A wholesale or unbounded-input pass therefore
//! behaves exactly as it did, minus the compute it no longer repeats, and a pass that ends up
//! `skipped` has wasted at most the warm-up of files that did change.
//!
//! That is why the streamed result equals the sequential one by construction: the pass reads the
//! cache through the same key, and a cache entry is the output of the same function over the same bytes.
//!
//! ## Why it is safe to run beside extract
//!
//! - **The bytes are the extracted bytes.** The offered content hash is the one the extractor stored. The
//!   worker reads the file and hashes it again; a file edited in between no longer matches and is left
//!   to the pass, so facts of other bytes are never stored under that hash.
//! - **Memory is bounded in source bytes.** Resolution memory follows source size, so every bound is
//!   in bytes ([`WarmLimits`]): the queue holds a capped number of source bytes and a file that does
//!   not fit is not queued (the pass resolves it later); a file over the size cap is never warmed,
//!   because the pass resolves it alone with the whole stack-graph budget; and the files resolving at
//!   once across the threads hold at most a capped number of source bytes. Each worker also passes the
//!   process footprint gate before a file, and skips the file, rather than waiting it out, when the
//!   process stays over its ceiling; the stack-graph admission budget bounds the resolutions in flight
//!   across the warm-up and the pass alike, and the drive governor sees the warm-up's memory in the
//!   same footprint it samples. Facts are written to the cache and dropped at once: the warm-up keeps
//!   no copy, and each thread hands its freed pages back to the OS after every
//!   [`RELEASE_EVERY_BYTES`] of source it resolved, so a thread's allocator heap does not hold its
//!   high-water mark through the rest of the extract phase.
//! - **Cancellation and failure only lose work.** A cancelled scan, a closed queue or a failed blob
//!   write leaves the file uncached, which is the state the pass starts from anyway.
//! - **The warm-up is bounded in time.** [`ResolveWarmer::finish`] closes the queue and waits for what is
//!   queued before the resolve phase begins, so the pass never races a writer of the blobs it reads.
//!
//! Files that were not re-extracted are not offered: in a rescan almost every file is unchanged and
//! cached, and decoding each one's blob here would cost more than it saves.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

use parking_lot::Mutex;

use crate::backpressure::{AdmitOutcome, FootprintGate};
use crate::config::MaxFootprint;
use crate::intel::resolve_cache::{CacheKey, Outcome, resolve_cached};
use crate::intel::resolve_pass::resolve_source;
use crate::intel::resolve_stream_budget::{InFlightBudget, QueuedBytes, RELEASE_EVERY_BYTES, ReleaseMeter, WarmLimits};
use crate::lang::LangId;
use crate::scanner::ScanCancel;
use crate::scanner_file::SCANNER_STACK_SIZE;
use crate::scanner_lanes::{LANE_RESOLVE_WARM, contain_panic};
use crate::spans;
use crate::store::Store;
use crate::store_blob::ResolvedBlobHandle;

/// One warm-up thread per this many scan workers: the share of the cores the extract phase leaves
/// idle.
const WARM_WORKER_DIVISOR: usize = 3;

/// Backstop on the descriptors the channel holds; the byte bound ([`WarmLimits::queue_bytes`]) is the
/// one that binds, since a file takes at least a byte of it.
const WARM_QUEUE_DESCRIPTORS: usize = 1 << 17;

/// One file whose content was just extracted.
struct Job {
    rel: String,
    hash_hex: String,
    lang: LangId,
    /// Source bytes, as the extractor read them: what the queue and the in-flight bounds count.
    size_bytes: u64,
}

/// Counters of one warm-up, shared by its threads.
#[derive(Default)]
struct Shared {
    /// Set to drop the queued work instead of doing it.
    abandon: AtomicBool,
    /// Milliseconds on the process clock until which jobs are left to the pass without waiting,
    /// set when one waited for headroom in vain.
    hold_until_ms: AtomicU64,
    offered: AtomicUsize,
    /// Not queued: the queue was full or already closed.
    dropped: AtomicUsize,
    /// Source bytes waiting in the queue.
    queued: QueuedBytes,
    /// Left to the pass: over the footprint ceiling, over the size cap, or the file changed after
    /// extraction.
    skipped: AtomicUsize,
    /// Resolved and stored by the warm-up.
    warmed: AtomicUsize,
    /// Found already cached.
    cached: AtomicUsize,
}

/// What a finished warm-up did, for the log.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WarmReport {
    pub(crate) offered: usize,
    pub(crate) dropped: usize,
    pub(crate) skipped: usize,
    pub(crate) warmed: usize,
    pub(crate) cached: usize,
}

/// The warm-up threads of one scan and the queue that feeds them.
pub(crate) struct ResolveWarmer {
    queue: Option<SyncSender<Job>>,
    workers: Vec<JoinHandle<()>>,
    shared: Arc<Shared>,
    limits: WarmLimits,
}

/// Everything a warm-up thread needs, none of it borrowed from the store.
struct Worker {
    root: PathBuf,
    precise: bool,
    footprint: MaxFootprint,
    /// The engine's memory probe, captured on the scan thread; a warm-up thread starts outside the
    /// engine's scope and builds its gate over this (ADR-0050 decision 7).
    probe: std::sync::Arc<dyn crate::memory_probe::MemoryProbe>,
    /// The engine's events sink, captured beside the probe for the same reason: a warm-up thread's
    /// admission gate reports to the engine that opened the scan.
    events: crate::events::Sink,
    blobs: ResolvedBlobHandle,
    shared: Arc<Shared>,
    in_flight: InFlightBudget,
    released: ReleaseMeter,
    cancel: ScanCancel,
    parent: tracing::Span,
}

/// How many warm-up threads go with a scan pool of `scan_workers`.
fn warm_threads(scan_workers: usize) -> usize {
    (scan_workers / WARM_WORKER_DIVISOR).max(1)
}

impl ResolveWarmer {
    /// Start warming for a working-tree scan of `root` over `store`, beside a scan pool of
    /// `scan_workers` threads. `None` when there is nothing to warm for: the store has no index to
    /// resolve into (the pass would be a no-op), no resolution engine is built in, or no thread could
    /// be started.
    pub(crate) fn start(
        root: &Path,
        store: &Store,
        precise: bool,
        footprint: MaxFootprint,
        scan_workers: usize,
        cancel: &ScanCancel,
        events: &crate::events::Sink,
    ) -> Option<Self> {
        Self::start_with(
            root,
            store,
            precise,
            footprint,
            scan_workers,
            cancel,
            events,
            WarmLimits::DEFAULT,
        )
    }

    /// [`start`](Self::start) under explicit `limits`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_with(
        root: &Path,
        store: &Store,
        precise: bool,
        footprint: MaxFootprint,
        scan_workers: usize,
        cancel: &ScanCancel,
        events: &crate::events::Sink,
        limits: WarmLimits,
    ) -> Option<Self> {
        if !cfg!(any(feature = "code-intel-js", feature = "code-intel-stack")) || store.index_db.is_none() {
            return None;
        }
        // A diagnostic switch for measuring a scan without the warm-up.
        if !crate::config::engine::with(|config| config.resolve_warm) {
            return None;
        }
        #[cfg(feature = "code-intel-stack")]
        crate::intel::resolve::configure_stack_budget(crate::memory_probe::scan_gate(footprint).limit_mb());
        let probe = crate::memory_probe::current_probe();
        let (queue, receiver) = sync_channel(WARM_QUEUE_DESCRIPTORS);
        let receiver = Arc::new(Mutex::new(receiver));
        let shared = Arc::new(Shared::default());
        let worker = Arc::new(Worker {
            root: root.to_path_buf(),
            precise,
            footprint,
            probe,
            events: events.clone(),
            blobs: store.resolved_blob_handle(),
            shared: shared.clone(),
            in_flight: InFlightBudget::new(limits.in_flight_bytes),
            released: ReleaseMeter::default(),
            cancel: cancel.clone(),
            parent: tracing::Span::current(),
        });
        let workers: Vec<JoinHandle<()>> = (0..warm_threads(scan_workers))
            .filter_map(|index| spawn_worker(index, worker.clone(), receiver.clone()))
            .collect();
        if workers.is_empty() {
            return None;
        }
        Some(Self {
            queue: Some(queue),
            workers,
            shared,
            limits,
        })
    }

    /// Offer a file of `size_bytes` the drive has just absorbed. Only a re-extracted file of a
    /// language with a resolution engine is queued; a file over the size cap is left to the pass, and
    /// one that would take the queue past its byte bound is dropped.
    pub(crate) fn offer(&self, rel: &str, hash_hex: &str, language: &str, size_bytes: u64) {
        if !crate::intel::resolve::supports(language) {
            return;
        }
        let (Some(queue), Some(lang)) = (self.queue.as_ref(), crate::lang::intern(language)) else {
            return;
        };
        self.shared.offered.fetch_add(1, Ordering::Relaxed);
        if size_bytes > self.limits.max_file_bytes {
            self.shared.skipped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if !self.shared.queued.try_reserve(size_bytes, self.limits.queue_bytes) {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let job = Job {
            rel: rel.to_string(),
            hash_hex: hash_hex.to_string(),
            lang,
            size_bytes,
        };
        if queue.try_send(job).is_err() {
            self.shared.queued.release(size_bytes);
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Close the queue, let the threads finish what is queued and report what they did. Call before
    /// the resolve pass reads the cache.
    pub(crate) fn finish(mut self) -> WarmReport {
        self.close(false)
    }

    fn close(&mut self, abandon: bool) -> WarmReport {
        if abandon {
            self.shared.abandon.store(true, Ordering::Relaxed);
        }
        self.queue = None;
        for worker in self.workers.drain(..) {
            if worker.join().is_err() {
                tracing::warn!("resolve warm-up: a thread ended abnormally; its files are left to the resolve pass");
            }
        }
        let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
        WarmReport {
            offered: count(&self.shared.offered),
            dropped: count(&self.shared.dropped),
            skipped: count(&self.shared.skipped),
            warmed: count(&self.shared.warmed),
            cached: count(&self.shared.cached),
        }
    }
}

impl Drop for ResolveWarmer {
    /// A scan that leaves early abandons the queued work rather than waiting for it.
    fn drop(&mut self) {
        if !self.workers.is_empty() {
            self.close(true);
        }
    }
}

fn spawn_worker(index: usize, worker: Arc<Worker>, receiver: Arc<Mutex<Receiver<Job>>>) -> Option<JoinHandle<()>> {
    let spawned = std::thread::Builder::new()
        .name(format!("bm-resolve-warm-{index}"))
        .stack_size(SCANNER_STACK_SIZE)
        .spawn(move || worker.run(&receiver));
    match spawned {
        Ok(handle) => Some(handle),
        Err(error) => {
            tracing::warn!(%error, "resolve warm-up: could not start a thread");
            None
        }
    }
}

impl Worker {
    /// Take jobs until the queue is closed and empty.
    fn run(&self, receiver: &Mutex<Receiver<Job>>) {
        let _in_scan = self.parent.clone().entered();
        let gate = crate::memory_probe::footprint_gate(self.footprint, std::sync::Arc::clone(&self.probe))
            .with_events(self.events.clone());
        let rss_ceiling = warm_rss_ceiling_bytes(gate.limit_mb());
        loop {
            let next = receiver.lock().recv();
            let Ok(job) = next else {
                return;
            };
            self.shared.queued.release(job.size_bytes);
            if self.abandoned() {
                continue;
            }
            if !admitted(&gate, &self.shared.abandon) {
                self.shared.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if !wait_for_headroom(
                &SystemEnv,
                rss_ceiling,
                &self.shared.abandon,
                &self.shared.hold_until_ms,
            ) {
                self.shared.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let _lane = spans::scan_lane(LANE_RESOLVE_WARM).entered();
            let in_flight = self.in_flight.acquire(job.size_bytes);
            // The wait for the in-flight budget can outlast a cancellation or an abandon.
            if self.abandoned() {
                continue;
            }
            // A panic must not take the thread, and with it the rest of the queue, down. ~keep
            if contain_panic(|| self.warm(&job)).is_err() {
                self.shared.skipped.fetch_add(1, Ordering::Relaxed);
            }
            drop(in_flight);
            if self.released.note(job.size_bytes, RELEASE_EVERY_BYTES) {
                crate::allocator::release_unused_memory();
            }
        }
    }

    /// Whether the scan was cancelled or the queued work was abandoned.
    fn abandoned(&self) -> bool {
        self.shared.abandon.load(Ordering::Relaxed) || self.cancel.is_cancelled()
    }

    /// Resolve one file through the cache, as the pass would, and drop the result.
    fn warm(&self, job: &Job) {
        let abs = self.root.join(&job.rel);
        let key = CacheKey::new(
            &job.hash_hex,
            job.lang,
            self.precise,
            abs.extension().and_then(|ext| ext.to_str()),
        );
        let (facts, outcome) = resolve_cached(&self.blobs, &key, || {
            resolve_source(
                &abs,
                &job.rel,
                job.lang,
                self.precise,
                Some(&job.hash_hex),
                &crate::intel::file_resolver::BUILT_IN,
            )
        });
        let stored = facts.is_some();
        drop(facts);
        let counter = match (outcome, stored) {
            (Outcome::Hit, _) => &self.shared.cached,
            (Outcome::Miss, true) => &self.shared.warmed,
            (Outcome::Miss, false) => &self.shared.skipped,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the process is under its footprint ceiling for this file. The warm-up is optional work,
/// so unlike the passes it never takes the gate's guaranteed-progress admission: a file that would
/// only be admitted by waiting out the ceiling is left to the pass. A wait that outlasts the
/// ceiling sets `abandon`, so the rest of the queue is skipped at once instead of each job waiting
/// out the ceiling in turn.
fn admitted<S: Fn() -> Option<u64>>(gate: &FootprintGate<S>, abandon: &AtomicBool) -> bool {
    let admitted = matches!(
        gate.admit(),
        AdmitOutcome::Disabled | AdmitOutcome::Unavailable | AdmitOutcome::Clear | AdmitOutcome::Throttled
    );
    if !admitted {
        abandon.store(true, Ordering::Relaxed);
    }
    admitted
}

/// Resident set above which the warm-up holds its next job when no footprint ceiling is known. The
/// warm-up is an optimisation: a scan whose extract phase is already large must not grow by the
/// stack graphs of the files resolving beside it, whatever the footprint ceiling allows.
pub(crate) const WARM_RSS_CEILING_BYTES: u64 = 3 << 30;

/// Smallest resident-set ceiling a configured footprint may yield, so a tiny setting does not stop
/// the warm-up from ever starting.
const MIN_WARM_RSS_CEILING_BYTES: u64 = 256 << 20;

/// The warm-up's share of the footprint ceiling, as `numerator / denominator`: with the 8 GiB an
/// auto ceiling commonly yields, 3/8 is the default [`WARM_RSS_CEILING_BYTES`].
const WARM_RSS_SHARE: (u64, u64) = (3, 8);

/// The resident-set ceiling for a footprint ceiling of `limit_mb` MiB: [`WARM_RSS_SHARE`] of it,
/// between [`MIN_WARM_RSS_CEILING_BYTES`] and [`WARM_RSS_CEILING_BYTES`]; the default when no
/// ceiling is known (`0`).
pub(crate) fn warm_rss_ceiling_bytes(limit_mb: u64) -> u64 {
    if limit_mb == 0 {
        return WARM_RSS_CEILING_BYTES;
    }
    let (numerator, denominator) = WARM_RSS_SHARE;
    (limit_mb.saturating_mul(1 << 20) / denominator)
        .saturating_mul(numerator)
        .clamp(MIN_WARM_RSS_CEILING_BYTES, WARM_RSS_CEILING_BYTES)
}

/// Longest a job waits for the resident set to fall under the warm-up ceiling before it is left to
/// the resolve pass.
const WARM_HEADROOM_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// How long every job is left to the pass, without waiting, after one waited in vain. Without it a
/// queue of thousands of jobs would each wait out [`WARM_HEADROOM_WAIT`] in turn.
const WARM_HOLD_MS: u64 = 1_000;

const WARM_HEADROOM_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// How long a resident-set reading is shared by the warm-up threads. Reading it is a syscall, and
/// one per job across every thread was a measurable share of a warm scan's system time.
const RSS_SHARE_MS: u64 = 20;

/// What the headroom wait reads and does, so a test can drive it with a clock it advances.
trait HeadroomEnv {
    /// The resident set in bytes, `None` when it cannot be read.
    fn rss(&self) -> Option<u64>;
    /// Milliseconds on a monotonic clock.
    fn now_ms(&self) -> u64;
    fn sleep(&self, duration: std::time::Duration);
    /// Hand freed pages back to the OS while waiting.
    fn release_memory(&self);
}

/// A resident-set reading shared by every warm-up thread for [`RSS_SHARE_MS`].
struct RssCache {
    /// Clock time of the reading plus one, so `0` means never read.
    at_ms: AtomicU64,
    bytes: AtomicU64,
}

impl RssCache {
    const UNREADABLE: u64 = u64::MAX;

    const fn new() -> Self {
        Self {
            at_ms: AtomicU64::new(0),
            bytes: AtomicU64::new(Self::UNREADABLE),
        }
    }

    /// The cached reading when it is under [`RSS_SHARE_MS`] old at `now_ms`, else `read()`, cached.
    /// The two words can tear across threads; both are advisory.
    fn get(&self, now_ms: u64, read: impl FnOnce() -> Option<u64>) -> Option<u64> {
        let at = self.at_ms.load(Ordering::Relaxed);
        if at != 0 && now_ms.saturating_sub(at - 1) < RSS_SHARE_MS {
            return Some(self.bytes.load(Ordering::Relaxed)).filter(|bytes| *bytes != Self::UNREADABLE);
        }
        let fresh = read();
        self.bytes.store(fresh.unwrap_or(Self::UNREADABLE), Ordering::Relaxed);
        self.at_ms.store(now_ms.saturating_add(1), Ordering::Relaxed);
        fresh
    }
}

static WARM_RSS: RssCache = RssCache::new();

/// The process itself: the real clock, the real resident set.
struct SystemEnv;

impl HeadroomEnv for SystemEnv {
    fn rss(&self) -> Option<u64> {
        WARM_RSS.get(self.now_ms(), crate::sysres::current_rss_bytes)
    }

    fn now_ms(&self) -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        u64::try_from(START.get_or_init(std::time::Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn sleep(&self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }

    fn release_memory(&self) {
        crate::allocator::release_unused_memory();
    }
}

/// Whether the resident set is under `ceiling`; true when it cannot be read.
fn rss_under(env: &impl HeadroomEnv, ceiling: u64) -> bool {
    env.rss().is_none_or(|bytes| bytes <= ceiling)
}

/// Wait, up to [`WARM_HEADROOM_WAIT`], until the resident set is under `ceiling`, handing freed
/// pages back while waiting. False when it stayed over (the other jobs then skip for
/// [`WARM_HOLD_MS`]) or the warm-up was abandoned.
fn wait_for_headroom(env: &impl HeadroomEnv, ceiling: u64, abandon: &AtomicBool, hold_until_ms: &AtomicU64) -> bool {
    if rss_under(env, ceiling) {
        return true;
    }
    if env.now_ms() < hold_until_ms.load(Ordering::Relaxed) {
        return false;
    }
    let wait_ms = u64::try_from(WARM_HEADROOM_WAIT.as_millis()).unwrap_or(u64::MAX);
    let deadline = env.now_ms().saturating_add(wait_ms);
    while !rss_under(env, ceiling) {
        if abandon.load(Ordering::Relaxed) || env.now_ms() >= deadline {
            hold_until_ms.store(env.now_ms().saturating_add(WARM_HOLD_MS), Ordering::Relaxed);
            return false;
        }
        env.release_memory();
        env.sleep(WARM_HEADROOM_POLL);
    }
    true
}

#[cfg(test)]
#[path = "resolve_stream_tests.rs"]
mod tests;
