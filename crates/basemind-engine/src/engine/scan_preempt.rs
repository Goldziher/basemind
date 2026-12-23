//! Who may hold a workspace's store lock when two passes want it: a client-less background pass
//! (the boot catch-up, a watcher's whole-tree pass, the embedding follow-up) gives way to a pass a
//! client waits on.
//!
//! A whole-tree background pass on a large monorepo holds the writer for minutes, and every
//! named-path rescan queued behind it waited out [`PoolConfig::scan_wait`] and failed `rescan_busy`,
//! so an edit never became visible. A client-waited rescan of named paths now asks the running
//! background pass to stop ([`Preemption::preempt`]); the pass commits what it has, releases the
//! lock and runs again once no client is waiting ([`WorkspacePool::scan_workspace`]). A pass only
//! ever stops a background pass: client-waited scans queue behind each other as before. A
//! whole-tree client rescan does not preempt, and it does not queue a second walk of the tree
//! behind a whole-tree background pass either: such a pass is outstanding from its first attempt
//! until it ends on its own, preempted gaps included ([`Preemption::begin_whole_tree_pass`]). The
//! client waits [`WHOLE_TREE_JOIN_GRACE`] for it, and answers `Busy` naming it when it is still
//! running; a named-path scan that cannot get the lock within [`PoolConfig::scan_wait`] names the
//! background pass holding it and for how long.
//!
//! [`PoolConfig::scan_wait`]: crate::pool_config::PoolConfig::scan_wait

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use crate::blob_gc_gate::{WaitEnd, poll_acquire};
use crate::engine::workspace_pool::{WorkspaceEntry, WorkspacePool, WorkspacePoolError};
use crate::engine::workspace_target::WorkspaceTarget;
use crate::scanner::{ScanCancel, ScanStats};
use crate::store::Store;

/// How often a background pass looks whether the clients it yields to are done.
const YIELD_POLL: Duration = Duration::from_millis(25);

/// The first wait before a background pass that timed out on the store lock tries again.
const BUSY_BACKOFF_START: Duration = Duration::from_millis(250);

/// The longest wait between a background pass's attempts at a lock it timed out on.
const BUSY_BACKOFF_MAX: Duration = Duration::from_secs(5);

/// How long a whole-tree client rescan waits for a whole-tree background pass before it answers
/// `Busy`. That pass is already walking the tree the client asked about, so a pass of the client's
/// own queued behind it, or run in a gap between its attempts, would only repeat the work: the
/// client joins it when it ends within this grace and is told otherwise, at once, when it does not.
const WHOLE_TREE_JOIN_GRACE: Duration = Duration::from_secs(3);

/// Whether anyone waits for a scan's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanClass {
    /// A client (a socket rescan, an `index_rescan` call) waits for the result.
    Client,
    /// Nobody waits: the daemon's own catch-up, watcher and embedding passes.
    Background,
}

/// How one attempt of a pass ended.
#[derive(Debug)]
pub(super) struct PassEnd {
    pub(super) stats: ScanStats,
    /// The pass was stopped by its token, or by the candidate cap.
    pub(super) cancelled: bool,
    /// The counts are another pass's, which finished while this one waited for the lock: this
    /// attempt did no work of its own.
    pub(super) coalesced: bool,
}

impl PassEnd {
    /// An attempt stopped before it scanned anything.
    pub(super) fn cancelled() -> Self {
        Self {
            stats: ScanStats::default(),
            cancelled: true,
            coalesced: false,
        }
    }

    /// An attempt that scanned and counted `stats`.
    pub(super) fn ran(stats: ScanStats, cancelled: bool) -> Self {
        Self {
            stats,
            cancelled,
            coalesced: false,
        }
    }

    /// An attempt answered with the counts of the whole-tree pass that finished meanwhile.
    pub(super) fn coalesced(stats: ScanStats) -> Self {
        Self {
            stats,
            cancelled: false,
            coalesced: true,
        }
    }
}

/// The background pass that holds a store lock.
#[derive(Debug)]
struct Holder {
    /// Its token, which a client trips to preempt it.
    cancel: ScanCancel,
    /// When it took the lock.
    since: Instant,
    /// It walks the whole tree, not a set of named paths.
    whole_tree: bool,
}

/// The claims on one workspace's store lock, kept on its entry.
#[derive(Debug, Default)]
pub struct Preemption {
    /// The background pass that holds the store lock now.
    holder: Mutex<Option<Holder>>,
    /// Client-waited scans that have not yet taken the store lock.
    clients: AtomicUsize,
    /// Whole-tree background passes under way, from their first attempt to their end: unlike
    /// [`holder`](Self::holder) they count while the pass waits its turn or sits out a retry.
    whole_tree_passes: AtomicUsize,
}

/// A client-waited scan that has not yet taken the store lock; background passes yield while any
/// exists. Ends when dropped.
struct ClientWait<'a>(&'a Preemption);

impl Drop for ClientWait<'_> {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A whole-tree background pass that is under way, attempts and the gaps between them alike; ends
/// when dropped.
pub(super) struct WholeTreePass(Arc<Preemption>);

impl Drop for WholeTreePass {
    fn drop(&mut self) {
        self.0.whole_tree_passes.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The registration of the background pass holding the store lock; ends when dropped.
pub struct BackgroundHold<'a>(&'a Preemption);

impl Drop for BackgroundHold<'_> {
    fn drop(&mut self) {
        *self.0.holder.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Preemption {
    fn client_wait(&self) -> ClientWait<'_> {
        self.clients.fetch_add(1, Ordering::AcqRel);
        ClientWait(self)
    }

    fn clients_waiting(&self) -> bool {
        self.clients.load(Ordering::Acquire) > 0
    }

    /// Ask the background pass holding the store lock, if any, to stop at its next per-file check.
    fn preempt(&self) {
        if let Some(holder) = self.holder.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            holder.cancel.cancel();
        }
    }

    /// [`preempt`](Self::preempt) for a whole-tree client: it stops the holder only when that is a
    /// pass over named paths. A whole-tree holder is joined, not stopped (see
    /// [`WHOLE_TREE_JOIN_GRACE`]).
    fn preempt_named(&self) {
        if let Some(holder) = self.holder.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
            && !holder.whole_tree
        {
            holder.cancel.cancel();
        }
    }

    /// What a scan that timed out on the store lock was waiting for: `behind` (the generic holder),
    /// and when a background pass holds it, that pass and how long it has.
    pub(super) fn waiting_on(&self, behind: &str) -> String {
        match self.holder.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            Some(holder) if holder.whole_tree => format!(
                "{behind} (a whole-tree background pass that has held it for {:.1}s and is still indexing the tree; \
                 a second whole-tree pass is not queued behind it)",
                holder.since.elapsed().as_secs_f64()
            ),
            Some(holder) => format!(
                "{behind} (a background pass that has held it for {:.1}s)",
                holder.since.elapsed().as_secs_f64()
            ),
            None if self.whole_tree_passes.load(Ordering::Acquire) > 0 => format!(
                "{behind} (a whole-tree background pass that is still indexing the tree; \
                 a second whole-tree pass is not queued behind it)"
            ),
            None => behind.to_owned(),
        }
    }

    /// Register a whole-tree background pass for as long as the guard lives.
    pub(super) fn begin_whole_tree_pass(self: &Arc<Self>) -> WholeTreePass {
        self.whole_tree_passes.fetch_add(1, Ordering::AcqRel);
        WholeTreePass(Arc::clone(self))
    }

    /// Whether a whole-tree background pass is under way: holding the store lock or not.
    fn whole_tree_outstanding(&self) -> bool {
        self.whole_tree_passes.load(Ordering::Acquire) > 0
            || self
                .holder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|holder| holder.whole_tree)
    }

    /// Wait until no client waits for the store lock, or `cancelled` says stop.
    fn yield_to_clients(&self, cancelled: impl Fn() -> bool) {
        while self.clients_waiting() && !cancelled() {
            std::thread::sleep(YIELD_POLL);
        }
    }

    /// Register `pass` as the holder a client may preempt, when `class` is background.
    pub fn hold(&self, class: ScanClass, pass: &ScanCancel) -> Option<BackgroundHold<'_>> {
        self.hold_pass(class, pass, false)
    }

    /// [`hold`](Self::hold), saying whether the pass walks the whole tree (`whole_tree`).
    pub(super) fn hold_pass(
        &self,
        class: ScanClass,
        pass: &ScanCancel,
        whole_tree: bool,
    ) -> Option<BackgroundHold<'_>> {
        (class == ScanClass::Background).then(|| {
            *self.holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(Holder {
                cancel: pass.clone(),
                since: Instant::now(),
                whole_tree,
            });
            BackgroundHold(self)
        })
    }
}

impl WorkspaceEntry {
    /// Take the store lock for a pass of `class`, waiting at most `bound`.
    ///
    /// A client-waited pass is counted while it waits. When it names paths (`preempts`) it also asks
    /// the background pass holding the lock to stop, on every poll, so a holder that registered
    /// after the first ask is still reached. A background pass lets the clients ahead of it go
    /// first, here and again on every poll.
    ///
    /// A whole-tree client (`whole_tree_client`) does neither while a whole-tree background pass is
    /// under way, holding the lock or waiting its turn: it is not counted (the pass does not yield to
    /// it) and does not take a free lock either, since its own walk would repeat that pass's. It
    /// waits [`WHOLE_TREE_JOIN_GRACE`] for the pass to end and then gives up as timed out, reporting
    /// its whole wait, the time spent before that pass appeared included. The check runs on every poll, so a pass that starts after the client
    /// arrived is seen too. Behind a background pass over named paths (a batch of the embedding
    /// catch-up) it is an ordinary client: it asks that pass to stop, as a named client does.
    pub(super) fn lock_store(
        &self,
        class: ScanClass,
        preempts: bool,
        whole_tree_client: bool,
        bound: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<MutexGuard<'_, Store>, (WaitEnd, Duration)> {
        let claims = &self.preemption;
        let client = class == ScanClass::Client;
        let joins = client && whole_tree_client;
        let mut waiting = (client && !joins).then(|| claims.client_wait());
        if class == ScanClass::Background {
            claims.yield_to_clients(&cancelled);
        }
        let entered = Instant::now();
        let mut behind_pass_since: Option<Instant> = None;
        let grace_spent = Cell::new(false);
        let outcome = poll_acquire(
            bound,
            || cancelled() || grace_spent.get(),
            || {
                if joins {
                    if claims.whole_tree_outstanding() {
                        waiting = None;
                        let since = *behind_pass_since.get_or_insert_with(Instant::now);
                        grace_spent.set(since.elapsed() >= WHOLE_TREE_JOIN_GRACE);
                        return None;
                    }
                    behind_pass_since = None;
                    waiting.get_or_insert_with(|| claims.client_wait());
                }
                if class == ScanClass::Background && claims.clients_waiting() {
                    return None;
                }
                match self.store.try_lock() {
                    Ok(guard) => Some(guard),
                    Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
                    Err(TryLockError::WouldBlock) => {
                        if preempts {
                            claims.preempt();
                        } else if joins {
                            claims.preempt_named();
                        }
                        None
                    }
                }
            },
        );
        outcome.map_err(|end| match end {
            WaitEnd::Cancelled if grace_spent.get() && !cancelled() => (WaitEnd::TimedOut, entered.elapsed()),
            end => (end, bound),
        })
    }
}

impl WorkspacePool {
    /// [`rescan_as`](Self::rescan_as) for a pass nobody waits for: it yields the workspace's store
    /// to client-waited rescans, and is resumed after each one until it ends on its own.
    ///
    /// The returned `bool` says the pass was cancelled by `cancel` (the drain), never by a client
    /// that preempted it (the pass resumed) and never by a limit on resumes (there is none). The
    /// counts are those of every attempt. A timeout on the lock is retried, not returned; a failure
    /// after earlier attempts committed work is [`WorkspacePoolError::AfterPartialPass`], which
    /// carries their counts.
    pub fn rescan_background(
        &self,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        cancel: &ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        self.rescan_classed(target, paths, full, embed, verify, ScanClass::Background, cancel)
    }

    /// The scan of `rescan_as` / `rescan_background`, on the span and with the memory release both
    /// share.
    #[allow(
        clippy::too_many_arguments,
        reason = "a rescan's switches plus the pass's class and token"
    )]
    pub(super) fn rescan_classed(
        &self,
        target: impl Into<WorkspaceTarget>,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        class: ScanClass,
        cancel: &ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        let target = target.into();
        let _span =
            crate::spans::op_in_view_of("rescan", &target.identity.workspace, crate::store::VIEW_WORKING).entered();
        let outcome = self.scan_resumably(&target, paths, full, embed, verify, class, cancel);
        // The scan stopped itself at the footprint hard ceiling: shed every hosted read stack with
        // no live connection too, then hand the pages back below. A rebuild reads the same blobs.
        if let Ok((stats, _)) = &outcome
            && stats.footprint_ceiling_hit
        {
            let dropped = self.evict_idle_read_stacks(Duration::ZERO);
            tracing::warn!(dropped, "footprint hard ceiling hit: shed idle hosted read stacks");
        }
        crate::allocator::release_unused_memory_everywhere();
        outcome
    }

    /// One pass of a client, or a background pass resumed each time a client preempts it.
    #[allow(
        clippy::too_many_arguments,
        reason = "a rescan's switches plus the pass's class and token"
    )]
    fn scan_resumably(
        &self,
        target: &WorkspaceTarget,
        paths: Option<Vec<PathBuf>>,
        full: bool,
        embed: bool,
        verify: bool,
        class: ScanClass,
        cancel: &ScanCancel,
    ) -> Result<(ScanStats, bool), WorkspacePoolError> {
        if class == ScanClass::Client {
            return self
                .scan_workspace(target, paths, full, embed, verify, class, cancel)
                .map(|end| (end.stats, end.cancelled));
        }
        // A whole-tree pass is registered before its first attempt and until it ends for good, on the
        // claims of its workspace key, so a whole-tree client sees it while it waits its turn or sits
        // out a retry, not only while it holds the lock. The claims do not own the workspace entry:
        // a forced eviction between attempts can still free the store lock for the reopen.
        let claims = self.preemption_for(target.key());
        let mut registered = is_whole_tree(full, paths.as_deref()).then(|| claims.begin_whole_tree_pass());
        resume_background(
            cancel,
            |pass| {
                let end = self.scan_workspace(target, paths.clone(), full, embed, verify, class, pass)?;
                // A named pass that escalated walked the whole tree: it is one from here on.
                if registered.is_none() && end.stats.escalated_to_full.is_some() {
                    registered = Some(claims.begin_whole_tree_pass());
                }
                Ok(end)
            },
            |wait| pause_unless(cancel, wait),
        )
    }
}

/// Whether a pass over `paths` walks the whole tree: a full pass, or one that names no path.
pub(super) fn is_whole_tree(full: bool, paths: Option<&[PathBuf]>) -> bool {
    full || paths.is_none_or(<[PathBuf]>::is_empty)
}

/// Run `attempt` until the background pass it stands for ends on its own or `cancel` (the drain)
/// stops it, and report the counts of every attempt.
///
/// Each attempt gets a token of its own, a child of `cancel`: only a client's preemption trips that
/// token and not `cancel`, and such an attempt is run again. There is no bound on how often: a
/// resume starts only once no client waits, each one skips what the last committed, and the drain
/// ends the loop. An attempt that timed out on the lock ([`WorkspacePoolError::Busy`]) is retried
/// after `pause`, with a growing wait, rather than dropping the work the earlier attempts did. Any
/// other failure after an attempt committed work carries that work's counts.
fn resume_background(
    cancel: &ScanCancel,
    mut attempt: impl FnMut(&ScanCancel) -> Result<PassEnd, WorkspacePoolError>,
    mut pause: impl FnMut(Duration),
) -> Result<(ScanStats, bool), WorkspacePoolError> {
    let mut total = ScanStats::default();
    let mut ran = false;
    let mut backoff = BUSY_BACKOFF_START;
    loop {
        let pass = cancel.child();
        match attempt(&pass) {
            Ok(end) => {
                ran = true;
                backoff = BUSY_BACKOFF_START;
                total = accumulate(total, &end);
                let preempted = end.cancelled && pass.is_cancelled() && !cancel.is_cancelled();
                if !preempted {
                    return Ok((total, end.cancelled));
                }
                tracing::debug!("background scan yielded the workspace to a client rescan; resuming it");
            }
            Err(WorkspacePoolError::Busy { waiting_on, waited }) => {
                if cancel.is_cancelled() {
                    return Ok((total, true));
                }
                tracing::debug!(%waiting_on, ?waited, ?backoff, "background scan timed out on the workspace; retrying");
                pause(backoff);
                backoff = (backoff * 2).min(BUSY_BACKOFF_MAX);
            }
            Err(error) if ran => {
                return Err(WorkspacePoolError::AfterPartialPass {
                    partial: Box::new(total),
                    source: Box::new(error),
                });
            }
            Err(error) => return Err(error),
        }
    }
}

/// Sleep `wait`, in short steps that end early once `cancel` trips.
fn pause_unless(cancel: &ScanCancel, wait: Duration) {
    let until = Instant::now() + wait;
    while !cancel.is_cancelled() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(YIELD_POLL));
    }
}

/// `end`'s counters with the counts of `earlier` added: what a resumed pass did in all. An attempt
/// that only coalesced with another pass's result did no work of its own and adds nothing.
fn accumulate(earlier: ScanStats, end: &PassEnd) -> ScanStats {
    if end.coalesced {
        return earlier;
    }
    let later = end.stats;
    ScanStats {
        scanned: earlier.scanned + later.scanned,
        updated: earlier.updated + later.updated,
        updated_with_warnings: earlier.updated_with_warnings + later.updated_with_warnings,
        removed: earlier.removed + later.removed,
        tier_migrated: earlier.tier_migrated + later.tier_migrated,
        refreshed_extraction: earlier.refreshed_extraction + later.refreshed_extraction,
        docs_indexed: earlier.docs_indexed + later.docs_indexed,
        docs_degraded: earlier.docs_degraded + later.docs_degraded,
        docs_text_fallback: earlier.docs_text_fallback + later.docs_text_fallback,
        doc_timeouts: earlier.doc_timeouts + later.doc_timeouts,
        footprint_ceiling_hit: earlier.footprint_ceiling_hit || later.footprint_ceiling_hit,
        escalated_to_full: later.escalated_to_full.or(earlier.escalated_to_full),
        ..later
    }
}

#[cfg(test)]
#[path = "scan_preempt_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "scan_preempt_pass_tests.rs"]
mod pass_tests;
