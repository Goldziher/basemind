//! The primary scan's chunked drive loop, its memory governor, and the observer that replaced
//! `ScanReport.results`.
//!
//! ## What this module removes
//!
//! The scan used to be one `run_candidates` call over the whole corpus: every candidate's
//! [`FileResult`] — including its staged `FileEntry`, its pending document batch and its pending
//! code-chunk batch — was materialised into a single `Vec` and only then drained. Peak live
//! per-file state was therefore O(corpus), on a path (`WorkspacePool::rescan`) that discards every
//! one of those results. Issue #62 is what that costs.
//!
//! Here the candidates are driven through [`crate::chunk_drive`] in chunks: rayon still runs the
//! whole chunk in parallel, but a chunk's results are absorbed and dropped as soon as the chunk
//! finishes, so live `FileResult`s are O(two chunks). The next chunk starts while the previous one
//! finishes, so workers that run out of items (or wait on a closing index commit) at a chunk's tail
//! pick up the next chunk instead of idling; the changes the absorb owes the file map are queued,
//! because chunks read the map while they process, and made at the next quiet point: once the queue
//! holds [`MAX_QUEUED_OP_BYTES`] the drive launches no more chunks, finishes the ones in flight, and
//! applies the queue before it starts again. The queue is therefore O(bound), not O(corpus), and an
//! overlapped chunk is cut at `1 / OVERLAP_DEPTH` of the governor's chunk so the chunks in flight
//! together hold what one chunk held in a serial drive. What survives a chunk is only what the stale
//! purge and the post-barrier lanes genuinely need — path sets and metadata-only batch descriptors.
//!
//! ## Advisory at the leaves, actuating here
//!
//! [`crate::backpressure::FootprintGate`] parks a worker while the process is over its memory
//! ceiling and, after `DEFAULT_MAX_WAIT`, admits anyway. At a leaf (a single document extraction, a
//! single large-file parse) that is the only defensible policy: refusing would fail the scan, and
//! there is no smaller unit of work to fall back to.
//!
//! At the drive loop there *is* an alternative, so waiting out the gate here is not merely
//! observed, it is acted on: [`DriveGovernor`] halves the chunk size and the effective worker count
//! on every [`AdmitOutcome::WaitedOut`], and ratchets both back toward their baselines after
//! `RECOVERY_CLEAR_ADMITS` consecutive clear admits. A scan that cannot hold its ceiling therefore
//! converges on a narrower, slower pass instead of a dead one.
//!
//! ## Hard ceiling
//!
//! Everything above is best-effort: the gate admits anyway after `max_wait` to keep the scan moving.
//! `[resources] hard_footprint_percent` adds an opt-in invariant on top. Between chunks, a footprint
//! past that percentage of the ceiling cancels the pass through its [`ScanCancel`], which is the
//! cooperative stop a daemon drain uses: completed files stay committed, the stale purge is skipped
//! and the status sidecar records the scan as partial. [`ScanStats::footprint_ceiling_hit`] tells
//! the daemon to shed its hosted read stacks.
//!
//! The admit runs between chunks, holding no index batch and staging nothing — parking inside the
//! per-file Fjall staging would turn a memory problem into a liveness problem.

use std::cell::Cell;
use std::path::Path;

use crate::backpressure::{AdmitOutcome, FootprintGate};
use crate::chunk_drive::{ChunkPlan, Flow, OVERLAP_DEPTH, drive_epoch};
use crate::config::Config;
use crate::embed_progress::EmbedReporter;
use crate::intel::resolve_stream::ResolveWarmer;
use crate::scan_evidence::ScanBreadcrumb;
use crate::scanner::{FileResult, FileStatus, ScanCancel, ScanError, ScanSource, ScanStats};
use crate::scanner_file::{run_candidates, scan_pool};
use crate::scanner_filter::Filters;
use crate::store::Store;

/// Alias that's `PendingDocBatch` under the `documents` feature and `()` otherwise. Lets the drive
/// loop keep one signature while still carrying real values when the feature is on.
#[cfg(feature = "documents")]
pub type PendingDocBatchOpt = crate::scan_retrieval::PendingDocBatch;
#[cfg(not(feature = "documents"))]
pub type PendingDocBatchOpt = ();

/// Alias that's `PendingCodeBatch` under the `code-search` feature and `()` otherwise.
#[cfg(feature = "code-search")]
pub type PendingCodeBatchOpt = crate::scanner_code::PendingCodeBatch;
#[cfg(not(feature = "code-search"))]
pub type PendingCodeBatchOpt = ();

/// Where a scan's per-file outcomes go.
///
/// `ScanReport` used to carry a `Vec<FileResult>` that every caller paid for and only two ever
/// read. An observer moves that choice to the caller: `basemind scan` streams each line straight to
/// stdout, the MCP rescan projects paths out of it, and the daemon's `WorkspacePool::rescan` — the
/// path issue #62 was filed against — installs [`NullObserver`] and materialises nothing at all.
///
/// A result reaches the observer *after* its buffered payloads (the index entry, the document /
/// code batches) have been drained into the store, so an observer that retains results retains only
/// the path and the status.
pub trait ScanObserver {
    /// One file's outcome.
    fn on_file(&mut self, result: FileResult);

    /// End of one drive chunk; `live_results` is how many [`FileResult`]s that chunk held live at
    /// once. The bound this module exists to enforce is observable through exactly this hook.
    fn on_batch(&mut self, live_results: usize) {
        let _ = live_results;
    }

    /// `path` read as unchanged, but its index entry took a new stamp (a touch, a checkout, or a
    /// stamp that settled out of the racy window). Called before the path's [`on_file`](Self::on_file).
    fn on_restamp(&mut self, path: &str) {
        let _ = path;
    }
}

/// Drops every result. The right observer for any caller that reads only `ScanReport.stats`.
pub struct NullObserver;

impl ScanObserver for NullObserver {
    fn on_file(&mut self, _result: FileResult) {}
}

/// Retains every result, reproducing the old `ScanReport.results` for callers that genuinely want
/// the whole list (the watcher's per-batch rendering, tests). O(corpus) by construction — that is
/// the cost the trait exists to make explicit rather than universal.
#[derive(Debug, Default)]
pub struct CollectObserver {
    results: Vec<FileResult>,
}

impl CollectObserver {
    pub fn new() -> Self {
        Self::default()
    }

    /// The results collected so far.
    pub fn results(&self) -> &[FileResult] {
        &self.results
    }

    /// Take the collected results, leaving the observer empty.
    pub fn take(&mut self) -> Vec<FileResult> {
        std::mem::take(&mut self.results)
    }
}

impl ScanObserver for CollectObserver {
    fn on_file(&mut self, result: FileResult) {
        self.results.push(result);
    }
}

/// Forwards to `inner` and, at each chunk, records the files extracted so far in the pass's
/// breadcrumb: the count `index_status` and the statusline report as the scan's progress.
pub struct ProgressObserver<'a> {
    inner: &'a mut dyn ScanObserver,
    breadcrumb: Option<&'a mut ScanBreadcrumb>,
    embed: Option<EmbedReporter<'a>>,
    done: usize,
}

impl<'a> ProgressObserver<'a> {
    /// Wrap `inner`; with no breadcrumb (it could not be written) the count is kept but not recorded.
    pub(crate) fn new(inner: &'a mut dyn ScanObserver, breadcrumb: Option<&'a mut ScanBreadcrumb>) -> Self {
        Self {
            inner,
            breadcrumb,
            embed: None,
            done: 0,
        }
    }

    /// Also record, at each chunk, how many documents the pass has embedded so far.
    pub(crate) fn with_embed(mut self, embed: Option<EmbedReporter<'a>>) -> Self {
        self.embed = embed;
        self
    }
}

impl ScanObserver for ProgressObserver<'_> {
    fn on_file(&mut self, result: FileResult) {
        self.inner.on_file(result);
    }

    fn on_batch(&mut self, live_results: usize) {
        self.done += live_results;
        if let Some(breadcrumb) = self.breadcrumb.as_deref_mut() {
            breadcrumb.files_done(self.done);
        }
        if let Some(embed) = &self.embed {
            embed.report();
        }
        self.inner.on_batch(live_results);
    }
}

/// The partial-scan reason recorded when the footprint hard ceiling cancels a pass.
pub(crate) const FOOTPRINT_CEILING_REASON: &str = "footprint ceiling";

/// Consecutive clear admits before the governor widens one step back toward its baseline. Four is
/// long enough that a single lucky sample cannot undo a narrowing, short enough that a transient
/// spike (one oversized document, one embedding batch) does not cost the rest of the scan its
/// parallelism.
const RECOVERY_CLEAR_ADMITS: usize = 4;

/// Scan workers allowed while embedding inline: more than the embed pool can serve only queue chunk
/// data in memory.
const EMBED_PASS_MAX_WORKERS: usize = 2;

/// Workers one chunk may use, `0` for the whole pool. Inference serializes on the embed pool (two
/// threads by default), so extra scan workers in a pass that embeds only hold file and chunk data
/// while they wait their turn. A pass that cannot embed (no embedder compiled in, or neither tier
/// embeds) keeps every worker: capping it only slows parsing.
fn chunk_max_workers(governed: usize, pool_threads: usize, embed: crate::scanner::EmbedMode, config: &Config) -> usize {
    let max_workers = if governed >= pool_threads { 0 } else { governed };
    if !matches!(embed, crate::scanner::EmbedMode::Inline) || !pass_can_embed(config) {
        return max_workers;
    }
    match max_workers {
        0 => EMBED_PASS_MAX_WORKERS,
        n => n.min(EMBED_PASS_MAX_WORKERS),
    }
}

/// Whether an inline pass under `config` can run inference: a tier that embeds, compiled in.
fn pass_can_embed(config: &Config) -> bool {
    #[cfg(feature = "code-search")]
    if config.code_search.enabled && config.code_search.embed {
        return true;
    }
    #[cfg(feature = "documents")]
    if config.documents.enabled && config.documents.embed {
        return true;
    }
    let _ = config;
    false
}

/// Floor on the drive chunk, independent of the worker count: below this the serial absorb pass
/// dominates and the drive stops being a parallel scan at all.
const MIN_BASE_CHUNK_ITEMS: usize = 1024;

/// Chunk items per worker at the baseline. Enough work in flight that rayon can balance a chunk
/// whose files differ by orders of magnitude in parse cost.
const CHUNK_ITEMS_PER_WORKER: usize = 64;

/// The baseline chunk size for a pool of `workers` threads.
fn base_chunk_items(workers: usize) -> usize {
    MIN_BASE_CHUNK_ITEMS.max(workers.saturating_mul(CHUNK_ITEMS_PER_WORKER))
}

/// How the next chunk should be shaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrivePlan {
    /// Maximum candidates in the chunk.
    pub(crate) items: usize,
    /// Effective worker ceiling for the chunk. Equal to the pool size when unthrottled.
    pub(crate) workers: usize,
}

/// The actuating half of the memory ceiling: samples the footprint gate between chunks and turns a
/// sustained overshoot into a narrower chunk and fewer concurrent workers.
///
/// Generic over the gate's sampler so tests drive the over/under transition deterministically.
pub struct DriveGovernor<S = fn() -> Option<u64>>
where
    S: Fn() -> Option<u64>,
{
    gate: FootprintGate<S>,
    base_items: usize,
    base_workers: usize,
    items: usize,
    workers: usize,
    clear_streak: usize,
}

impl<S> DriveGovernor<S>
where
    S: Fn() -> Option<u64>,
{
    /// Whether the process is past the hard ceiling, in which case the drive must stop.
    pub(crate) fn breaches_hard_ceiling(&self) -> bool {
        self.gate.breaches_hard_ceiling()
    }

    /// A governor over `gate`, baselined at `base_items` candidates per chunk across `base_workers`
    /// pool threads.
    pub(crate) fn with_gate(gate: FootprintGate<S>, base_items: usize, base_workers: usize) -> Self {
        let base_items = base_items.max(1);
        let base_workers = base_workers.max(1);
        Self {
            gate,
            base_items,
            base_workers,
            items: base_items,
            workers: base_workers,
            clear_streak: 0,
        }
    }

    /// Admit the next chunk, returning its shape.
    ///
    /// `WaitedOut` — the gate gave up waiting and admitted anyway — is the only outcome that
    /// narrows: the process is over its ceiling and staying there, so the next chunk must be
    /// cheaper. `Throttled` (over, then under within the wait) holds steady: the gate already did
    /// its job and shrinking would pay parallelism for a spike that has passed. Everything else
    /// counts toward recovery.
    pub(crate) fn admit(&mut self) -> DrivePlan {
        match self.gate.admit() {
            AdmitOutcome::WaitedOut | AdmitOutcome::Serialized => self.narrow(),
            AdmitOutcome::Throttled => self.clear_streak = 0,
            AdmitOutcome::Clear | AdmitOutcome::Disabled | AdmitOutcome::Unavailable => self.widen(),
        }
        DrivePlan {
            items: self.items,
            workers: self.workers,
        }
    }

    fn narrow(&mut self) {
        self.items = (self.items / 2).max(1);
        self.workers = (self.workers / 2).max(1);
        self.clear_streak = 0;
        tracing::warn!(
            chunk_items = self.items,
            workers = self.workers,
            "scan over its memory ceiling for the full admit wait; narrowing the drive chunk"
        );
    }

    fn widen(&mut self) {
        if self.items >= self.base_items && self.workers >= self.base_workers {
            return;
        }
        self.clear_streak += 1;
        if self.clear_streak < RECOVERY_CLEAR_ADMITS {
            return;
        }
        self.clear_streak = 0;
        self.items = self.items.saturating_mul(2).min(self.base_items);
        self.workers = self.workers.saturating_mul(2).min(self.base_workers);
    }
}

/// The parts of a scan invocation the drive loop needs but never mutates.
pub struct ScanDrive<'a> {
    pub(crate) root: &'a Path,
    pub(crate) filters: &'a Filters,
    pub(crate) source: &'a ScanSource,
    pub(crate) config: &'a Config,
    pub(crate) scope: &'a str,
    pub(crate) embed: crate::scanner::EmbedMode,
    pub(crate) cancel: &'a ScanCancel,
    /// The engine's sink for progress, degraded files and admission waits, or the process default.
    pub(crate) events: crate::events::Sink,
    /// Resolves each re-extracted file while the drive is still running, when the pass has a
    /// resolve phase to feed (see [`crate::intel::resolve_stream`]).
    pub(crate) warmer: Option<&'a ResolveWarmer>,
}

/// What the drive loop hands back: the deferred batch descriptors, plus the path sets the stale
/// purge derives from. Every field is a *projection* of the per-file results — no field can hold a
/// `FileResult`, which is what keeps the O(corpus) part unrepresentable past a chunk boundary.
#[derive(Default)]
pub struct DriveOutcome {
    pub(crate) doc_batches: Vec<PendingDocBatchOpt>,
    pub(crate) code_batches: Vec<PendingCodeBatchOpt>,
    /// Paths this pass indexed or confirmed unchanged; anything in the file map and not here is
    /// stale.
    pub(crate) seen: ahash::AHashSet<String>,
    /// The document-tier counterpart of `seen`.
    #[cfg(feature = "documents")]
    pub(crate) doc_seen: ahash::AHashSet<String>,
}

/// Estimated bytes of queued [`StoreOp`]s at which the drive quiesces to apply them. A file's ops
/// weigh a few hundred bytes, so this is tens of thousands of files, a few chunks' worth at the
/// baseline: the drain it costs is a tail's idle time every few chunks, not every chunk.
const MAX_QUEUED_OP_BYTES: usize = 8 << 20;

/// A change to the file map that the absorb pass owes the [`Store`] but cannot make while chunks
/// are still processing against it. Applied in order, when the drive quiesces or stops.
enum StoreOp {
    Upsert(String, crate::store::FileEntry),
    #[cfg(feature = "documents")]
    RemoveDocTombstone(String),
    #[cfg(feature = "documents")]
    UpsertDocTombstone(String, crate::store_doc_tombstone::DocTombstone),
    #[cfg(feature = "documents")]
    UpsertDoc(String, crate::store::DocEntry),
    #[cfg(feature = "documents")]
    OweDoc(String),
    #[cfg(feature = "documents")]
    SettleDoc(String),
    #[cfg(feature = "code-search")]
    OweCode(String),
    #[cfg(feature = "code-search")]
    SettleCode(String),
}

impl StoreOp {
    /// Estimated bytes this op holds while queued: its own size and the strings it owns.
    fn weight(&self) -> usize {
        let owned = match self {
            Self::Upsert(path, entry) => path.len() + entry.hash_hex.len() + entry.language.len(),
            #[cfg(feature = "documents")]
            Self::UpsertDoc(path, entry) => {
                path.len() + entry.hash_hex.len() + entry.embedding_preset.len() + entry.config_digest.len()
            }
            #[cfg(feature = "documents")]
            Self::UpsertDocTombstone(path, _) => path.len(),
            #[cfg(feature = "documents")]
            Self::RemoveDocTombstone(path) | Self::OweDoc(path) | Self::SettleDoc(path) => path.len(),
            #[cfg(feature = "code-search")]
            Self::OweCode(path) | Self::SettleCode(path) => path.len(),
        };
        std::mem::size_of::<Self>() + owned
    }
}

/// Apply an epoch's queued changes, then call `release` once so the allocator hands the pages the
/// epoch freed back to the OS before the next one starts. An epoch that queued nothing (the final
/// no-op) releases nothing, and `release` runs per epoch, never per chunk.
fn finish_epoch(store: &mut Store, ops: Vec<StoreOp>, release: impl FnOnce()) {
    let applied = !ops.is_empty();
    apply_store_ops(store, ops);
    if applied {
        release();
    }
}

/// Hand freed pages back to the OS from the calling thread and from every worker of `pool`. A
/// worker's freed extraction buffers stay in its own allocator heap until that thread collects, so
/// collecting on the drive thread alone leaves them behind.
fn release_epoch_memory(pool: &rayon::ThreadPool) {
    pool.broadcast(|_| crate::allocator::release_unused_memory());
    crate::allocator::release_unused_memory();
}

/// Make the changes the absorb pass queued, in the order it queued them.
fn apply_store_ops(store: &mut Store, ops: Vec<StoreOp>) {
    for op in ops {
        match op {
            StoreOp::Upsert(path, entry) => store.upsert(path, entry),
            #[cfg(feature = "documents")]
            StoreOp::RemoveDocTombstone(path) => {
                store.remove_doc_tombstone(&path);
            }
            #[cfg(feature = "documents")]
            StoreOp::UpsertDocTombstone(path, tombstone) => store.upsert_doc_tombstone(path, tombstone),
            #[cfg(feature = "documents")]
            StoreOp::UpsertDoc(path, entry) => store.upsert_doc(path, entry),
            #[cfg(feature = "documents")]
            StoreOp::OweDoc(path) => store.pending_vectors.owe_doc(&path),
            #[cfg(feature = "documents")]
            StoreOp::SettleDoc(path) => store.pending_vectors.settle_docs(&[path.as_str()]),
            #[cfg(feature = "code-search")]
            StoreOp::OweCode(path) => store.pending_vectors.owe_code(&path),
            #[cfg(feature = "code-search")]
            StoreOp::SettleCode(path) => store.pending_vectors.settle_code(&[path.as_str()]),
        }
    }
}

/// Everything the absorb pass touches. The store is only read here: chunks keep processing against
/// it while an earlier chunk is absorbed, so the changes the absorb owes it are queued in `ops`
/// until the drive quiesces.
struct DriveCtx<'a> {
    store: &'a Store,
    stats: &'a mut ScanStats,
    observer: &'a mut dyn ScanObserver,
    out: DriveOutcome,
    ops: Vec<StoreOp>,
    /// Estimated bytes of `ops`.
    op_bytes: usize,
    warmer: Option<&'a ResolveWarmer>,
}

impl DriveCtx<'_> {
    /// Queue `op` for the next quiet point.
    fn queue(&mut self, op: StoreOp) {
        self.op_bytes += op.weight();
        self.ops.push(op);
    }

    /// Whether the queue holds `max_bytes` or more, so the drive should stop to apply it.
    fn queue_is_full(&self, max_bytes: usize) -> bool {
        self.op_bytes >= max_bytes
    }
}

/// The items of one overlapped chunk for a governor chunk of `items`: the chunks in flight together
/// hold what one serial chunk held.
fn overlapped_items(items: usize) -> usize {
    (items / OVERLAP_DEPTH).max(1)
}

/// Drive `candidates` through the per-file pipeline in memory-bounded chunks.
///
/// Returns once every candidate has been processed, or early when `drive.cancel` trips — the
/// caller must then skip the stale purge, because the unprocessed candidates are missing from
/// [`DriveOutcome::seen`] and would be mistaken for deletions. Fails before any candidate is
/// processed when the scan worker pool cannot be built.
pub(crate) fn drive_scan(
    drive: &ScanDrive<'_>,
    candidates: &[String],
    store: &mut Store,
    stats: &mut ScanStats,
    observer: &mut dyn ScanObserver,
) -> Result<DriveOutcome, ScanError> {
    let pool = scan_pool(drive.config.resources.scan_threads)?;
    let pool_threads = pool.current_num_threads();
    let gate = crate::memory_probe::scan_gate(drive.config.resources.max_footprint_mb)
        .with_hard_percent(drive.config.resources.hard_footprint_percent)
        .with_events(drive.events.clone());
    drive_scan_governed(
        drive,
        candidates,
        store,
        stats,
        observer,
        DriveGovernor::with_gate(gate, base_chunk_items(pool_threads), pool_threads),
        &pool,
        MAX_QUEUED_OP_BYTES,
    )
}

/// [`drive_scan`] under a caller-built governor, so a test can stand in for the footprint source,
/// and a caller-chosen `max_queued_op_bytes`, the queue size at which the drive quiesces to apply it.
#[expect(
    clippy::too_many_arguments,
    reason = "the drive's inputs plus the two seams a test substitutes; a struct would only rename them"
)]
fn drive_scan_governed<S>(
    drive: &ScanDrive<'_>,
    candidates: &[String],
    store: &mut Store,
    stats: &mut ScanStats,
    observer: &mut dyn ScanObserver,
    mut governor: DriveGovernor<S>,
    pool: &rayon::ThreadPool,
    max_queued_op_bytes: usize,
) -> Result<DriveOutcome, ScanError>
where
    S: Fn() -> Option<u64>,
{
    let pool_threads = pool.current_num_threads();
    #[cfg(feature = "documents")]
    drive
        .filters
        .doc_phase
        .begin(std::time::Duration::from_secs(drive.filters.doc_phase_budget_secs));
    // A fatal index commit failure (disk full, poisoned handle) stops the drive like a cancel: every
    // later commit would fail too. Held as a handle clone because `ctx` borrows the store.
    let index_db = store.index_db.clone();
    // `stats` may already carry counts from earlier work; the summary reports only this drive's. ~keep
    #[cfg(feature = "documents")]
    let deferred_before = stats.docs_deferred;
    // Set by the plan closure, read after the drive: `ctx` is mutably borrowed while it runs. ~keep
    let ceiling_hit = Cell::new(false);
    let mut out = DriveOutcome::default();
    let mut start = 0usize;

    // Chunks are cut on count alone: a candidate's cost is not knowable before it is read, and the
    // bytes a chunk touches are held by at most one worker each, never by the chunk. A chunk that
    // leaves part of the pool idle (narrowed by the governor or capped for inline embedding) runs
    // alone, so the worker ceiling holds; otherwise the next chunk starts while it finishes. Each
    // epoch ends when the queued store changes are due, and they are applied before the next one.
    while start < candidates.len() {
        let shared: &Store = store;
        let mut ctx = DriveCtx {
            store: shared,
            stats: &mut *stats,
            observer: &mut *observer,
            out: std::mem::take(&mut out),
            ops: Vec::new(),
            op_bytes: 0,
            warmer: drive.warmer,
        };
        let epoch = drive_epoch(
            &candidates[start..],
            || {
                if !drive.cancel.is_cancelled() && governor.breaches_hard_ceiling() {
                    tracing::error!(
                        "process footprint past the hard ceiling; cancelling the scan, which stays partial"
                    );
                    ceiling_hit.set(true);
                    drive.cancel.cancel();
                }
                if drive.cancel.is_cancelled()
                    || index_db.as_ref().is_some_and(crate::index::IndexDb::has_fatal_fault)
                    || drive.filters.cap.as_ref().is_some_and(|cap| cap.is_hit())
                {
                    return None;
                }
                let plan = governor.admit();
                let max_workers = chunk_max_workers(plan.workers, pool_threads, drive.embed, drive.config);
                let overlap = max_workers == 0 || max_workers >= pool_threads;
                Some(ChunkPlan {
                    items: if overlap {
                        overlapped_items(plan.items)
                    } else {
                        plan.items
                    },
                    params: max_workers,
                    overlap,
                })
            },
            |chunk, max_workers| {
                run_candidates(
                    chunk,
                    drive.root,
                    drive.filters,
                    shared,
                    drive.source,
                    drive.config,
                    drive.scope,
                    drive.embed,
                    drive.cancel,
                    max_workers,
                    pool,
                )
            },
            |produced| {
                crate::scanner_events::report_chunk(
                    &drive.events,
                    store,
                    &produced,
                    ctx.stats.scanned,
                    candidates.len(),
                );
                apply_outcomes(&mut ctx, produced);
                if ctx.queue_is_full(max_queued_op_bytes) {
                    Flow::Quiesce
                } else {
                    Flow::Continue
                }
            },
        );
        let DriveCtx { out: drained, ops, .. } = ctx;
        out = drained;
        finish_epoch(store, ops, || release_epoch_memory(pool));
        start += epoch.consumed;
        if epoch.stopped {
            break;
        }
    }

    stats.footprint_ceiling_hit |= ceiling_hit.get();
    #[cfg(feature = "documents")]
    {
        stats.abandoned_extractions = drive.filters.retrieval.documents.abandoned_extractions();
        if stats.abandoned_extractions > 0 {
            tracing::warn!(
                abandoned_live = stats.abandoned_extractions,
                abandoned_cap = drive.config.documents.max_abandoned_extractions,
                "timed-out document extraction threads are still running"
            );
        }
        let deferred = stats.docs_deferred.saturating_sub(deferred_before);
        if let Some(summary) = deferral_summary(deferred, drive.filters.doc_phase_budget_secs) {
            tracing::warn!("{summary}");
        }
    }
    Ok(out)
}

/// The single end-of-phase line that replaces a warning per deferred document; `None` when nothing
/// was deferred. Per-file detail stays at debug level.
#[cfg(feature = "documents")]
fn deferral_summary(deferred: usize, phase_budget_secs: u64) -> Option<String> {
    (deferred > 0).then(|| {
        format!(
            "{deferred} documents deferred to the next scan (document-phase budget {phase_budget_secs}s \
             or abandoned-extraction cap reached; see [documents] phase_budget_secs, max_abandoned_extractions)"
        )
    })
}

/// True when `status` is a failure of this attempt rather than a verdict on the file: the stale
/// purge must then leave the file's existing entry alone.
///
/// A missing file and a path that is no longer a regular file inside the root (`InvalidInput`, see
/// `read_working_tree`) are verdicts, as are the skips (too large, binary, no language): those
/// entries go. Everything else that failed — an I/O error, a parse or document
/// timeout, an extraction or blob-write error, a contained panic — may succeed on the next scan.
pub(crate) fn keeps_prior_entry(status: &FileStatus) -> bool {
    match status {
        FileStatus::ReadFailed { kind, .. } => {
            !matches!(kind, std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput)
        }
        FileStatus::ExtractFailed { .. } | FileStatus::ParseTimedOut => true,
        #[cfg(feature = "documents")]
        FileStatus::DocTimedOut | FileStatus::DocTombstoned => true,
        _ => false,
    }
}

/// Drain one chunk's parallel-map results into the queued store changes, the stats, and the
/// observer. The `Vec<FileResult>` dies with this call — that is the whole bound.
fn apply_outcomes(ctx: &mut DriveCtx<'_>, outcomes: Vec<FileResult>) {
    let live_results = outcomes.len();
    for mut o in outcomes {
        ctx.stats.scanned += 1;
        match &o.status {
            FileStatus::Updated {
                had_errors,
                error_count: _,
                reused,
            } => {
                ctx.stats.updated += 1;
                if ctx
                    .store
                    .lookup(&o.path)
                    .is_some_and(|prior| prior.extract_epoch < crate::extract::EXTRACT_EPOCH)
                {
                    ctx.stats.refreshed_extraction += 1;
                }
                if *had_errors {
                    ctx.stats.updated_with_warnings += 1;
                }
                if *reused {
                    ctx.stats.reused_extraction += 1;
                }
            }
            FileStatus::Unchanged => ctx.stats.skipped_unchanged += 1,
            #[cfg(feature = "documents")]
            FileStatus::DocUnchanged => ctx.stats.skipped_unchanged += 1,
            FileStatus::SkippedTooLarge { .. } => ctx.stats.skipped_too_large += 1,
            FileStatus::SkippedNoLang => ctx.stats.skipped_no_lang += 1,
            FileStatus::SkippedBinary => ctx.stats.skipped_binary += 1,
            FileStatus::Removed => ctx.stats.removed += 1,
            FileStatus::ReadFailed { .. } => ctx.stats.read_failed += 1,
            FileStatus::ExtractFailed { .. } => ctx.stats.extract_failed += 1,
            FileStatus::ParseTimedOut => {
                ctx.stats.extract_failed += 1;
                ctx.stats.parse_timeouts += 1;
            }
            #[cfg(feature = "documents")]
            FileStatus::DocIndexed {
                reused,
                degraded,
                text_fallback,
                over_chunk_cap,
                ..
            } => {
                ctx.stats.docs_indexed += 1;
                if *reused {
                    ctx.stats.reused_doc_extraction += 1;
                }
                if *degraded {
                    ctx.stats.docs_degraded += 1;
                }
                if *text_fallback {
                    ctx.stats.docs_text_fallback += 1;
                }
                if *over_chunk_cap {
                    ctx.stats.docs_over_chunk_cap += 1;
                }
                ctx.queue(StoreOp::RemoveDocTombstone(o.path.clone()));
            }
            #[cfg(feature = "documents")]
            FileStatus::DocTimedOut => {
                ctx.stats.extract_failed += 1;
                ctx.stats.doc_timeouts += 1;
            }
            #[cfg(feature = "documents")]
            FileStatus::DocTombstoned => ctx.stats.docs_tombstoned += 1,
            #[cfg(feature = "documents")]
            FileStatus::DocDeferred => ctx.stats.docs_deferred += 1,
        }
        if matches!(o.status, FileStatus::Updated { .. } | FileStatus::Unchanged) {
            ctx.out.seen.insert(o.path.clone());
        }
        // A failure that says nothing about the file (a read refused mid-edit, a parse timed out ~keep
        // under load) keeps the rows the file already has; the failure is counted above and the ~keep
        // next scan retries it. Purging here would make the index flap with machine load. ~keep
        if keeps_prior_entry(&o.status) {
            if ctx.store.lookup(&o.path).is_some() {
                ctx.out.seen.insert(o.path.clone());
            }
            #[cfg(feature = "documents")]
            if ctx.store.lookup_doc(&o.path).is_some() {
                ctx.out.doc_seen.insert(o.path.clone());
            }
        }
        // A `DocIndexed` status is set by exactly the `scanner_docs_lane::process_doc` arm that ~keep
        // attaches a doc batch, so the status is a faithful stand-in for a `doc_batch` this loop ~keep
        // is about to take. ~keep
        #[cfg(feature = "documents")]
        // A deferred document keeps whatever entry it already has: running out of budget is not a ~keep
        // verdict on the file, so the stale purge must not drop its rows until the next scan retries. ~keep
        if matches!(
            o.status,
            FileStatus::DocIndexed { .. } | FileStatus::DocUnchanged | FileStatus::DocDeferred
        ) {
            ctx.out.doc_seen.insert(o.path.clone());
        }
        if let Some(entry) = o.upsert.take() {
            if let (Some(warmer), FileStatus::Updated { .. }) = (ctx.warmer, &o.status) {
                warmer.offer(&o.path, &entry.hash_hex, &entry.language, entry.size_bytes);
            }
            ctx.queue(StoreOp::Upsert(o.path.clone(), entry));
            if matches!(o.status, FileStatus::Unchanged) {
                ctx.observer.on_restamp(&o.path);
            }
        }
        #[cfg(feature = "documents")]
        if let Some(tombstone) = o.doc_tombstone.take() {
            ctx.queue(StoreOp::UpsertDocTombstone(o.path.clone(), tombstone));
        }
        #[cfg(feature = "documents")]
        if let Some(entry) = o.doc_upsert.take() {
            ctx.queue(StoreOp::UpsertDoc(o.path.clone(), entry));
        }
        // A batch with rows to write puts its path in the owed set; one with none takes it out, so
        // a debt from an earlier scan does not outlive the content it was for. ~keep
        #[cfg(feature = "documents")]
        if let Some(batch) = o.doc_batch.take() {
            if batch.emit_rows && batch.embedding_dim > 0 {
                ctx.queue(StoreOp::OweDoc(o.path.clone()));
            } else {
                ctx.queue(StoreOp::SettleDoc(o.path.clone()));
            }
            ctx.out.doc_batches.push(batch);
        }
        #[cfg(feature = "code-search")]
        if let Some(batch) = o.code_batch.take() {
            if batch.embedding_dim > 0 {
                ctx.queue(StoreOp::OweCode(o.path.clone()));
            } else {
                ctx.queue(StoreOp::SettleCode(o.path.clone()));
            }
            ctx.out.code_batches.push(batch);
        }
        ctx.observer.on_file(FileResult::bare(o.path, o.status));
    }
    ctx.observer.on_batch(live_results);
}

#[cfg(test)]
#[path = "scanner_drive_failure_tests.rs"]
mod failure_tests;

#[cfg(test)]
#[path = "scanner_drive_ceiling_tests.rs"]
mod ceiling_tests;

#[cfg(test)]
#[path = "scanner_drive_overlap_tests.rs"]
mod overlap_tests;

#[cfg(test)]
#[path = "scanner_drive_queue_tests.rs"]
mod queue_tests;

#[cfg(test)]
#[path = "scanner_drive_release_tests.rs"]
mod release_tests;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::chunk_drive::{ChunkCut, drive_chunks_governed};

    #[test]
    fn only_a_pass_that_can_embed_is_capped_to_the_embed_pool() {
        use crate::scanner::EmbedMode;
        let mut config = crate::config::default_for_root(Path::new("/nonexistent"));
        config.code_search.embed = false;
        config.documents.embed = false;
        assert_eq!(
            chunk_max_workers(8, 8, EmbedMode::Inline, &config),
            0,
            "nothing embeds: whole pool"
        );
        assert_eq!(
            chunk_max_workers(5, 8, EmbedMode::Inline, &config),
            5,
            "the governor still narrows"
        );
        assert_eq!(chunk_max_workers(8, 8, EmbedMode::Deferred, &config), 0);

        config.code_search.enabled = true;
        config.code_search.embed = true;
        let embeds = cfg!(feature = "code-search");
        let capped = if embeds { EMBED_PASS_MAX_WORKERS } else { 0 };
        assert_eq!(chunk_max_workers(8, 8, EmbedMode::Inline, &config), capped);
        assert_eq!(chunk_max_workers(8, 8, EmbedMode::Deferred, &config), 0);
    }

    const MB: u64 = 1024 * 1024;

    #[cfg(feature = "documents")]
    #[test]
    fn deferral_summary_reports_one_count_or_nothing() {
        assert_eq!(deferral_summary(0, 1800), None);
        // A drive that began with a non-zero counter reports only its own deferrals.
        assert_eq!(deferral_summary(5usize.saturating_sub(5), 1800), None);
        let line = deferral_summary(30_562, 1800).expect("deferrals produce a summary");
        assert!(line.starts_with("30562 documents deferred"), "{line}");
        assert!(line.contains("1800s"), "{line}");
    }

    /// A governor whose gate is always over the ceiling, with a wait short enough to test.
    fn always_over(base_items: usize, base_workers: usize) -> DriveGovernor<fn() -> Option<u64>> {
        let sampler: fn() -> Option<u64> = || Some(u64::MAX);
        DriveGovernor::with_gate(
            FootprintGate::with_sampler(1, sampler).with_timing(Duration::from_millis(1), Duration::from_millis(2)),
            base_items,
            base_workers,
        )
    }

    /// A governor whose gate is always clear.
    fn always_clear(base_items: usize, base_workers: usize) -> DriveGovernor<fn() -> Option<u64>> {
        let sampler: fn() -> Option<u64> = || Some(MB);
        DriveGovernor::with_gate(FootprintGate::with_sampler(4096, sampler), base_items, base_workers)
    }

    #[test]
    fn the_baseline_chunk_is_a_thousand_items_or_sixty_four_per_worker() {
        assert_eq!(base_chunk_items(1), 1024);
        assert_eq!(base_chunk_items(8), 1024);
        assert_eq!(base_chunk_items(16), 1024);
        assert_eq!(base_chunk_items(32), 2048);
    }

    /// F4: waiting out the gate is *acted on*, not merely logged — chunk and worker budgets halve
    /// on every sustained overshoot and bottom out at one rather than at zero.
    #[test]
    fn waiting_out_the_gate_halves_the_chunk_and_the_workers() {
        let mut governor = always_over(1024, 16);
        let plans: Vec<DrivePlan> = (0..6).map(|_| governor.admit()).collect();
        let items: Vec<usize> = plans.iter().map(|p| p.items).collect();
        let workers: Vec<usize> = plans.iter().map(|p| p.workers).collect();
        assert_eq!(items, vec![512, 256, 128, 64, 32, 16]);
        assert_eq!(workers, vec![8, 4, 2, 1, 1, 1]);
    }

    #[test]
    fn a_clear_gate_never_narrows_below_the_baseline() {
        let mut governor = always_clear(1024, 16);
        for _ in 0..8 {
            assert_eq!(
                governor.admit(),
                DrivePlan {
                    items: 1024,
                    workers: 16
                }
            );
        }
    }

    /// Recovery is a ratchet, not a snap-back: it takes `RECOVERY_CLEAR_ADMITS` clear admits per
    /// doubling, and it never overshoots the baseline.
    #[test]
    fn the_governor_ratchets_back_up_after_a_run_of_clear_admits() {
        let mut governor = always_over(1024, 16);
        governor.admit();
        governor.admit();
        assert_eq!(governor.items, 256);
        assert_eq!(governor.workers, 4);

        let clear: fn() -> Option<u64> = || Some(MB);
        governor.gate = FootprintGate::with_sampler(4096, clear);
        for _ in 0..RECOVERY_CLEAR_ADMITS - 1 {
            assert_eq!(governor.admit().items, 256, "a partial streak must not widen");
        }
        assert_eq!(governor.admit().items, 512);
        for _ in 0..RECOVERY_CLEAR_ADMITS {
            governor.admit();
        }
        assert_eq!(
            governor.admit(),
            DrivePlan {
                items: 1024,
                workers: 16
            }
        );
    }

    /// The composition the scanner actually uses: governor → `next_cut` → `drive_chunks_governed`.
    /// Asserted on the chunk lengths the driver cut, never on timing.
    #[test]
    fn a_governed_drive_narrows_its_chunks_under_sustained_pressure() {
        let items: Vec<u32> = (0..65).collect();
        let mut governor = always_over(64, 8);
        let mut lengths: Vec<usize> = Vec::new();
        drive_chunks_governed(
            &mut lengths,
            &items,
            || Some(ChunkCut::new(governor.admit().items, u64::MAX)),
            |_, _| 0,
            |_, chunk| vec![chunk.len()],
            |lengths: &mut Vec<usize>, produced| lengths.extend(produced),
        );
        assert_eq!(lengths, vec![32, 16, 8, 4, 2, 1, 1, 1]);
        assert_eq!(lengths.iter().sum::<usize>(), 65, "the drive stops when items run out");
    }

    #[test]
    fn the_progress_observer_records_the_running_count_and_forwards_every_call() {
        use crate::scan_evidence::{PHASE_EXTRACT, read};

        let dir = tempfile::tempdir().expect("tempdir");
        let mut breadcrumb = ScanBreadcrumb::begin_in(dir.path(), Path::new("/repo")).expect("breadcrumb written");
        breadcrumb.advance(PHASE_EXTRACT, Some(5));
        let mut inner = CollectObserver::new();
        {
            let mut progress = ProgressObserver::new(&mut inner, Some(&mut breadcrumb));
            progress.on_batch(2);
            assert_eq!(read(dir.path()).expect("record").files_done, Some(2));
            progress.on_file(FileResult::bare("a.rs".to_string(), FileStatus::SkippedNoLang));
            progress.on_batch(3);
        }
        assert_eq!(read(dir.path()).expect("record").files_done, Some(5));
        assert_eq!(inner.results().len(), 1);
    }
}
