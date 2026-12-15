//! The gate between scans that write blobs and the sweep that deletes them.
//!
//! A scan writes a file's blob before the file map that references it, and the sweep counts
//! references from the file maps: a sweep that lands in between reaps a blob a scan is about to
//! vouch for. Every scan a host runs holds the shared side for its whole duration, whichever way it
//! was started; the sweep takes the exclusive side.
//!
//! A plain lock, not an async one: scans run on blocking threads. The sweep's wait is bounded and
//! never queues, so a scan that never ends starves a sweep cycle instead of wedging the maintenance
//! loop, and a waiting sweep never holds up a scan.
//!
//! A host that runs scans takes the shared side itself, or opens its workspaces through a pool that
//! does. [`BlobGcGate::register_host`] records that such a host exists; a
//! [`GcScheduler`](crate::gc_scheduler::GcScheduler) refuses to start on a gate with none, so a
//! sweep that no scan knows about is never scheduled by accident.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

/// How often a waiting sweep looks again.
const SWEEP_POLL: Duration = Duration::from_millis(10);

/// Why a bounded wait ended without what it waited for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitEnd {
    /// The bound passed.
    TimedOut,
    /// The caller's cancel flag tripped first.
    Cancelled,
}

/// Run `attempt` every [`SWEEP_POLL`] until it yields a value, `bound` passes or `cancelled` says
/// stop. `attempt` runs once before either is looked at, so a free resource is taken at once.
pub(crate) fn poll_acquire<T>(
    bound: Duration,
    cancelled: impl Fn() -> bool,
    mut attempt: impl FnMut() -> Option<T>,
) -> Result<T, WaitEnd> {
    let deadline = Instant::now().checked_add(bound);
    loop {
        if let Some(value) = attempt() {
            return Ok(value);
        }
        if cancelled() {
            return Err(WaitEnd::Cancelled);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(WaitEnd::TimedOut);
        }
        std::thread::sleep(SWEEP_POLL);
    }
}

/// The reader/writer permit that serialises the blob sweep against scans.
#[derive(Debug, Default)]
pub struct BlobGcGate {
    lock: RwLock<()>,
    hosts: AtomicUsize,
}

/// Proof that a host takes the gate's shared side around its scans; released on drop.
#[derive(Debug)]
pub struct GateRegistration {
    gate: Arc<BlobGcGate>,
}

impl Drop for GateRegistration {
    fn drop(&mut self) {
        self.gate.hosts.fetch_sub(1, Ordering::AcqRel);
    }
}

impl BlobGcGate {
    /// Hold off the sweep while a scan runs. Blocks while a sweep is running, and records that wait
    /// on the current `op` span.
    pub fn scanning(&self) -> RwLockReadGuard<'_, ()> {
        match self.lock.try_read() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = Instant::now();
                let guard = self.lock.read().unwrap_or_else(PoisonError::into_inner);
                crate::spans::record_wait(started.elapsed());
                guard
            }
        }
    }

    /// [`scanning`](Self::scanning), giving up after `bound` while a sweep runs, or as soon as
    /// `cancelled` says stop.
    pub fn scanning_within(
        &self,
        bound: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Result<RwLockReadGuard<'_, ()>, WaitEnd> {
        let started = Instant::now();
        let guard = poll_acquire(bound, cancelled, || match self.lock.try_read() {
            Ok(guard) => Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        })?;
        if started.elapsed() >= SWEEP_POLL {
            crate::spans::record_wait(started.elapsed());
        }
        Ok(guard)
    }

    /// The right to sweep, once no scan is running, or `None` when scans kept it for all of
    /// `bound`.
    pub fn try_sweep(&self, bound: Duration) -> Option<RwLockWriteGuard<'_, ()>> {
        let deadline = Instant::now().checked_add(bound);
        let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        loop {
            match self.lock.try_write() {
                Ok(guard) => return Some(guard),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) if expired() => return None,
                Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(SWEEP_POLL),
            }
        }
    }

    /// Record that a host takes [`scanning`](Self::scanning) around every scan it runs. The record
    /// lasts as long as the returned registration.
    pub fn register_host(self: &Arc<Self>) -> GateRegistration {
        self.hosts.fetch_add(1, Ordering::AcqRel);
        GateRegistration { gate: Arc::clone(self) }
    }

    /// Whether a host has registered and not yet dropped its registration.
    pub fn has_host(&self) -> bool {
        self.hosts.load(Ordering::Acquire) > 0
    }
}

#[cfg(test)]
#[path = "blob_gc_gate_tests.rs"]
mod tests;
