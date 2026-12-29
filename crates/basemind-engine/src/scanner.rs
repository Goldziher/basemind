use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use thiserror::Error;
use tracing::debug;

use crate::config::Config;
use crate::git::GitError;
use crate::scan_evidence::{
    PHASE_CANDIDATES, PHASE_EXTRACT, PHASE_FLUSH, PHASE_LANES, PHASE_PURGE, PHASE_RESOLVE, ScanBreadcrumb,
};
use crate::scan_retrieval::PendingDocBatch;
use crate::scanner_candidates::candidates_for_source;

#[cfg(feature = "code-search")]
use crate::scanner_code::PendingCodeBatch;
use crate::scanner_drive::{DriveOutcome, FOOTPRINT_CEILING_REASON, ProgressObserver, ScanDrive, drive_scan};
use crate::scanner_embed_settle::{begin_embed_reporter, settle_cancelled_embed_progress, settle_embed_progress};
use crate::scanner_file::scan_pool;
use crate::scanner_filter::Filters;
use crate::scanner_flush::{
    REQUEUE_ALL, REQUEUE_PER_INCREMENTAL, derive_scope, flush_code_removals_if_any, flush_vector_lanes,
    maintain_lance_if_open,
};
use crate::scanner_integrity::{abort_on_fault, ensure_space, finish_resolve, flush_code_map, preflight};
use crate::scanner_lanes::{LANE_BM25_STATS, LANE_CODE_REMOVALS, LANE_EMBED_POLICY, LANE_RESOLVE, run_optional_lane};
use crate::store::{FileEntry, ScanHealth, Store, StoreError};

/// The per-file pipeline (`process_file` and the read / classify / extract helpers around it) and
/// the rayon pool it runs on live in their own module to keep this file under the module size cap.
/// [`looks_binary`] is re-exported so callers keep importing it from `crate::scanner`.
pub use crate::scanner_file::looks_binary;
/// The scan source and the submodule hint derived from it live beside this module; re-exported so
/// callers keep naming `crate::scanner::ScanSource`.
pub use crate::scanner_source::ScanSource;
pub(crate) use crate::scanner_source::submodule_roots_for_source;

/// The `scan.extra_roots` operator grant lives with the candidate walk it gates; re-exported here
/// so embedders reach it through the scanner's public surface.
pub use crate::scanner_candidates::ALLOW_EXTRA_ROOTS_ENV;

/// The retrieval stack a scan writes through; this build's is `crate::retrieval_wiring::backend`.
pub use crate::scan_retrieval::Retrieval;
/// Where a scan's per-file outcomes go. Replaced `ScanReport.results`, which every caller paid for
/// and only two ever read; the chunked drive loop that keeps live results O(chunk) lives with it.
pub use crate::scanner_drive::{CollectObserver, NullObserver, ScanObserver};
/// The incremental pass over given paths lives in its own module to keep this file under the module
/// size cap; its entry points are re-exported so callers keep importing them from `crate::scanner`.
pub use crate::scanner_incremental::{
    scan_named_paths_with_observer, scan_named_paths_with_observer_with_sink, scan_paths,
    scan_paths_forcing_resolve_with_sink, scan_paths_with_cancel, scan_paths_with_observer,
    scan_paths_with_observer_with_sink,
};

#[derive(Debug, Error)]
pub enum ScanError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("invalid glob in config: {0}")]
    BadGlob(String),
    #[error("invalid [languages] config: {0}")]
    BadLanguage(String),
    #[error("git error: {0}")]
    Git(#[from] GitError),
    /// A [`ScanSource::Custom`] tree could not list its files.
    #[error("source tree error: {0}")]
    Source(String),
    /// The walk hit `crate::config::ScanConfig::max_candidates`. Raised from the walk loop
    /// itself — before extraction, before any index write — so a pathological root costs one
    /// truncated walk instead of a 40 GiB resident scan (issue #62).
    ///
    /// `candidates` is what the walk actually counted, including the bounded survey it runs past
    /// the ceiling to find the heaviest contributor; it is a lower bound on the true total, never
    /// the ceiling parroted back.
    #[error(
        "scan aborted: {root} yielded at least {candidates} candidate files, over the [scan] \
         max_candidates ceiling of {cap}. Largest contributors: {}. Add them to [scan] exclude or \
         .gitignore, drop the [scan] extra_roots entry that named them, or raise [scan] \
         max_candidates.",
        render_top_dirs(.top_dirs)
    )]
    TooManyCandidates {
        candidates: usize,
        cap: usize,
        root: String,
        top_dirs: Vec<(String, usize)>,
    },
    /// The walk visited far more filesystem entries than it kept — bounded as a multiple of
    /// `max_candidates` — so it never reached the candidate ceiling but was burning the syscalls
    /// and wall time that ceiling exists to prevent. A different failure with a different fix: the
    /// root is too broad, or the excludes are file-shaped (`**/generated`) so whole trees are
    /// walked one file at a time instead of being pruned at the directory (`**/generated/**`).
    #[error(
        "scan aborted: the walk under {root} visited {visited} filesystem entries and kept only \
         {candidates} of them, so it is enumerating a tree it will never finish. Largest \
         contributors: {}. Prune them with directory-shaped patterns (`dir/**`) in [scan] exclude \
         or .gitignore, point the scan at a narrower root, or raise [scan] max_candidates (the \
         walk budget scales with it; {cap} today).",
        render_top_dirs(.top_dirs)
    )]
    WalkTooLarge {
        visited: usize,
        candidates: usize,
        cap: usize,
        root: String,
        top_dirs: Vec<(String, usize)>,
    },
    /// An index commit failed in a way no retry cures: the disk is full, or the index handle is
    /// poisoned. Raised instead of finishing the pass, because every later commit fails the same
    /// way and the result would be an index that reads complete over half-written partitions.
    #[error("scan aborted: the index cannot be written ({0}). Free disk space and rescan.")]
    IndexFault(String),
    /// The volume lacks room for the index; see [`crate::disk_space`].
    #[error("scan refused: {0}")]
    InsufficientSpace(#[from] crate::disk_space::InsufficientSpace),
    /// The OS refused to spawn the scan worker pool's threads; see `crate::scanner_file::scanner_pool`.
    #[error("scan aborted: the scan worker pool could not be started: {0}")]
    WorkerPool(#[from] rayon::ThreadPoolBuildError),
}

/// `node_modules (812431), .cache (194002)` — the contributor list in [`ScanError::TooManyCandidates`].
fn render_top_dirs(top_dirs: &[(String, usize)]) -> String {
    if top_dirs.is_empty() {
        return "(none)".to_string();
    }
    top_dirs
        .iter()
        .map(|(name, count)| format!("{name} ({count})"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Aggregate counters for a single scan invocation.
/// Computed from the per-file results; kept for backwards-compat assertions in tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct ScanStats {
    pub scanned: usize,
    pub updated: usize,
    pub updated_with_warnings: usize,
    /// Subset of `updated` whose extraction was reused from an existing content-addressed blob
    /// (shared across views / worktrees) instead of re-parsed. High on a fresh worktree scan whose
    /// blobs are shared with the main worktree — that work is exactly what the reuse path saves.
    pub reused_extraction: usize,
    pub skipped_unchanged: usize,
    pub skipped_too_large: usize,
    pub skipped_no_lang: usize,
    pub skipped_binary: usize,
    /// Files left out because their names are not valid UTF-8, which an index key must be.
    pub skipped_non_utf8: usize,
    pub removed: usize,
    pub read_failed: usize,
    pub extract_failed: usize,
    /// Parse-timeout subset of `extract_failed`. Distinguished so users can spot pathological
    /// files separately from "actual" grammar errors.
    pub parse_timeouts: usize,
    /// Documents (non-source files) successfully extracted via xberg and (when embeddings
    /// were configured) pushed to LanceDB. Always present in `ScanStats` so callers that don't
    /// compile the `documents` feature still get a stable struct shape; stays `0` in that mode.
    pub docs_indexed: usize,
    /// Subset of `docs_indexed` served from an already-persisted `.doc.msgpack` blob instead of a
    /// fresh xberg extraction (+ embedding). Mirrors `reused_extraction` for the doc tier: rename /
    /// rewrite churn should show up here, never as fresh extraction work (issue #44).
    pub reused_doc_extraction: usize,
    /// Subset of `docs_indexed` chunked by the linear fallback instead of xberg's markdown splitter
    /// because the file exceeded `[documents] markdown_chunk_max_bytes` / `plain_text_chunk_max_bytes`.
    pub docs_degraded: usize,
    /// Subset of `docs_degraded` (and of `docs_indexed`): xberg extracted the document only in part and
    /// said so through its processing warnings (HTML nested past its depth limit, a page tree it could
    /// not read). The first warnings are kept in the document's blob; `-v` debug logs show them.
    pub docs_with_warnings: usize,
    /// Subset of `docs_degraded` (and of `docs_indexed`): xberg's structured extractor failed with a
    /// parse or security-limit error on a text-like file (a Helm template named `.yaml`, a CSV over the
    /// table-cell limit, an SVG with an oversized entity) and the file was re-read as `text/plain`
    /// through the linear chunker. Distinct from `doc_timeouts` and `extract_failed`.
    pub docs_text_fallback: usize,
    /// Subset of `docs_indexed` with more chunks than `[documents] max_chunks_per_document`: indexed
    /// without vectors, so only the lexical lane finds them.
    pub docs_over_chunk_cap: usize,
    /// Documents abandoned because extraction overran `[documents] extraction_timeout_secs` (also
    /// counted in `extract_failed`). Each is tombstoned, so it is retried only once the file or the
    /// extraction limits change.
    pub doc_timeouts: usize,
    /// Documents skipped without extraction because they already timed out, unchanged, under the same
    /// limits (see [`crate::store_doc_tombstone`]). Not failures: the earlier timeout was already
    /// counted in `doc_timeouts`.
    pub docs_tombstoned: usize,
    /// Documents not extracted this scan because the document-phase budget (`[documents]
    /// phase_budget_secs`) was spent or the abandoned-thread cap (`max_abandoned_extractions`) was
    /// reached. Not failures: the next scan picks them up.
    pub docs_deferred: usize,
    /// Timed-out extraction threads still running in this process when the scan ended (a gauge, not a
    /// per-scan count).
    pub abandoned_extractions: usize,
    /// Subset of `updated` re-extracted only because the entry's blob predated
    /// [`crate::extract::EXTRACT_EPOCH`] (an extractor fix that changes the output of unchanged
    /// files, e.g. shorter symbol signatures). Zero once an index has caught up.
    pub refreshed_extraction: usize,
    /// Paths that changed tier in this pass: a code-mapped path now routed to the document tier
    /// (prose, data and config files), or the reverse. Their old-tier index rows were purged.
    pub tier_migrated: usize,
    /// The scan cancelled itself because the process footprint passed the hard ceiling
    /// (`[resources] hard_footprint_percent`). The pass is partial; the daemon sheds its hosted
    /// read stacks on seeing this.
    pub footprint_ceiling_hit: bool,
    /// Set when a rescan of named paths ran over the whole tree instead, with the reason: only the
    /// pool's rescan sets it.
    pub escalated_to_full: Option<crate::store::FullScanReason>,
}

impl ScanStats {
    /// True when this pass displaced blobs, index rows or chunks that no live entry references any
    /// more, so a blob sweep is worth running now rather than at the next maintenance tick.
    pub fn displaced_artifacts(&self) -> bool {
        self.tier_migrated > 0 || self.refreshed_extraction > 0
    }
}

/// The single end-of-drive line that replaces a warning per deferred document; `None` when nothing was
/// deferred. Per-file detail stays at debug level.
pub(crate) fn deferral_summary(deferred: usize, phase_budget_secs: u64) -> Option<String> {
    (deferred > 0).then(|| {
        format!(
            "{deferred} documents deferred to the next scan (document-phase budget {phase_budget_secs}s \
             or abandoned-extraction cap reached; see [documents] phase_budget_secs, max_abandoned_extractions)"
        )
    })
}

/// Per-file result. Every file the scanner *considered* shows up here.
/// SkippedNoLang is included so callers can render or hide it via verbosity.
#[derive(Debug, Clone)]
pub struct FileResult {
    /// Relative path, forward-slash separated.
    pub path: String,
    pub status: FileStatus,
    /// Internal: buffered FileEntry when the file was updated. The parallel `process_file`
    /// stashes the entry here; the single-threaded apply loop drains it into the store.
    /// Not part of the public surface — always `None` once `apply_outcomes` returns.
    pub(crate) upsert: Option<FileEntry>,
    /// Internal: buffered document batch when this file went through the document branch.
    /// Drained by the single-threaded `flush_document_batches` pass into LanceDB. A build without
    /// the document tier has no lane that writes rows, so it leaves this `None`.
    #[cfg_attr(not(feature = "documents"), allow(dead_code))]
    pub(crate) doc_batch: Option<PendingDocBatch>,
    /// Internal: buffered [`DocEntry`] for the document tier (the doc analogue of `upsert`). The
    /// parallel `scanner_docs_lane::process_doc` stashes it; the apply loop drains it into
    /// `index.doc_files` so the next scan can skip unchanged docs and the blob GC keeps the
    /// `.doc.msgpack` cache alive.
    pub(crate) doc_upsert: Option<crate::store::DocEntry>,
    /// Internal: buffered timeout tombstone for a document that overran its extraction budget; the
    /// apply loop drains it into `index.doc_tombstones`.
    pub(crate) doc_tombstone: Option<crate::store_doc_tombstone::DocTombstone>,
    /// Internal: buffered code-chunk batch when this source file went through the code-search
    /// branch. Drained by the single-threaded `VectorStore::write_code_rows` pass into LanceDB.
    #[cfg(feature = "code-search")]
    pub(crate) code_batch: Option<PendingCodeBatch>,
}

impl FileResult {
    /// Construct a minimal result with no buffered side-channel data. Helper used by every
    /// `process_file` exit point so we only edit one site when the carrier shape grows.
    pub fn bare(path: String, status: FileStatus) -> Self {
        Self {
            path,
            status,
            upsert: None,
            doc_batch: None,
            doc_upsert: None,
            doc_tombstone: None,
            #[cfg(feature = "code-search")]
            code_batch: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum FileStatus {
    Updated {
        had_errors: bool,
        error_count: u32,
        /// True when the extraction was reused from an existing content-addressed blob (shared
        /// across views / worktrees) rather than re-parsed. The index entry is written either
        /// way; this only distinguishes a cache hit from a real tree-sitter parse and drives the
        /// `reused_extraction` scan counter.
        reused: bool,
    },
    Unchanged,
    /// The document-tier counterpart of [`FileStatus::Unchanged`]: the doc entry is current. Kept
    /// distinct so the stale purge never mistakes a current document for a current code entry (a
    /// path that changed tier would otherwise keep its old entry alive in the other tier).
    DocUnchanged,
    Removed,
    SkippedTooLarge {
        size: u64,
    },
    SkippedNoLang,
    /// Pre-flight NUL-byte scan flagged this as binary even though the extension claimed a
    /// supported language (e.g. a vendored PNG saved as `image.ts`). Cheap to detect and avoids
    /// the cost of running the grammar over noise.
    SkippedBinary,
    ReadFailed {
        kind: std::io::ErrorKind,
        msg: String,
    },
    ExtractFailed {
        msg: String,
    },
    /// Subset of ExtractFailed: parse exceeded the configured timeout.
    ParseTimedOut,
    /// File was non-source but went through the xberg document tier instead of being
    /// dropped at `SkippedNoLang`. `chunk_count` reflects how many chunks were extracted;
    /// `embedding_dim` is the vector dimension (zero when embeddings were disabled).
    DocIndexed {
        chunk_count: usize,
        embedding_dim: u16,
        /// True when the doc was served from the cached `.doc.msgpack` blob rather than freshly
        /// extracted (mirrors `Updated::reused`); drives the `reused_doc_extraction` counter.
        reused: bool,
        /// True when the linear fallback chunker produced the chunks (drives `docs_degraded`).
        degraded: bool,
        /// True when structured extraction failed and the file was re-read as `text/plain` (drives
        /// `docs_text_fallback`; implies `degraded`).
        text_fallback: bool,
        /// True when the document is over `[documents] max_chunks_per_document` and was not embedded
        /// (drives `docs_over_chunk_cap`).
        over_chunk_cap: bool,
        /// Wall-clock milliseconds this document spent in extraction, chunking and persisting.
        elapsed_ms: u64,
    },
    /// Subset of ExtractFailed: document extraction overran `[documents] extraction_timeout_secs`
    /// and was abandoned.
    DocTimedOut,
    /// The document already timed out, unchanged, under the same extraction limits: skipped without
    /// a retry (counted as `docs_tombstoned`). Editing the file or changing the limits retries it.
    DocTombstoned,
    /// The document was not extracted because the document-phase budget is spent or the abandoned-thread
    /// cap is reached (counted as `docs_deferred`). Not a failure: the next scan picks it up.
    DocDeferred,
}

/// Aggregate outcome of one scan. Per-file outcomes are delivered to the caller's
/// [`ScanObserver`] as they are absorbed, never accumulated here — see `crate::scanner_drive`.
#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub stats: ScanStats,
    /// True when the scan was interrupted by a [`ScanCancel`] token. The per-file work that
    /// completed before the trip is committed (blobs, fjall batches, `index.msgpack`); everything
    /// else — remaining candidates, the stale purge, the resolve/doc lanes — was skipped, so the
    /// caller must not treat the report as a complete pass.
    pub cancelled: bool,
    /// True when the pass stopped because the workspace's index byte cap would be passed (ADR-0061).
    /// Like [`Self::cancelled`], the completed files are committed and the rest — the stale purge,
    /// the resolve lane, the owed vector rows — was skipped, but the reason recorded in the status
    /// sidecar names the cap rather than a cancel.
    pub cap_hit: bool,
    /// Peak memory footprint per scan phase (`candidates`, `extract`, `purge`, `flush`, `resolve`,
    /// `lanes` — the document and LanceDB flushes run in `lanes`), in the order the phases ran.
    /// Process-local: not part of any wire protocol.
    pub phase_peaks: Vec<crate::scan_phase_peaks::PhasePeak>,
    /// Dependencies `[documents.dependencies]` names whose documentation was not indexed, and why.
    pub deps_unavailable: Vec<crate::deps_docs::DepUnavailable>,
    /// Bytes this pass wrote to the view's file map: the whole map for a full pass, the changed
    /// entries for an incremental one.
    pub file_map_bytes_written: u64,
    /// How the resolve phase of a working-tree pass ran (`skipped`, `incremental`, or `wholesale`
    /// with its reason); `None` for a pass that did not reach the phase or has another source.
    pub resolve_mode: Option<crate::intel::resolve_state::ResolveMode>,
    /// Files whose precise resolution engine gave up on this pass, per reason, with the first few
    /// paths. Absent when none did or the pass ran no working-tree resolve. The scan summary prints
    /// it, and `index_status` reads the same summary from the status sidecar.
    pub resolution_degraded: Option<crate::intel::degraded::DegradedResolution>,
    /// Why a required component could not answer a resolution lookup, when `[components]
    /// on_missing = "fail"`. The scan committed what it could; the CLI turns this into a nonzero
    /// exit naming the install command.
    pub component_failure: Option<String>,
}

/// Cooperative cancellation token for a scan.
///
/// Cancellation is per-file granularity: the scanner checks the token once before each candidate
/// (one `Relaxed` atomic load — hot-path discipline, no ordering needed because the flag is
/// monotonic and purely advisory) and again between the durability barrier and the optional
/// enrichment lanes. A tripped token never tears state: completed files are already committed
/// per-batch, and the caller returns before the stale purge so unscanned files are not mistaken
/// for deleted ones. Clone freely — all clones share the flag.
///
/// A [`child`](Self::child) is cancelled by its own [`cancel`](Self::cancel) or by its parent's, and
/// cancelling it leaves the parent alone: the scan can stop itself (the footprint hard ceiling)
/// without tripping a token that other scans, or a daemon drain, share.
#[derive(Clone, Debug, Default)]
pub struct ScanCancel {
    flag: Arc<AtomicBool>,
    parent: Option<Arc<ScanCancel>>,
}

impl ScanCancel {
    /// A fresh, untripped token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Trip the token. Idempotent; every in-flight scan sharing it stops at its next check.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    /// Whether this token, or any ancestor, has been tripped.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || self.parent.as_deref().is_some_and(ScanCancel::is_cancelled)
    }

    /// A token that follows this one and can also be tripped on its own.
    pub fn child(&self) -> Self {
        Self {
            flag: Arc::default(),
            parent: Some(Arc::new(self.clone())),
        }
    }
}

/// Whether the expensive embedding step runs during the scan.
///
/// - `Inline` (the watcher, `rescan`, `scan --staged` / `--rev` and the background embedding pass)
///   embeds during the scan — code chunks and documents get their vectors + LanceDB rows in one pass.
/// - `Deferred` skips embedding: the scan still writes the code-map, the BM25 keyword lane, and the
///   content-addressed blobs, but emits **no** vector rows and does **not** persist the
///   embedding-completion markers (the `.chunk.msgpack` sidecar / the doc `DocEntry`). A one-shot
///   working-tree `basemind scan` and serve boot use it for a fast pass, then an `Inline` pass in the
///   background fills the vectors in (`basemind embed-worker`, or the server's own).
///
/// It is threaded as an explicit parameter rather than mutated onto `config` because the serve path
/// shares a single `Arc<Config>` across every reader — mutating it would poison concurrent queries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EmbedMode {
    Inline,
    Deferred,
}

/// One-shot scan: enumerate every candidate file *via the requested source*, process them
/// in parallel, purge stale index entries, flush the index, return a typed report.
///
/// Source-aware behavior:
/// - `WorkingTree` uses `ignore::WalkBuilder` to walk the on-disk tree and `std::fs::read`.
/// - `Staged` and `Rev` enumerate paths via gix and read bytes via gix.
pub fn scan(
    root: &Path,
    store: &mut Store,
    config: &Config,
    source: ScanSource,
    embed: EmbedMode,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_with_cancel(root, store, config, source, embed, &ScanCancel::new(), retrieval)
}

/// [`scan`] with a cooperative [`ScanCancel`] token. A tripped token makes the pass return early
/// with `report.cancelled == true`: completed files are committed and the code map flushed, but the
/// stale purge and the resolve/doc lanes are skipped — a partial pass must never treat unscanned
/// files as deleted.
pub fn scan_with_cancel(
    root: &Path,
    store: &mut Store,
    config: &Config,
    source: ScanSource,
    embed: EmbedMode,
    cancel: &ScanCancel,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_with_observer(root, store, config, source, embed, cancel, &mut NullObserver, retrieval)
}

/// [`scan_with_cancel`] reporting each file's outcome to `observer` as it is absorbed.
///
/// This is the full-fidelity entry point: `scan` and `scan_with_cancel` are it with a
/// [`NullObserver`]. Per-file results are never accumulated — the observer sees each one inside the
/// drive chunk that produced it and the chunk's results die at its boundary — so a caller that
/// wants the old whole-corpus `Vec` must ask for it explicitly via [`CollectObserver`].
#[allow(clippy::too_many_arguments)]
pub fn scan_with_observer(
    root: &Path,
    store: &mut Store,
    config: &Config,
    source: ScanSource,
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_with_observer_with_sink(
        &crate::events::Sink::process_default(),
        root,
        store,
        config,
        source,
        embed,
        cancel,
        observer,
        retrieval,
    )
}

/// [`scan_with_observer`] reporting to the engine's `events` sink instead of the process default.
pub use crate::scanner_sink::scan_with_observer_with_sink;

/// [`scan_with_observer`] with the operator's byte caps named explicitly, so a test can hold a pass
/// to a cap without touching the process-wide engine configuration, reporting to the engine's
/// `events` sink.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_with_observer_capped_with_sink(
    events: &crate::events::Sink,
    root: &Path,
    store: &mut Store,
    config: &Config,
    source: ScanSource,
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
    caps: crate::store_gc_workspace_cap::WorkspaceCaps,
) -> Result<ScanReport, ScanError> {
    crate::intel::resolve::configure_engines(&config.code_intel);
    // The pass may stop itself at the footprint hard ceiling; that must not trip the caller's token. ~keep
    let cancel = &cancel.child();
    #[cfg(feature = "code-intel-lua")]
    crate::intel::resolve_lua::configure(config.code_intel.lua_resolver);
    let _scan_span = crate::spans::scan(&store.identity.workspace, &store.view).entered();
    let mut phase_span = crate::spans::PhaseSpan::for_workspace(&store.identity.workspace, events.clone());
    // A source that reports no root (a bare commit, an in-memory tree) has no directory to describe:
    // no breadcrumb, no memory log, no dependency documentation, no status sidecar. ~keep
    let source_root = source.root(root);
    let has_root = source_root.is_some();
    let mut breadcrumb = source_root
        .as_deref()
        .and_then(|root| ScanBreadcrumb::begin_in(&store.basemind_dir, root));
    // Paired with the breadcrumb, and for the same reason: when the kernel kills the process there
    // is no exit path left to log from, so the growth curve has to have been written down as it
    // happened. The breadcrumb says a scan died here; this says how its memory got there. ~keep
    let phase_peaks = crate::scan_phase_peaks::PhasePeaks::default();
    let _memory_log = source_root
        .as_deref()
        .map(|root| crate::scan_evidence::MemoryLog::start(root, phase_peaks.clone()));
    let unlisted = preflight(store, &source)?;
    let seed = matches!(source, ScanSource::WorkingTree)
        .then(|| crate::store_seed::donor_files(store, root, config))
        .flatten();

    let submodule_roots = submodule_roots_for_source(root, &source);
    let mut filters = Filters::build(config, submodule_roots, retrieval)?;
    if let Some(tag) = store.document_extractor().and_then(|extractor| extractor.engine_tag()) {
        filters.doc_digest = crate::config::rules::mark_component(std::mem::take(&mut filters.doc_digest), &tag);
        filters.doc_guard_digest = crate::config::rules::doc_guard_digest(&config.documents, &filters.doc_digest);
    }
    filters.events = events.clone();
    // A pass outside an engine's scope (a daemon workspace pool's) gates on its own growth. ~keep
    let _pass_scope = crate::footprint_floor::PassScope::begin(&filters.pools);
    filters.cap = crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, caps);
    let policy = matches!(source, ScanSource::WorkingTree)
        .then(|| crate::scanner_policy::detect(store, config))
        .filter(|p| matches!(embed, EmbedMode::Inline) && p.changed);
    filters.reflush_embeds = policy.as_ref().is_some_and(|p| p.reflush);
    filters.verify_blobs = crate::scan_evidence::blobs_need_verifying(&store.basemind_dir);
    filters.vector_rows_unsure = filters.verify_blobs;
    filters.checkout = matches!(source, ScanSource::WorkingTree)
        .then(|| crate::scanner_checkout::CheckoutIndex::load(root))
        .flatten();
    filters.seed = seed.filter(|_| filters.checkout.is_some());
    advance(&mut breadcrumb, &mut phase_span, &phase_peaks, PHASE_CANDIDATES, None);
    let Some(walked) = candidates_for_source(root, config, &filters, &source, cancel)? else {
        return Ok(ScanReport {
            cancelled: true,
            ..ScanReport::default()
        });
    };
    let crate::scanner_candidates::Candidates {
        keys: candidates,
        listed,
        sizes: tree_sizes,
        skipped_non_utf8,
        ..
    } = walked;
    // What the last resolve pass's record is checked against, taken before the drive moves anything. ~keep
    let resolve_inputs = matches!(source, ScanSource::WorkingTree).then(|| {
        (
            crate::intel::resolve_state::named_configs(root, &candidates, &listed),
            crate::intel::resolve_state::IndexedSnapshot::capture(store),
        )
    });
    debug!(count = candidates.len(), kind = source.label(), "scan candidates");
    let candidate_count = candidates.len();
    let _ = crate::fs_call_stats::FsCallSnapshot::take();
    crate::scanner_integrity::ensure_scan_space(store, root, &source, &filters, config, &candidates, &tree_sizes)?;
    store.reap_legacy_index()?;
    advance(
        &mut breadcrumb,
        &mut phase_span,
        &phase_peaks,
        PHASE_EXTRACT,
        Some(candidates.len()),
    );

    let scope = derive_scope(root, &source);
    let mut report = ScanReport::default();
    report.stats.skipped_non_utf8 = skipped_non_utf8;
    let file_map_before = store.file_map_bytes_written();
    crate::intel::resolve::configure_starlark_resolver(config.code_intel.starlark_resolver);
    crate::intel::python_resolver::configure(config.code_intel.python_resolver);
    // Resolves each re-extracted file while the drive runs; the resolve pass below finds them cached. ~keep
    #[cfg(feature = "code-intel-php")]
    crate::intel::resolve::configure_php_resolver(config.code_intel.php_resolver);
    let warmer = if resolve_inputs.is_some() {
        crate::intel::resolve::configure_proto_resolver(config.code_intel.proto_resolver);
        let scan_workers = scan_pool(config.resources.scan_threads)?.current_num_threads();
        crate::intel::resolve_stream::ResolveWarmer::start(
            root,
            store,
            config.code_intel.precise_resolution,
            config.resources.max_footprint_mb,
            scan_workers,
            cancel,
            events,
        )
    } else {
        None
    };
    let drive = ScanDrive {
        root,
        filters: &filters,
        source: &source,
        config,
        scope: &scope,
        embed,
        cancel,
        warmer: warmer.as_ref(),
    };
    let bm25_pass = crate::scanner_flush::begin_bm25_pass_if_any(store, config, true);
    let embed_reporter = begin_embed_reporter(store, config, &filters, &source, embed);
    let mut progress = ProgressObserver::new(observer, breadcrumb.as_mut()).with_embed(embed_reporter);
    let driven = drive_scan(&drive, &candidates, store, &mut report.stats, &mut progress)?;
    // Taken before the flush, purge and sidecar writes that follow: they are not per-file calls.
    let fs_calls = crate::fs_call_stats::FsCallSnapshot::take();
    let (seen_count, total_candidates) = (driven.seen.len(), candidates.len());
    // Before the cancel check and the stale purge: a drive stopped by a fatal commit failure is a ~keep
    // partial pass too, and must not be flushed or purged as if it were whole. ~keep
    abort_on_fault(store, seen_count, total_candidates)?;
    // From here the file map can become durable with entries the resolve pass has not covered. ~keep
    mark_resolve_owed(store, resolve_inputs.as_ref());

    // Over its workspace byte cap: the rows the drive committed stay, the rest is skipped, and the
    // pass ends partial naming the cap (ADR-0061). Like a cancel it returns before the stale purge,
    // so files the drive never reached keep their entries. Vector rows are left owed. ~keep
    if let Some(reason) = filters.cap.as_ref().and_then(|cap| cap.reason()) {
        report.cap_hit = true;
        let health = crate::scanner_cap::partial_health(store, reason, &candidates);
        flush_code_map(store, &health, false, has_root)?;
        crate::scanner_cap::leave_vectors_owed(store);
        phase_peaks.sample_now();
        report.phase_peaks = phase_peaks.snapshot();
        report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
        return Ok(report);
    }

    // Cancelled mid-pass: commit what completed and return BEFORE the stale purge. The purge below ~keep
    // treats every indexed file absent from `driven.seen` as deleted — on a partial pass that would ~keep
    // wipe the entry of every candidate the cancellation skipped. The batch flushes still run: ~keep
    // the drive loop recorded the completed files' entries (embedded=true), so dropping their ~keep
    // LanceDB rows here would leave them tracked-but-rowless — quiescent, never re-flushed. The ~keep
    // rows come from already-persisted blobs (no model inference), and of what earlier scans left ~keep
    // owing only an incremental pass's share is taken, so a draining daemon is not held up. ~keep
    if cancel.is_cancelled() {
        report.cancelled = true;
        flush_code_map(
            store,
            &ScanHealth::partial(
                if report.stats.footprint_ceiling_hit {
                    FOOTPRINT_CEILING_REASON
                } else {
                    "cancelled"
                },
                seen_count,
                total_candidates,
            ),
            !unlisted.is_owed(),
            has_root,
        )?;
        let (docs, code) = (driven.doc_batches, driven.code_batches);
        flush_vector_lanes(store, config, &filters, &scope, docs, code, REQUEUE_PER_INCREMENTAL)?;
        phase_peaks.sample_now();
        report.phase_peaks = phase_peaks.snapshot();
        report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
        return Ok(report);
    }

    advance(&mut breadcrumb, &mut phase_span, &phase_peaks, PHASE_PURGE, None);
    // A revision finished its cancellable work before this purge. Always finish publishing its
    // file map and rows once the purge starts, so a late cancellation cannot retract coverage. ~keep
    let revision_commit = matches!(source, ScanSource::Rev { .. });
    // The walk saw every list-only file of a whole working-tree pass, so its set replaces the
    // recorded one: a deleted or newly indexed file leaves it. A staged or revision pass has no
    // stat to record and leaves the working view's set alone.
    if matches!(source, ScanSource::WorkingTree) {
        store.index.listed = listed
            .into_iter()
            .map(|(rel, entry)| (crate::path::RelPath::from(rel), entry))
            .collect();
    }
    let working = store.view == crate::store::VIEW_WORKING && matches!(source, ScanSource::WorkingTree);
    report.deps_unavailable = if has_root {
        crate::deps_docs::record(&store.basemind_dir, working, filters.dep_docs())
    } else {
        Vec::new()
    };

    // Derived AFTER the drive rather than before it: the entries the drive upserted are all in ~keep
    // `seen`, so they are excluded either way, and reading the file map here keeps the whole ~keep
    // derivation out of the per-file results' lifetime. ~keep
    let stale: Vec<String> = store
        .index
        .files
        .keys()
        .filter(|k| !driven.seen.contains(k.to_str_lossy().as_ref()))
        .map(|k| k.to_str_lossy().into_owned())
        .collect();

    let doc_stale: Vec<String> = store
        .index
        .doc_files
        .keys()
        .filter(|k| !driven.doc_seen.contains(k.to_str_lossy().as_ref()))
        .map(|k| k.to_str_lossy().into_owned())
        .collect();

    // A tombstone outlives the failed extraction on purpose, but not the file: drop the ones whose path
    // is no longer a candidate of this full pass.
    if !store.index.doc_tombstones.is_empty() {
        let live: ahash::AHashSet<&str> = candidates.iter().map(String::as_str).collect();
        store.retain_doc_tombstones(|rel| live.contains(rel.to_str_lossy().as_ref()));
    }

    // A path in both "stale code entry" and "seen as document" (or the reverse) changed tier. Counted
    // here, where both sets are still alive, so the report can say a migration happened.
    report.stats.tier_migrated = stale.iter().filter(|k| driven.doc_seen.contains(k.as_str())).count()
        + doc_stale.iter().filter(|k| driven.seen.contains(k.as_str())).count();

    // The path sets have done their job; only the metadata-only batch descriptors outlive them.
    let DriveOutcome {
        doc_batches,
        code_batches,
        ..
    } = driven;

    let (purged, purge_failure) = crate::scanner_integrity::purge_files(store, &stale);
    for k in purged {
        observer.on_file(FileResult::bare(k.clone(), FileStatus::Removed));
        report.stats.removed += 1;
    }
    let purge_failure = purge_failure.or_else(|| unlisted.purge(store).err());
    mark_resolve_owed(store, resolve_inputs.as_ref());
    // Only a working-tree pass writes bloom rows; a rev or staged pass would sweep them all away.
    if matches!(source, ScanSource::WorkingTree) {
        crate::scanner_integrity::sweep_grep_bloom_rows(store);
    }

    if let Some(change) = &policy {
        // Recorded only when the purge ran to completion (a panic leaves `applied` false too), so a
        // failed purge is retried by the next scan instead of being marked done.
        let mut applied = false;
        run_optional_lane(LANE_EMBED_POLICY, || {
            applied = crate::scanner_policy::reconcile(store, config, &filters, &scope);
        });
        if applied {
            crate::scanner_policy::record(store, change);
        }
    }

    advance(&mut breadcrumb, &mut phase_span, &phase_peaks, PHASE_FLUSH, None);
    // A whole pass re-indexed every file: the rebuild the emptied file map asked for is done. ~keep
    store.index.rebuild_done();
    store.index_rebuild_needed = false;
    let health = match &purge_failure {
        Some(error) => ScanHealth::partial(format!("purge failed: {error}"), seen_count, total_candidates),
        None => ScanHealth::resolving(),
    };
    if purge_failure.is_none() {
        crate::index_provenance::record_scan(store, root, config, &source);
    }
    flush_code_map(store, &health, purge_failure.is_none(), has_root)?;
    if let Some(error) = purge_failure {
        return Err(error);
    }

    // The code-map rewrite is index growth the per-file ledger never saw: charge it and stop before
    // the resolve pass when it takes the pass over the cap (ADR-0061).
    let file_map_growth = store.file_map_bytes_written() - file_map_before;
    if filters
        .cap
        .as_ref()
        .is_some_and(|cap| crate::scanner_cap::charge_file_map(store, cap, &candidates, file_map_growth))
    {
        report.cap_hit = true;
        phase_peaks.sample_now();
        report.phase_peaks = phase_peaks.snapshot();
        report.file_map_bytes_written = file_map_growth;
        return Ok(report);
    }

    // A token tripped after the last per-file check still stops the pass here, once the code map ~keep
    // is durable but before the resolve pass (which can run for minutes on a large repo). The ~keep
    // batch flushes still run — the completed files' entries are already recorded, and dropping ~keep
    // their rows would leave them tracked-but-rowless (blob-sourced, no inference; bounded). ~keep
    if !revision_commit && cancel.is_cancelled() {
        report.cancelled = true;
        flush_vector_lanes(
            store,
            config,
            &filters,
            &scope,
            doc_batches,
            code_batches,
            REQUEUE_PER_INCREMENTAL,
        )?;
        settle_cancelled_embed_progress(store, config, &filters, &source);
        phase_peaks.sample_now();
        report.phase_peaks = phase_peaks.snapshot();
        report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
        return Ok(report);
    }

    let mut resolve_unfinished = false;
    if matches!(source, ScanSource::WorkingTree) {
        advance(&mut breadcrumb, &mut phase_span, &phase_peaks, PHASE_RESOLVE, None);
        debug!(
            files = candidate_count,
            per_file = fs_calls.per_file(candidate_count),
            ?fs_calls,
            "scan extract filesystem calls"
        );
        if let Some(warmer) = warmer {
            let warmed = warmer.finish();
            debug!(
                offered = warmed.offered,
                warmed = warmed.warmed,
                cached = warmed.cached,
                skipped = warmed.skipped,
                dropped = warmed.dropped,
                "resolve warm-up finished"
            );
            // The warm-up threads' heaps are abandoned as they end; free them before the pass allocates. ~keep
            crate::allocator::release_unused_memory();
        }
        ensure_space(store)?;
        let precise = config.code_intel.precise_resolution;
        let mut resolved = false;
        let pool = scan_pool(config.resources.scan_threads)?;
        if let Some((named, before)) = resolve_inputs {
            #[cfg(feature = "code-intel-stack")]
            crate::intel::resolve::configure_stack_budget(
                crate::memory_probe::scan_gate(config.resources.max_footprint_mb).limit_mb(),
            );
            // One pass, one failure record: the store outlives a single scan under the watcher. ~keep
            if let Some(resolver) = store.module_resolver() {
                resolver.begin_pass();
            }
            run_optional_lane(LANE_RESOLVE, || {
                let (complete, mode) = pool.install(crate::spans::carry(|| {
                    let _scope = crate::engine::pools::enter(&filters.pools);
                    crate::intel::resolve_state::resolve_for_scan(
                        root,
                        store,
                        precise,
                        config.resources.max_footprint_mb,
                        &config.code_intel,
                        &before,
                        named,
                        config.scan.incremental_resolve_max,
                        events,
                        cancel,
                    )
                }));
                resolved = complete;
                report.resolve_mode = Some(mode);
            });
            #[cfg(feature = "code-intel-stack")]
            crate::intel::resolve::report_stack_stats();
        }
        // The summary is computed once, here, from the facts the pass just committed; every reader
        // takes it from the status sidecar instead of reopening each file's resolution blob.
        let resolution_degraded = match (resolved, report.resolve_mode) {
            (false, _) => None,
            // Nothing the resolver reads moved, so every recorded reason still holds: reuse them
            // rather than reopening every file's resolution blob (a minute on a large monorepo). ~keep
            (true, Some(crate::intel::resolve_state::ResolveMode::Skipped)) => {
                crate::intel::degraded::sweep_paths(store, &[])
            }
            (true, _) => crate::intel::degraded::sweep(store),
        };
        // The stitch asks a component first when one is installed: a lookup it could not answer is a
        // fallback the answer states, with the install command the host recorded. ~keep
        let resolution_degraded = crate::intel::degraded::merge_component(
            resolution_degraded,
            store.module_resolver().and_then(|resolver| resolver.failure()),
        );
        report.resolution_degraded = resolution_degraded.clone();
        report.component_failure = store
            .module_resolver()
            .and_then(|resolver| resolver.required().then(|| resolver.failure()).flatten());
        finish_resolve(store, resolved, resolution_degraded.as_ref())?;
        resolve_unfinished = report.resolve_mode.is_some() && !resolved;
        // The resolve pass writes rows the per-file ledger never charged: re-measure, and record the
        // pass as capped when it took the index over (ADR-0061). Its sidecar write follows
        // `finish_resolve`, so the cap, not `complete`, is what the next reader sees.
        if filters
            .cap
            .as_ref()
            .is_some_and(|cap| crate::scanner_cap::cap_took_index_over(store, cap, &candidates))
        {
            report.cap_hit = true;
        }
    }

    advance(&mut breadcrumb, &mut phase_span, &phase_peaks, PHASE_LANES, None);
    // A token tripped during the resolve pass (a client waits for the workspace) ends the pass as
    // soon as the deletions are flushed: the resolve it did not finish is still owed, and the pass
    // that runs next takes it up from the per-file cache. The vector backlog is not worked off here.
    let yielded = !revision_commit && cancel.is_cancelled();
    let requeue = if yielded { REQUEUE_PER_INCREMENTAL } else { REQUEUE_ALL };
    flush_vector_lanes(store, config, &filters, &scope, doc_batches, code_batches, requeue)?;
    run_optional_lane(LANE_CODE_REMOVALS, || {
        flush_code_removals_if_any(store, config, &filters, &stale);
    });
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    crate::scanner_integrity::remove_docs_and_flush(store, config, &filters, &scope, &doc_stale)?;
    #[cfg(not(all(feature = "documents", feature = "intelligence")))]
    crate::scanner_docs_component::purge_entries(store, &doc_stale);
    if yielded && resolve_unfinished {
        report.cancelled = true;
        settle_cancelled_embed_progress(store, config, &filters, &source);
        phase_peaks.sample_now();
        report.phase_peaks = phase_peaks.snapshot();
        report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
        return Ok(report);
    }
    run_optional_lane(LANE_BM25_STATS, || {
        crate::scanner_flush::finish_bm25_pass(store, config, bm25_pass, true)
    });
    run_optional_lane(crate::scanner_lanes::LANE_GROUP_SWEEP, || store.sweep_group_logged());
    run_optional_lane(crate::scanner_lanes::LANE_LANCE_MAINTENANCE, || {
        maintain_lance_if_open(store, &filters)
    });
    crate::scanner_integrity::finish_index_writes(store);
    // A whole working-tree pass has now validated every blob it kept. ~keep
    if filters.verify_blobs && matches!(source, ScanSource::WorkingTree) {
        crate::scan_evidence::blobs_verified(&store.basemind_dir);
    }
    settle_embed_progress(store, config, &filters, &source);
    if !report.cap_hit && !report.cancelled {
        source.finish_revision_view(store)?;
    }
    phase_peaks.sample_now();
    report.phase_peaks = phase_peaks.snapshot();
    report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
    Ok(report)
}

/// Mark the resolve pass owed when this working-tree scan has moved the indexed set.
fn mark_resolve_owed(
    store: &Store,
    inputs: Option<&(
        crate::intel::resolve_state::NamedConfigs,
        crate::intel::resolve_state::IndexedSnapshot,
    )>,
) {
    if let Some((_, before)) = inputs {
        crate::intel::resolve_state::mark_owed_if_changed(store, before);
    }
}

/// Move the pass's breadcrumb, phase span and per-phase memory tally to `phase`, if one could be written at all. Folding the `Option` in
/// here keeps every phase boundary a single line and keeps "no breadcrumb" from being a condition
/// the scan branches on: evidence is never a precondition for the work.
fn advance(
    breadcrumb: &mut Option<ScanBreadcrumb>,
    span: &mut crate::spans::PhaseSpan,
    peaks: &crate::scan_phase_peaks::PhasePeaks,
    phase: &'static str,
    candidates: Option<usize>,
) {
    span.enter(phase);
    peaks.sample_now();
    if matches!(phase, PHASE_PURGE | PHASE_RESOLVE | PHASE_LANES) {
        // Extract and resolve each free GBs of per-worker arenas (extract's include the warm-up
        // threads'); hand the pages back before the next phase allocates its own so the two never
        // stack in one resident set, and so the purge and flush do not idle on extract's high-water mark.
        crate::allocator::release_unused_memory_everywhere();
    }
    peaks.enter(phase);
    if let Some(crumb) = breadcrumb.as_mut() {
        crumb.advance(phase, candidates);
    }
}
