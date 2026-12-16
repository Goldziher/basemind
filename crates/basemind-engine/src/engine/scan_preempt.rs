//! Who may hold a workspace's store lock when two passes want it: a client-less background pass
//! (the boot catch-up, a watcher's whole-tree pass, the embedding follow-up) gives way to a pass a
//! client waits on.
//!
//! A whole-tree background pass on a large monorepo holds the writer for minutes, and every
//! named-path rescan queued behind it waited out [`PoolConfig::scan_wait`] and failed `rescan_busy`,
//! so an edit never became visible. A client-waited rescan of named paths now asks the running
//! background pass to stop ([`Preemption::preempt`]); the pass commits what it has, releases the
//! lock and runs again once no client is waiting ([`WorkspacePool::scan_workspace`]). A pass only
//! ever stops a background pass: client-waited scans queue behind each other as before.
//!
//! [`PoolConfig::scan_wait`]: crate::pool_config::PoolConfig::scan_wait

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use crate::blob_gc_gate::{WaitEnd, poll_acquire};
use crate::engine::workspace_pool::{WorkspaceEntry, WorkspacePool, WorkspacePoolError};
use crate::engine::workspace_target::WorkspaceTarget;
use crate::scanner::{ScanCancel, ScanStats};
use crate::store::Store;

/// How often a background pass looks whether the clients it yields to are done.
const YIELD_POLL: Duration = Duration::from_millis(25);

/// How many times one background pass is resumed after clients preempted it. Each resume starts only
/// once no client is waiting, so the bound is reached by clients arriving back to back, not by a
/// single busy one.
const MAX_RESUMES: usize = 64;

/// Whether anyone waits for a scan's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanClass {
    /// A client (a socket rescan, an `index_rescan` call) waits for the result.
    Client,
    /// Nobody waits: the daemon's own catch-up, watcher and embedding passes.
    Background,
}

/// The claims on one workspace's store lock, kept on its entry.
#[derive(Debug, Default)]
pub struct Preemption {
    /// The token of the background pass that holds the store lock now.
    holder: Mutex<Option<ScanCancel>>,
    /// Client-waited scans that have not yet taken the store lock.
    clients: AtomicUsize,
}

/// A client-waited scan that has not yet taken the store lock; background passes yield while any
/// exists. Ends when dropped.
struct ClientWait<'a>(&'a Preemption);

impl Drop for ClientWait<'_> {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::AcqRel);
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
            holder.cancel();
        }
    }

    /// Wait until no client waits for the store lock, or `cancelled` says stop.
    fn yield_to_clients(&self, cancelled: impl Fn() -> bool) {
        while self.clients_waiting() && !cancelled() {
            std::thread::sleep(YIELD_POLL);
        }
    }

    /// Register `pass` as the holder a client may preempt, when `class` is background.
    pub fn hold(&self, class: ScanClass, pass: &ScanCancel) -> Option<BackgroundHold<'_>> {
        (class == ScanClass::Background).then(|| {
            *self.holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(pass.clone());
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
    pub(super) fn lock_store(
        &self,
        class: ScanClass,
        preempts: bool,
        bound: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<MutexGuard<'_, Store>, WaitEnd> {
        let claims = &self.preemption;
        let _waiting = (class == ScanClass::Client).then(|| claims.client_wait());
        if class == ScanClass::Background {
            claims.yield_to_clients(&cancelled);
        }
        poll_acquire(bound, &cancelled, || {
            if class == ScanClass::Background && claims.clients_waiting() {
                return None;
            }
            match self.store.try_lock() {
                Ok(guard) => Some(guard),
                Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => {
                    if preempts {
                        claims.preempt();
                    }
                    None
                }
            }
        })
    }
}

impl WorkspacePool {
    /// [`rescan_as`](Self::rescan_as) for a pass nobody waits for: it yields the workspace's store
    /// to client-waited rescans, and is resumed after each one until it ends on its own.
    ///
    /// The returned `bool` says the pass was cancelled by `cancel` (the drain), never by a client
    /// that preempted it: the pass resumed. The counts are those of every attempt.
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
    #[allow(clippy::too_many_arguments, reason = "a rescan's switches plus the pass's class and token")]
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
        crate::allocator::release_unused_memory();
        outcome
    }

    /// One pass of a client, or a background pass resumed each time a client preempts it.
    #[allow(clippy::too_many_arguments, reason = "a rescan's switches plus the pass's class and token")]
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
            return self.scan_workspace(target, paths, full, embed, verify, class, cancel);
        }
        let mut total = ScanStats::default();
        for _ in 0..MAX_RESUMES {
            // Only a client's preemption trips this token and not `cancel`: the footprint ceiling
            // stops the scan through a token of the scan's own.
            let pass = cancel.child();
            let (stats, cancelled) = self.scan_workspace(target, paths.clone(), full, embed, verify, class, &pass)?;
            total = accumulate(total, stats);
            let preempted = cancelled && pass.is_cancelled() && !cancel.is_cancelled();
            if !preempted {
                return Ok((total, cancelled));
            }
            tracing::debug!("background scan yielded the workspace to a client rescan; resuming it");
        }
        Ok((total, true))
    }
}

/// `later`'s counters with the file counts of `earlier` added: what a resumed pass did in all.
fn accumulate(earlier: ScanStats, later: ScanStats) -> ScanStats {
    ScanStats {
        scanned: earlier.scanned + later.scanned,
        updated: earlier.updated + later.updated,
        removed: earlier.removed + later.removed,
        docs_indexed: earlier.docs_indexed + later.docs_indexed,
        ..later
    }
}

#[cfg(test)]
#[path = "scan_preempt_tests.rs"]
mod tests;
