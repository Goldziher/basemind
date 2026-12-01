//! The two byte bounds of the resolve warm-up: how much source may wait in its queue, and how much
//! may be resolving at once.
//!
//! Resolution memory scales with source size (a stack graph of a 100-200 KB file holds 1-2 GB), so
//! counting files bounds nothing: a queue of 8192 files may hold a few KB each or a few hundred.
//! Both bounds are in source bytes, the unit the cost follows.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// The bounds one warm-up runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WarmLimits {
    /// Source bytes that may wait in the queue; a file past it is left to the pass.
    pub(crate) queue_bytes: u64,
    /// Largest file the warm-up resolves. A bigger one is left to the pass, which resolves it with
    /// the whole stack-graph budget and nothing else running.
    pub(crate) max_file_bytes: u64,
    /// Source bytes that may be resolving at once across the warm-up threads.
    pub(crate) in_flight_bytes: u64,
}

impl WarmLimits {
    /// About 256 KiB of source resolving at once is on the order of 2 GB of stack-graph state at the
    /// measured cost per byte; the queue holds a few seconds of that work, not the whole backlog. The
    /// in-flight bound equals the largest warmed file, so one such file always fits and runs alone
    /// (`acquire` also clamps a heavier weight to the capacity, so nothing waits forever).
    pub(crate) const DEFAULT: Self = Self {
        queue_bytes: 32 << 20,
        max_file_bytes: 256 << 10,
        in_flight_bytes: 256 << 10,
    };
}

/// Source bytes waiting in the queue, bounded.
#[derive(Default)]
pub(crate) struct QueuedBytes {
    queued: AtomicU64,
}

impl QueuedBytes {
    /// Count `size` more bytes as queued, or refuse (counting nothing) when that would pass `cap`.
    pub(crate) fn try_reserve(&self, size: u64, cap: u64) -> bool {
        let mut current = self.queued.load(Ordering::Relaxed);
        loop {
            let next = current.saturating_add(size);
            if next > cap {
                return false;
            }
            match self
                .queued
                .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(seen) => current = seen,
            }
        }
    }

    /// `size` queued bytes left the queue.
    pub(crate) fn release(&self, size: u64) {
        self.queued.fetch_sub(size, Ordering::Relaxed);
    }

    /// Bytes counted as queued right now.
    #[cfg(test)]
    pub(crate) fn get(&self) -> u64 {
        self.queued.load(Ordering::Relaxed)
    }
}

/// A byte budget the warm-up threads draw from while they resolve a file.
pub(crate) struct InFlightBudget {
    capacity: u64,
    used: Mutex<u64>,
    freed: Condvar,
}

/// Bytes held against an [`InFlightBudget`] until dropped.
pub(crate) struct Slot<'a> {
    budget: &'a InFlightBudget,
    weight: u64,
}

impl InFlightBudget {
    pub(crate) const fn new(capacity: u64) -> Self {
        Self {
            capacity,
            used: Mutex::new(0),
            freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, u64> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until `weight` bytes fit beside what is held, then hold them. A weight over the whole
    /// capacity is clamped to it, so it runs alone and never waits forever.
    pub(crate) fn acquire(&self, weight: u64) -> Slot<'_> {
        let weight = weight.min(self.capacity);
        let mut used = self.lock();
        while used.saturating_add(weight) > self.capacity {
            used = self.freed.wait(used).unwrap_or_else(PoisonError::into_inner);
        }
        *used += weight;
        Slot { budget: self, weight }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *self.budget.lock() -= self.weight;
        self.budget.freed.notify_all();
    }
}

#[cfg(test)]
#[path = "resolve_stream_budget_tests.rs"]
mod tests;
