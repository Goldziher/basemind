//! The bounded pool of hot read-write workspaces: the synchronous core a host that serves several
//! repositories from one process owns.
//!
//! A host that is the machine's **sole fjall writer** keeps each workspace's read-write [`Store`]
//! open behind its own lock. Front-ends (`basemind serve`) open the store *read-only* and forward
//! every write (scan / rescan) to it, so exactly one process ever holds a workspace's exclusive
//! index lock, dissolving the multi-session single-holder problem.
//! Each hot workspace is a [`WorkspaceEntry`] holding an open read-write [`Store`] behind its own
//! `Mutex`. The outer map lock is held only for lookup / insertion / LRU bookkeeping, never across
//! a scan, so scans of distinct workspaces run concurrently while scans of the *same* workspace
//! serialize on its store lock. Opening a cold workspace past the cap evicts the LRU entry.
//!
//! The transport shell in the `basemind` crate keeps what is not synchronous (hosted read stacks,
//! notification, rendering) and plugs in through the [`HostedStacks`] and [`CleanupSignal`] seams,
//! so the core never names a runtime type. Everything here is concrete (ADR-0042).

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ahash::AHashMap;

use crate::blob_gc_gate::WaitEnd;
use crate::config::{self, Config};
use crate::engine::scan_preempt::{PassEnd, Preemption, ScanClass};
use crate::engine::workspace_target::WorkspaceTarget;
use crate::scanner::{self, EmbedMode, ScanCancel, ScanSource, ScanStats};
use crate::store::{self, LockHolder, Store, VIEW_WORKING};

pub use crate::pool_config::DEFAULT_HOT_CAP;
use crate::pool_config::PoolConfig;

/// Failure opening or scanning a workspace through the pool. The host's dispatch layer maps it to
/// its own error reply rather than tearing down the link.
#[derive(Debug, thiserror::Error)]
pub enum WorkspacePoolError {
    /// The workspace's read-write store could not be opened (e.g. the index lock is held by another
    /// process that has not yet migrated to the daemon-as-writer model).
    #[error("open workspace store: {0}")]
    Store(#[from] store::StoreError),
    /// The scan itself failed.
    #[error("scan workspace: {0}")]
    Scan(#[from] scanner::ScanError),
    /// The workspace config could not be loaded (a genuine parse/IO error; a missing file falls
    /// back to defaults and never reaches here).
    #[error("load workspace config: {0}")]
    Config(#[from] config::ConfigError),
    /// The root is not a project basemind will index (issue #62). `message` is the full
    /// operator-facing guidance from [`config::root_guard::refusal_message`], carried verbatim so
    /// the host's generic `Err` arm relays the real explanation instead of a status word; `root`
    /// stays a structured field so a caller can key on the path without parsing the prose.
    #[error("{message}")]
    RootRefused { root: PathBuf, message: String },
    /// The request named a workspace id already hot under a different identity: the entry is keyed
    /// by the workspace id, so serving it would answer from another group's index and memory
    /// (or from the root-derived group where the caller named its own). Refused, not reused.
    #[error(
        "workspace id `{workspace}` is already open with group id `{open_group}`, so the request's group id \
         `{requested_group}` cannot share it; restart the daemon or name a different workspace id"
    )]
    IdentityConflict {
        workspace: String,
        open_group: String,
        requested_group: String,
    },
    /// The request's workspace id is hot under a DIFFERENT root: the entry is keyed by the id, so
    /// serving it would scan the open entry's tree while the caller expects its own. Both paths are
    /// named in the message, each resolved where it can be, so the operator sees what is actually
    /// open and what was asked for. Refused, not reused.
    #[error(
        "workspace id `{workspace}` is already open at `{open_root}`, so the request's root `{requested_root}` \
         cannot share it; restart the daemon or name a different workspace id"
    )]
    RootConflict {
        workspace: String,
        open_root: PathBuf,
        requested_root: PathBuf,
    },
    /// A scan waited the pool's [`PoolConfig::scan_wait`] for something that did not finish, so it
    /// gave up rather than hold its caller. Nothing was scanned; the request may be retried.
    #[error("workspace busy: waited {waited:?} for {waiting_on}; retry once it finishes")]
    Busy {
        /// What the scan was waiting for; names the holder and how long it has held the lock when
        /// that is a background pass.
        waiting_on: String,
        /// How long it waited.
        waited: Duration,
    },
    /// A background pass failed after earlier attempts of the same pass had committed work, which
    /// stays indexed: `partial` counts it.
    #[error("{source}")]
    AfterPartialPass {
        /// What the attempts before the failure did.
        partial: Box<ScanStats>,
        /// The failure.
        source: Box<WorkspacePoolError>,
    },
}

/// What a scan waits for behind the blob sweep.
const WAIT_SWEEP: &str = "the blob sweep";
/// What a scan waits for behind another scan of the same workspace.
const WAIT_SCAN: &str = "another scan of this workspace";

/// The host's hosted read stacks, which the engine core never builds. The core asks them only
/// whether a workspace is pinned by a live connection, and tells them when a workspace it drops
/// leaves the pool.
pub trait HostedStacks: Send + Sync {
    /// Hosted relay connections currently being served against `key`.
    fn live_conns(&self, key: &str) -> usize;
    /// Whether `key` currently holds a warm read stack.
    fn warm(&self, key: &str) -> bool;
    /// `key` left the pool: drop its read stack and stop lending its writer handle.
    fn evicted(&self, key: &str);
    /// Drop `key`'s read stack if nothing holds it, returning whether one was dropped.
    fn shed(&self, key: &str) -> bool;
    /// The config `key`'s stack was built from no longer applies: drop it once its last connection
    /// has left.
    fn config_changed(&self, key: &str);
    /// `key`'s index changed under its hosted read stack without a full scan (a component refresh
    /// wrote resolution rows): advance the generation the session's cached import graph, symbol ids
    /// and cursors are keyed by, or a live session keeps serving the previous engine's edges.
    fn index_changed(&self, key: &str);
}

/// The host's signal raised after a pass displaced artifacts, so the host can reclaim the orphaned
/// blobs promptly. A no-op until a host installs one.
pub trait CleanupSignal: Send + Sync {
    /// Raise the signal; a stored permit coalesces any number of passes into one wake-up.
    fn notify(&self);
}

/// One hot workspace: an open read-write store plus the resolved config and LRU bookkeeping.
pub struct WorkspaceEntry {
    /// The open read-write store. Behind its own lock so concurrent scans of the SAME workspace
    /// serialize here (one writer) while different workspaces proceed in parallel.
    pub store: Mutex<Store>,
    /// The writer store's index handle, cloned at open and after a reopen. A hosted read store
    /// borrows it per call ([`Store::index_source`]) instead of waiting on a scan for the store
    /// lock (fjall's directory lock admits one holder per database, so a second open is not an
    /// option). Cleared before a reopen and on eviction, so no read takes the handle afterwards.
    index: std::sync::RwLock<Option<crate::index::IndexDb>>,
    /// Resolved config for this workspace, replaced in place when `basemind.toml` changes on disk
    /// (see [`WorkspacePool::refresh_config`]). A scan takes a snapshot, so one scan never sees a
    /// config change halfway through.
    config: std::sync::RwLock<std::sync::Arc<Config>>,
    /// Stamp of the config file the current `config` was loaded from.
    config_stamp: Mutex<config::daemon::ConfigStamp>,
    /// Canonical workspace root.
    pub root: PathBuf,
    /// The names this workspace's cache directory, lock and group open under: a caller-supplied id
    /// each, else the derivation from the root.
    pub identity: crate::workspace_id::StoreIdentity,
    /// The pool key: [`identity`](Self::identity)'s workspace id (the blake3 of the canonical root
    /// when none was supplied).
    key: String,
    /// Last time a request touched this entry; drives LRU eviction and the statusline idle report.
    last_used: Mutex<Instant>,
    /// Monotonic count of COMPLETED (non-cancelled) full scans of this workspace. A full-rescan
    /// request captures it before blocking on the store lock; if it advanced while the request
    /// waited, an identical-or-stronger full scan just walked the same tree and the queued one is
    /// redundant. This is what stops N sessions' back-to-back full rescans (issue #44) from
    /// re-walking a monorepo N times.
    full_scan_gen: std::sync::atomic::AtomicU64,
    /// Set at open when the fjall index was wiped or is empty over a populated file map; every
    /// rescan runs full until one completes, which clears it. Without it the daemon would keep
    /// serving empty reference reads for a workspace nobody asked to rescan.
    rebuild_pending: std::sync::atomic::AtomicBool,
    /// The most recent completed full scan: (generation, embed mode, stats). Served to coalesced
    /// requests instead of re-scanning; an `Inline` result satisfies a `Deferred` request but not
    /// vice versa.
    last_full: Mutex<Option<(u64, EmbedMode, ScanStats)>>,
    /// Count of in-flight operations (scans, store reads / writes) holding this entry's store.
    /// Eviction skips a busy entry: dropping it from the map while its `Arc` lives on in a scan would
    /// leave the store's index lock held, so the next open of the same root would fail on the lock.
    busy: std::sync::atomic::AtomicUsize,
    /// Set by a scan whose poisoned index could not be reopened: the entry must leave the pool once
    /// the scan releases the store. Evicting at the point of failure would drop it from the map
    /// while the in-flight store's lock is still held, so a concurrent open would fail `Locked`
    /// instead of reopening.
    evict_after_scan: std::sync::atomic::AtomicBool,
    /// Who holds or waits for the store lock, so a client-waited rescan can preempt a background
    /// pass ([`crate::engine::scan_preempt`]).
    pub(super) preemption: Preemption,
    /// Held by whoever reads the file map this entry's passes wrote and serves it, so two
    /// publishers cannot interleave their read and their swap (see [`Self::publish_turn`]).
    publish_turn: Mutex<()>,
}

/// RAII marker for one in-flight operation on a [`WorkspaceEntry`]; see [`WorkspaceEntry::busy`].
pub struct BusyGuard(std::sync::Arc<WorkspaceEntry>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

impl WorkspaceEntry {
    /// The pool key: the workspace id this entry opened under.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Mark the entry busy until the returned guard drops.
    pub fn begin_busy(self: &std::sync::Arc<Self>) -> BusyGuard {
        self.busy.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        BusyGuard(std::sync::Arc::clone(self))
    }

    /// Whether eviction may drop this entry: no in-flight operation. A live hosted connection is
    /// the host's seam ([`HostedStacks::live_conns`]).
    fn evictable(&self) -> bool {
        self.busy.load(std::sync::atomic::Ordering::Acquire) == 0
    }

    /// The turn to read the file map this entry's passes wrote and serve it: one publisher at a
    /// time, the read inside the turn.
    ///
    /// A pass's publisher reads the flushed map after the pass released the store. Two publishers
    /// that overlap can swap in the older read last, or a later pass that changed nothing of its own
    /// (an earlier pass already removed the file) can answer before the earlier pass's publish has
    /// landed. Reading under this turn makes every publisher after the first see at least what the
    /// one before it saw, and a caller that takes the turn has waited out the publishes in flight.
    pub fn publish_turn(&self) -> MutexGuard<'_, ()> {
        self.publish_turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The writer's current index handle.
    pub fn index(&self) -> Option<crate::index::IndexDb> {
        self.index.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Stop lending the writer's handle: a hosted read from here on finds no index, and the only
    /// clones left are those of reads already in flight.
    fn revoke_index(&self) {
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Snapshot of the current config.
    pub fn config(&self) -> std::sync::Arc<Config> {
        self.config.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Read the last-used instant, recovering from a poisoned lock (a panic mid-scan must not
    /// wedge the whole pool).
    pub fn last_used(&self) -> Instant {
        *self.last_used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stamp this entry as used now.
    pub fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// Monotonic count of completed full scans, for the host's catch-up assertions.
    pub fn full_scan_gen(&self) -> u64 {
        self.full_scan_gen.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether a full rebuild is still owed after the index was wiped.
    pub fn rebuild_pending(&self) -> bool {
        self.rebuild_pending.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The most recent completed full scan: `(generation, embed mode, stats)`.
    pub fn last_full(&self) -> Option<(u64, EmbedMode, ScanStats)> {
        *self.last_full.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A snapshot row describing one workspace the host currently holds hot.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccessedWorkspace {
    /// Canonical workspace root.
    pub root: PathBuf,
    /// The workspace's id: the caller-supplied one, else the root-derived key.
    pub key: String,
    /// Seconds since this workspace was last touched.
    pub idle_secs: u64,
}

/// The bounded pool of hot read-write workspaces. This is the synchronous core: a host renders
/// [`accessed`](Self::accessed) itself and builds its read stacks over the entries.
pub struct WorkspacePool {
    /// Hot entries keyed by the workspace id. The lock guards the map structure only — scans run
    /// against a cloned `Arc<WorkspaceEntry>` after the lock is released.
    map: Mutex<AHashMap<String, std::sync::Arc<WorkspaceEntry>>>,
    /// Serializes COLD opens against each other. fjall's index lock is exclusive, so two threads
    /// opening the SAME cold workspace concurrently would leave the loser failing on the lock — not
    /// merely losing the insert race — because the failure happens inside `Store::open`, before the
    /// post-open "prefer the stored entry" reconciliation can run. Holding this across the open
    /// (with a re-check under it) guarantees exactly one opener per key. Opens are one-time-per-
    /// workspace and fast, so serializing them across workspaces too is a non-issue; it never wraps
    /// a scan.
    open_lock: Mutex<()>,
    /// The pool's bounds: hot entries (opening past the cap evicts the least-recently-used), warm
    /// read stacks and the read stack's idle clock.
    pub config: PoolConfig,
    /// The host's drain token, shared so a hosted session's rescan ([`Self::hosted_rescan`])
    /// cancels on drain exactly like the socket path does. The host adopts this token ([`Self::scan_cancel`])
    /// rather than holding a separate one, so `begin_drain` trips a single flag that every scan
    /// path — socket or hosted — observes at per-file granularity.
    scan_cancel: ScanCancel,
    /// Where this pool's scans and evictions report: the engine's sink when the host installs one,
    /// else the process default.
    events: crate::events::Sink,
    /// Raised whenever a completed pass displaced artifacts (tier migration or epoch re-extraction),
    /// so the host reclaims the orphaned blobs promptly instead of waiting out its maintenance
    /// interval. Installed by the transport shell.
    cleanup: Option<std::sync::Arc<dyn CleanupSignal>>,
    /// The host's hosted read stacks, when it has any. Consulted for the live-connection pin and
    /// told when an entry is evicted.
    hosted: Mutex<Option<std::sync::Arc<dyn HostedStacks>>>,
    /// Held shared by every scan this pool runs, exclusively by the blob sweep.
    blob_gc: std::sync::Arc<crate::blob_gc_gate::BlobGcGate>,
    /// Tells the gate this pool takes its shared side around every scan, which lets a
    /// [`GcScheduler`](crate::gc_scheduler::GcScheduler) start on it.
    _gate_host: crate::blob_gc_gate::GateRegistration,
    /// The decoded-outline cache the host's read stacks share: outlines are keyed by content, so
    /// the worktrees of a repository decode a file they hold in common once, under one budget.
    outlines: std::sync::Arc<crate::engine::l1_shared::SharedOutlines>,
}

impl WorkspacePool {
    /// Construct an empty pool bounded at `cap` hot workspaces, with the default warm read-stack
    /// cap and idle clock.
    pub fn new(cap: usize) -> Self {
        Self::with_config(PoolConfig::default().with_hot_cap(cap))
    }

    /// Construct an empty pool bounded by `config`.
    pub fn with_config(config: PoolConfig) -> Self {
        let blob_gc = std::sync::Arc::<crate::blob_gc_gate::BlobGcGate>::default();
        Self {
            map: Mutex::new(AHashMap::new()),
            open_lock: Mutex::new(()),
            config,
            scan_cancel: ScanCancel::new(),
            events: crate::events::Sink::process_default(),
            cleanup: None,
            hosted: Mutex::new(None),
            _gate_host: blob_gc.register_host(),
            blob_gc,
            outlines: std::sync::Arc::default(),
        }
    }

    /// Send this pool's scan and eviction events to `sink` in place of the process default. The
    /// host calls it once, before the pool serves work.
    pub fn set_events(&mut self, sink: crate::events::Sink) {
        self.events = sink;
    }

    /// The outline cache the host's read stacks share.
    pub fn shared_outlines(&self) -> std::sync::Arc<crate::engine::l1_shared::SharedOutlines> {
        std::sync::Arc::clone(&self.outlines)
    }

    /// The gate the blob sweep must hold exclusively (see [`crate::blob_gc_gate`]).
    pub fn blob_gc_gate(&self) -> std::sync::Arc<crate::blob_gc_gate::BlobGcGate> {
        std::sync::Arc::clone(&self.blob_gc)
    }

    /// The pool's drain token, for the host to adopt as its own so a single `cancel()` stops scans
    /// on both the socket dispatch path and the in-process host seam.
    pub fn scan_cancel(&self) -> ScanCancel {
        self.scan_cancel.clone()
    }

    /// Install the host's hosted read stacks (the transport shell). Without them nothing pins an
    /// entry and nothing is told of an eviction.
    pub fn set_hosted(&self, hosted: std::sync::Arc<dyn HostedStacks>) {
        *self.hosted.lock().unwrap_or_else(PoisonError::into_inner) = Some(hosted);
    }

    /// Install the host's cleanup signal, raised after a pass that displaced artifacts.
    pub fn set_cleanup_signal(&mut self, cleanup: std::sync::Arc<dyn CleanupSignal>) {
        self.cleanup = Some(cleanup);
    }

    fn hosted(&self) -> Option<std::sync::Arc<dyn HostedStacks>> {
        self.hosted.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Lock the map, recovering from poisoning.
    fn lock_map(&self) -> std::sync::MutexGuard<'_, AHashMap<String, std::sync::Arc<WorkspaceEntry>>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every hot entry, cloned out from under the map lock.
    pub fn entries(&self) -> Vec<std::sync::Arc<WorkspaceEntry>> {
        self.lock_map().values().cloned().collect()
    }

    /// The entry for `key`, when it is hot.
    pub fn entry(&self, key: &str) -> Option<std::sync::Arc<WorkspaceEntry>> {
        self.lock_map().get(key).cloned()
    }

    /// The writer's current index handle for `key`, for a hosted read store's
    /// [`Store::index_source`].
    pub fn index_of(&self, key: &str) -> Option<crate::index::IndexDb> {
        self.entry(key)?.index()
    }

    /// Scan (or incrementally rescan) `root`, opening it into the pool if cold. Returns the scan
    /// stats. The scan runs OUTSIDE the map lock; only bookkeeping is done under it.
    ///
    /// `full` forces a complete working-tree scan and overrides `paths`. Otherwise, a non-empty
    /// `paths` drives an incremental rescan of just those files; `None`/empty falls back to a full
    /// working-tree scan.
    ///
    /// `embed` picks the embed mode. The default fast pass is [`EmbedMode::Deferred`] — code map +
    /// keyword lane, no ONNX — so the boot handshake is never blocked on the embedder. Front-ends
    /// request `embed == true` for the detached vector-fill follow-up: an [`EmbedMode::Inline`] pass
    /// so documents and code chunks get their LanceDB vectors. The daemon is the sole fjall writer,
    /// so this embed write must be owned here (a `Deferred`-only daemon would leave `search_documents`
    /// permanently empty for repo documents).
    ///
    /// `cancel` is the host's drain token: a draining daemon trips it so a mid-flight scan stops
    /// at per-file granularity instead of pinning the runtime shutdown. The returned `bool` reports
    /// whether the pass was cancelled — the host's dispatch layer must surface a cancelled partial
    /// pass as an error, never as a completed rescan.
    pub fn rescan(
        &self,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        cancel: &ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        self.rescan_as(target, paths, full, embed, false, cancel)
    }

    /// [`rescan`](Self::rescan), saying whether `paths` were named by a person or an agent
    /// (`verify`) or seen changing by a watcher: only named paths have their blobs validated.
    ///
    /// Returns the scan's transient buffers to the OS once it ends (see
    /// [`crate::allocator::release_unused_memory`]), so a rescan's high-water mark does not stay
    /// resident.
    pub fn rescan_as(
        &self,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        cancel: &ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        self.rescan_classed(target, paths, full, embed, verify, ScanClass::Client, cancel)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "a rescan's switches plus the pass's class and token"
    )]
    pub(super) fn scan_workspace(
        &self,
        target: &WorkspaceTarget,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        class: ScanClass,
        cancel: &ScanCancel,
    ) -> Result<PassEnd, WorkspacePoolError> {
        // A pass nobody waits for any more (the client hung up, the daemon drains) opens nothing.
        if cancel.is_cancelled() {
            return Ok(PassEnd::cancelled());
        }
        // Taken here, not by the callers: every way into a scan passes through this function.
        let _scanning = match self
            .blob_gc
            .scanning_within(self.config.scan_wait, || cancel.is_cancelled())
        {
            Ok(guard) => guard,
            Err(end) => return self.wait_ended(end, WAIT_SWEEP.to_owned(), self.config.scan_wait),
        };
        let entry = self.get_or_open(target)?;
        entry.touch();
        let busy_guard = entry.begin_busy();
        let outcome = self.scan_entry(&entry, paths, full, embed, verify, class, cancel);
        if entry.evict_after_scan.swap(false, std::sync::atomic::Ordering::AcqRel) {
            // The scan is over and its store guard is gone. Drop this scan's own handles so the
            // entry's `Store` is released with the eviction, then retire it through the same path
            // every other eviction takes, so the host hears it and a concurrent open of the root
            // finds the index lock free.
            let key = entry.key.to_owned();
            drop(busy_guard);
            drop(entry);
            self.evict_and_report(&key);
        }
        outcome
    }

    /// The outcome of a scan that stopped waiting: cancelled is a cancelled pass, a timeout is
    /// [`WorkspacePoolError::Busy`].
    fn wait_ended(&self, end: WaitEnd, waiting_on: String, waited: Duration) -> Result<PassEnd, WorkspacePoolError> {
        match end {
            WaitEnd::Cancelled => Ok(PassEnd::cancelled()),
            WaitEnd::TimedOut => Err(WorkspacePoolError::Busy { waiting_on, waited }),
        }
    }

    /// One pass over `entry`'s tree. The caller opened the entry and holds its busy guard; the
    /// store guard is released when this returns.
    #[allow(
        clippy::too_many_arguments,
        reason = "a rescan's switches plus the pass's class and token"
    )]
    fn scan_entry(
        &self,
        entry: &std::sync::Arc<WorkspaceEntry>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        class: ScanClass,
        cancel: &ScanCancel,
    ) -> Result<PassEnd, WorkspacePoolError> {
        let mode = if embed { EmbedMode::Inline } else { EmbedMode::Deferred };
        let config = entry.config();
        let gen_before = entry.full_scan_gen();
        // The store every pass writes through: the host's when an installed component owns this
        // workspace's vectors, this build's otherwise (ADR-0065). The daemon is the main writer, so
        // a pass that skipped this would fill a store the searches never read. Resolved before the
        // store lock: a host that has to start its helper must not hold the writer while it does.
        #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
        let retrieval = crate::retrieval_wiring::backend_for(&entry.root, &entry.identity.group);
        #[cfg(not(any(feature = "memory", feature = "documents", feature = "code-search")))]
        let retrieval = crate::retrieval_wiring::backend();
        // A client's named-path rescan stops the background pass holding the lock; see `scan_preempt`.
        let preempts = class == ScanClass::Client && !full && matches!(&paths, Some(p) if !p.is_empty());
        let named = matches!(&paths, Some(p) if !p.is_empty());
        let whole_tree = crate::engine::scan_preempt::is_whole_tree(full, paths.as_deref());
        let wait = self.config.scan_wait;
        let queued_at = std::time::Instant::now();
        let mut store = match entry.lock_store(class, preempts, whole_tree, wait, || cancel.is_cancelled()) {
            Ok(guard) => guard,
            Err((end, waited)) => return self.wait_ended(end, entry.preemption.waiting_on(WAIT_SCAN), waited),
        };
        let pass_started = std::time::Instant::now();
        let _holding = entry.preemption.hold_pass(class, cancel, whole_tree);
        // Read under the lock: a full pass that finished while this scan waited has paid what the
        // index owed, and must not be paid for again. Named paths over blobs owed a verification
        // stay a scan of those paths, verifying theirs (`FullScanReason::widens_named_paths`). ~keep
        let escalation = if full {
            None
        } else if entry.rebuild_pending() {
            Some(store::FullScanReason::RebuildPending)
        } else if named {
            store.named_paths_full_scan_reason()
        } else {
            store.full_scan_reason()
        };
        let verify = verify || (named && escalation.is_none() && store.needs_full_scan());
        let escalated = escalation.filter(|_| named);
        let full = full || escalation.is_some();
        let incremental = matches!(paths, Some(ref p) if !full && !p.is_empty());
        if !incremental {
            let last = *entry.last_full.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((generation, last_mode, stats)) = last
                && generation > gen_before
                && (last_mode == EmbedMode::Inline || mode == EmbedMode::Deferred)
            {
                return Ok(PassEnd::coalesced(ScanStats {
                    escalated_to_full: escalated,
                    ..stats
                }));
            }
        }
        if cancel.is_cancelled() {
            return Ok(PassEnd::cancelled());
        }
        // The daemon owns the embedding engine for forwarded and hosted passes alike: a full Inline
        // pass releases only an engine it loaded and no search used (see `EmbedPass`).
        #[cfg(feature = "intelligence")]
        let _embed_pass = (matches!(mode, EmbedMode::Inline) && !incremental).then(crate::embeddings::begin_embed_pass);
        let scanned = if incremental {
            let paths = paths.as_deref().unwrap_or_default();
            let (root, observer) = (&entry.root, &mut scanner::NullObserver);
            if verify {
                scanner::scan_named_paths_with_observer_with_sink(
                    &self.events,
                    root,
                    &mut store,
                    &config,
                    paths,
                    mode,
                    cancel,
                    observer,
                    retrieval.clone(),
                )
            } else {
                scanner::scan_paths_with_observer_with_sink(
                    &self.events,
                    root,
                    &mut store,
                    &config,
                    paths,
                    mode,
                    cancel,
                    observer,
                    retrieval.clone(),
                )
            }
        } else {
            scanner::scan_with_observer_with_sink(
                &self.events,
                &entry.root,
                &mut store,
                &config,
                ScanSource::WorkingTree,
                mode,
                cancel,
                &mut scanner::NullObserver,
                retrieval,
            )
        };
        // Before the scan's error propagates: a poisoned handle fails every later commit for the life
        // of the daemon, so it has to be replaced whether or not this pass got to report it.
        self.recover_poisoned_index(entry, &mut store);
        let report = scanned?;
        if report.stats.displaced_artifacts() || std::mem::take(&mut store.reset_stale_schema) {
            self.notify_cleanup();
        }
        if !incremental && !report.cancelled && !report.cap_hit {
            entry.rebuild_pending.store(false, std::sync::atomic::Ordering::Release);
            store.index_rebuild_needed = false;
            let generation = entry.full_scan_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
            *entry.last_full.lock().unwrap_or_else(PoisonError::into_inner) = Some((generation, mode, report.stats));
        }
        let stats = ScanStats {
            escalated_to_full: escalated,
            ..report.stats
        };
        let slow = std::time::Duration::from_secs(5);
        if pass_started.elapsed() >= slow || queued_at.elapsed() >= slow {
            tracing::info!(
                class = ?class,
                named,
                whole_tree,
                escalated = ?escalated,
                incremental,
                verify,
                cancelled = report.cancelled,
                queued_ms = u64::try_from(pass_started.duration_since(queued_at).as_millis()).unwrap_or(u64::MAX),
                ran_ms = u64::try_from(pass_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "slow scan pass"
            );
        }
        Ok(PassEnd::ran(stats, report.cancelled || report.cap_hit))
    }

    fn notify_cleanup(&self) {
        if let Some(cleanup) = &self.cleanup {
            cleanup.notify();
        }
    }

    /// A hosted session's scan of `root`: [`Self::rescan_as`] under the pool's own drain token,
    /// so the host's stop / SIGTERM stops a hosted mid-scan within one file, as on the socket path.
    /// The `bool` says the pass was cancelled: it may have flushed a file map whose resolve pass never
    /// ran, which the caller must not present as a completed rescan.
    pub fn hosted_rescan(
        &self,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        self.rescan_as(target, paths, full, embed, verify, &self.scan_cancel)
    }

    /// Replace a poisoned code-index handle (a failed flush or commit; see
    /// [`IndexDb::is_poisoned`](crate::index::IndexDb::is_poisoned)) by reopening the database,
    /// which replays the journal into a fresh handle. When the reopen fails the entry is flagged
    /// for eviction, which [`Self::scan_workspace`] performs once this pass has released the store:
    /// removing it from the map here, with the store guard still held, would leave its index lock
    /// held so a concurrent open would fail `StoreError::Locked` instead of reopening, and no
    /// `Evicted` event would reach the host. Either way the status sidecar already reads partial,
    /// so the next open schedules a full scan.
    fn recover_poisoned_index(&self, entry: &WorkspaceEntry, store: &mut Store) {
        if !store.index_db.as_ref().is_some_and(crate::index::IndexDb::is_poisoned) {
            return;
        }
        tracing::warn!(root = %entry.root.display(), "index handle poisoned; reopening");
        // Hosted reads borrow the handle per call, so once it is revoked the reopen waits only for the
        // reads in flight. Another view of the group in this pool (a sibling worktree) keeps the
        // poisoned database open; the reopen then fails and this entry is evicted after the pass. ~keep
        entry.revoke_index();
        match store.reopen_index_db() {
            Ok(()) => *entry.index.write().unwrap_or_else(PoisonError::into_inner) = store.index_db.clone(),
            Err(error) => {
                tracing::error!(root = %entry.root.display(), %error, "index reopen failed; evicting the workspace after this pass");
                entry.evict_after_scan.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Run `f` against a workspace's open read-write [`Store`], opening it into the pool if cold.
    #[cfg(test)]
    pub fn with_workspace<R>(
        &self,
        target: impl Into<WorkspaceTarget>,
        f: impl FnOnce(&Store) -> R,
    ) -> Result<R, WorkspacePoolError> {
        let entry = self.get_or_open(target)?;
        let store = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(f(&store))
    }

    /// Reload `entry`'s config when its `basemind.toml` changed on disk since it was loaded.
    ///
    /// The stamp is advanced before the reload, so a file that fails to parse is reported once per
    /// edit rather than once per request, and the previous config stays in force until a good one
    /// lands. A hosted read stack with no live connection is dropped, when the edit changes what a scan
    /// reads or the watcher's debounce, so its next build picks the new config up; live sessions keep
    /// theirs until they reconnect, and the first connection after they leave rebuilds a stack whose
    /// recorded digest no longer matches. The scanner's thread pool is sized once per process, so a
    /// changed `scan_threads` only warns.
    pub fn refresh_config(&self, entry: &WorkspaceEntry) {
        let now = config::daemon::ConfigStamp::of(&entry.root);
        {
            let mut stamp = entry.config_stamp.lock().unwrap_or_else(PoisonError::into_inner);
            if *stamp == now {
                return;
            }
            *stamp = now;
        }
        let new = match config::daemon::load_daemon(&entry.root) {
            Ok(new) => new,
            Err(error) => {
                tracing::warn!(root = %entry.root.display(), %error, "config changed but does not load; keeping the previous config");
                return;
            }
        };
        let old = entry.config();
        if old.resources.scan_threads != new.resources.scan_threads {
            tracing::warn!(
                root = %entry.root.display(),
                "config changed: resources.scan_threads is fixed for the process lifetime; restart the daemon for it to take effect"
            );
        }
        tracing::info!(root = %entry.root.display(), stamp = %now, "config changed; reloaded");
        let stack_inputs_changed = config::rules::read_stack_digest(&old) != config::rules::read_stack_digest(&new);
        *entry.config.write().unwrap_or_else(PoisonError::into_inner) = std::sync::Arc::new(new);
        // A rebuilt stack owes a whole-tree catch-up pass, so an edit that changes nothing a scan reads
        // (a new file holding the defaults, an `[mcp]` tweak) must not shed it: the host would report
        // `rescanning` for a pass over the whole repository that finds nothing to do.
        if stack_inputs_changed && let Some(hosted) = self.hosted() {
            hosted.config_changed(&entry.key);
        }
    }

    /// Refuse a hot entry that cannot answer `target`: another identity, or another root. The
    /// workspace id names the cache directory and lock, so a second group id cannot be opened
    /// beside it, and serving the entry would answer from another group's index and memory. The
    /// same id hot under a different root would scan `entry.root` — another repository's tree —
    /// while reporting the requested path, so the root is compared too (canonicalized, since the
    /// entry records the resolved path it was opened at).
    pub fn check_identity(entry: &WorkspaceEntry, target: &WorkspaceTarget) -> Result<(), WorkspacePoolError> {
        if entry.identity != target.identity {
            return Err(WorkspacePoolError::IdentityConflict {
                workspace: target.identity.workspace.to_string(),
                open_group: entry.identity.group.to_string(),
                requested_group: target.identity.group.to_string(),
            });
        }
        // A root that does not canonicalize cannot be the entry's root: the entry holds a path
        // that resolved when it opened, and a vanished path names no tree to scan.
        let requested_root = target.root.canonicalize().unwrap_or_else(|_| target.root.clone());
        if entry.root != requested_root {
            return Err(WorkspacePoolError::RootConflict {
                workspace: target.identity.workspace.to_string(),
                open_root: entry.root.clone(),
                requested_root,
            });
        }
        Ok(())
    }

    /// Fetch the entry for `target`, opening it read-write and inserting it (evicting LRU past the
    /// cap) if cold. The returned `Arc` lets the caller run the scan after the map lock is dropped.
    ///
    /// The map key is the target's workspace id: the root-derived [`store::workspace_key`] when the
    /// caller supplied none, which canonicalizes internally, so two spellings of one repo
    /// (`/tmp/x` and `/private/tmp/x`, `/repo` and `/repo/..//repo`) collapse to one entry. Two
    /// caller-supplied ids at one root are two entries, each with its own cache directory and lock.
    /// An id names one workspace, so a request naming an id already hot with the SAME identity and
    /// the same resolved root is served that entry. A request naming it with a DIFFERENT group id is
    /// refused ([`WorkspacePoolError::IdentityConflict`]) — one workspace id names one cache directory
    /// and lock, so a second group's entry could not be opened beside it, and serving the hot one
    /// would answer from the wrong group index. A request naming the same id at a different root is
    /// refused too ([`WorkspacePoolError::RootConflict`]): the entry's scans read `entry.root`, so
    /// serving it would index another repository under the caller's identity.
    /// The entry's `root`, however, is the resolved path, because that is what gets opened and
    /// reported.
    pub fn get_or_open(
        &self,
        target: impl Into<WorkspaceTarget>,
    ) -> Result<std::sync::Arc<WorkspaceEntry>, WorkspacePoolError> {
        let target = target.into();
        let key = target.key().to_owned();
        {
            let hit = self.lock_map().get(&key).cloned();
            if let Some(entry) = hit {
                Self::check_identity(&entry, &target)?;
                self.refresh_config(&entry);
                return Ok(entry);
            }
        }
        let _opening = self.open_lock.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let map = self.lock_map();
            if let Some(entry) = map.get(&key) {
                Self::check_identity(entry, &target)?;
                return Ok(entry.clone());
            }
        }
        // The daemon's choke point for issue #62: relay, HTTP, the hosted read stack and every
        // forwarded rescan funnel through here, so refusing a non-project root here is what
        // actually stops the daemon opening `/` read-write and walking the whole filesystem.
        //
        // `root` arrives straight off the wire (`hello.root`), so everything below uses the
        // RESOLVED path the guard returns — never the raw one. Opening the raw path is how a client
        // sending `/..` got `/` opened read-write past a guard that had approved something else.
        let resolved = match config::root_guard::workspace_root_verdict_at(&target.root, &target.cache_dir()) {
            Ok(resolved) => resolved,
            Err(refusal) => {
                return Err(WorkspacePoolError::RootRefused {
                    root: target.root.clone(),
                    message: config::root_guard::refusal_message(&target.root, refusal),
                });
            }
        };
        let config_stamp = config::daemon::ConfigStamp::of(&resolved);
        let config = config::daemon::load_daemon(&resolved)?;
        let store = Store::open_with_identity(&resolved, VIEW_WORKING, LockHolder::Daemon, target.identity.clone())?;
        let rebuild_pending = store.index_rebuild_needed;
        if rebuild_pending {
            tracing::warn!(root = %resolved.display(), "index is empty over a populated file map; scheduling a full rebuild");
            store.mark_status_health(&crate::store::ScanHealth::partial("index rebuilding", 0, 0));
        }
        let entry = std::sync::Arc::new(WorkspaceEntry {
            index: std::sync::RwLock::new(store.index_db.clone()),
            store: Mutex::new(store),
            config: std::sync::RwLock::new(std::sync::Arc::new(config)),
            config_stamp: Mutex::new(config_stamp),
            root: resolved,
            identity: target.identity,
            key: key.clone(),
            last_used: Mutex::new(Instant::now()),
            full_scan_gen: std::sync::atomic::AtomicU64::new(0),
            rebuild_pending: std::sync::atomic::AtomicBool::new(rebuild_pending),
            last_full: Mutex::new(None),
            busy: std::sync::atomic::AtomicUsize::new(0),
            evict_after_scan: std::sync::atomic::AtomicBool::new(false),
            preemption: Preemption::default(),
            publish_turn: Mutex::new(()),
        });

        // Victims are dropped AFTER the map lock is released: the last `Arc` to an entry closes its
        // fjall database, which must not happen while every other request waits on the map.
        let mut evicted = Vec::new();
        let mut map = self.lock_map();
        while map.len() >= self.config.hot_cap {
            // ~keep Only evict entries with no live hosted connection and no in-flight scan or store
            // ~keep op — a hosted workspace must not be dropped from under an rmcp session, and a
            // ~keep scanning one still holds its index lock. If every entry is busy, exceed the cap
            // ~keep rather than evict an active one (the sweep reclaims it once it drains).
            let victim = map
                .values()
                .filter(|e| Self::evictable(e, self.hosted().as_deref()))
                .min_by_key(|e| e.last_used())
                .map(|e| e.key.clone());
            match victim.and_then(|key| map.remove(&key)) {
                Some(entry) => evicted.push(entry),
                None => break,
            }
        }
        map.insert(key, entry.clone());
        drop(map);
        evicted.iter().for_each(|victim| self.evict(victim));
        drop(evicted);
        Ok(entry)
    }

    /// Whether `entry` may be dropped: no in-flight operation and no live hosted connection.
    fn evictable(entry: &WorkspaceEntry, hosted: Option<&dyn HostedStacks>) -> bool {
        entry.evictable() && hosted.is_none_or(|hosted| hosted.live_conns(&entry.key) == 0)
    }

    /// Drop one entry from RAM: stop lending its index, report it, and let the host shed its stack.
    fn evict(&self, entry: &WorkspaceEntry) {
        entry.revoke_index();
        self.report_eviction(&entry.key, &entry.identity.workspace);
    }

    /// Remove `key` from the map and evict it after a scan that could not recover its index. The
    /// entry is dropped from the map, then closed — releasing its fjall lock — and only then
    /// reported, so a request that opens the root next finds the lock free rather than
    /// `StoreError::Locked`.
    fn evict_and_report(&self, key: &str) {
        let Some(entry) = self.lock_map().remove(key) else {
            return;
        };
        entry.revoke_index();
        let workspace = entry.identity.workspace.clone();
        let key = entry.key.clone();
        drop(entry);
        self.report_eviction(&key, &workspace);
    }

    /// Tell the event sink and the host that `key` left the pool.
    fn report_eviction(&self, key: &str, workspace: &crate::workspace_id::WorkspaceId) {
        self.events.emit(|| crate::events::EngineEvent::Evicted {
            workspace: workspace.clone(),
        });
        if let Some(hosted) = self.hosted() {
            hosted.evicted(key);
        }
    }

    /// Snapshot the hot workspaces for the host's status reply, most-recently-used first.
    pub fn accessed(&self) -> Vec<AccessedWorkspace> {
        let map = self.lock_map();
        let mut rows: Vec<AccessedWorkspace> = map
            .values()
            .map(|e| AccessedWorkspace {
                root: e.root.clone(),
                key: e.key.clone(),
                idle_secs: e.last_used().elapsed().as_secs(),
            })
            .collect();
        rows.sort_by_key(|r| r.idle_secs);
        rows
    }

    /// Evict every entry idle for at least `idle`, returning the count dropped. The staleness
    /// collector calls this to shed cold workspaces from RAM (their on-disk cache survives).
    pub fn evict_idle(&self, idle: Duration) -> usize {
        let mut map = self.lock_map();
        let stale: Vec<String> = map
            .values()
            .filter(|e| e.last_used().elapsed() >= idle && Self::evictable(e, self.hosted().as_deref()))
            .map(|e| e.key.clone())
            .collect();
        let removed: Vec<_> = stale.iter().filter_map(|key| map.remove(key)).collect();
        drop(map);
        removed.iter().for_each(|entry| self.evict(entry));
        let count = removed.len();
        drop(removed);
        count
    }

    /// Evict every evictable entry whose root is definitely gone from disk (`try_exists` says
    /// `Ok(false)`; an unreadable root or an unmounted volume is kept), returning the count dropped.
    /// A hot entry holds its workspace's writer lock, and `cache gc` never reaps a locked
    /// workspace, so a removed worktree's cache stayed unreapable until the idle clock ran out.
    pub fn evict_vanished_roots(&self) -> usize {
        let mut map = self.lock_map();
        let gone: Vec<String> = map
            .values()
            .filter(|e| matches!(e.root.try_exists(), Ok(false)) && Self::evictable(e, self.hosted().as_deref()))
            .map(|e| e.key.clone())
            .collect();
        let removed: Vec<_> = gone.iter().filter_map(|key| map.remove(key)).collect();
        drop(map);
        removed.iter().for_each(|entry| self.evict(entry));
        let count = removed.len();
        drop(removed);
        count
    }

    /// Drop the hosted read stack of every workspace idle for at least `idle`, KEEPING its hot
    /// store entry, and return the count dropped. The transport shell supplies the stacks; the core
    /// owns the idle clock and the live-connection pin, so one policy governs both kinds of
    /// eviction.
    pub fn evict_idle_read_stacks(&self, idle: Duration) -> usize {
        let Some(hosted) = self.hosted() else {
            return 0;
        };
        let mut dropped = 0;
        for entry in self.entries() {
            if hosted.live_conns(&entry.key) != 0 || entry.last_used().elapsed() < idle {
                continue;
            }
            if hosted.shed(&entry.key) {
                dropped += 1;
            }
        }
        dropped
    }

    /// [`Self::evict_idle_read_stacks`] past the pool's configured read-stack idle clock.
    pub fn evict_read_stacks_past_idle_ttl(&self) -> usize {
        self.evict_idle_read_stacks(self.config.read_stack_idle_ttl)
    }

    /// Number of hot workspaces currently held.
    pub fn len(&self) -> usize {
        self.lock_map().len()
    }

    /// Whether the pool holds no hot workspace.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The component refresh ([`WorkspacePool::refresh_resolution`]), a child module for the pool's seams.
#[path = "refresh_resolution.rs"]
mod refresh;

#[cfg(test)]
#[path = "workspace_pool_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "workspace_pool_config_tests.rs"]
mod config_tests;

#[cfg(test)]
#[path = "workspace_pool_rebuild_tests.rs"]
mod rebuild_tests;

#[cfg(test)]
#[path = "workspace_pool_events_tests.rs"]
mod events_tests;
