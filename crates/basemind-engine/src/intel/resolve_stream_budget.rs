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
    /// A file of up to 128 KiB is warmed, and 64 KiB of source resolves at once. At the stack-graph
    /// cost estimate (8 KiB of state per source byte) that is about 1 GB for the one file at the size
    /// cap, which runs alone because a weight over the capacity is clamped to it, and about 512 MB for
    /// any mix of smaller files. Files above the
    /// cap are resolved by the pass, one at a time with the whole stack-graph budget. The queue holds
    /// descriptors, not source, so its byte bound only limits how far extraction runs ahead of the
    /// resolving threads; queued plus resolving work is therefore at most `queue_bytes` plus
    /// `in_flight_bytes` of source.
    pub(crate) const DEFAULT: Self = Self {
        queue_bytes: 16 << 20,
        max_file_bytes: 128 << 10,
        in_flight_bytes: 64 << 10,
    };

    /// Source bytes the warm-up holds at most, queued and resolving together.
    #[cfg(test)]
    pub(crate) const fn ceiling_bytes(&self) -> u64 {
        self.queue_bytes + self.in_flight_bytes
    }
}

/// Source bytes the warm-up resolves between two returns of freed pages to the OS.
pub(crate) const RELEASE_EVERY_BYTES: u64 = 1 << 20;

/// Counts the source bytes resolved since the last release, across the warm-up threads, and says
/// when enough have gone by that the freed arenas should be handed back.
///
/// A warm-up thread frees its stack graphs into its own allocator heap, and the heap keeps the
/// pages until the thread collects, so without a release the extract phase carries every
/// thread's high-water mark.
#[derive(Default)]
pub(crate) struct ReleaseMeter {
    pending: AtomicU64,
}

impl ReleaseMeter {
    /// Count `bytes` more resolved. True for exactly one caller each time the count reaches
    /// `every`; that caller releases, and the count restarts.
    pub(crate) fn note(&self, bytes: u64, every: u64) -> bool {
        let mut release = false;
        let _ = self
            .pending
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |pending| {
                let total = pending.saturating_add(bytes);
                release = total >= every;
                Some(if release { 0 } else { total })
            });
        release
    }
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
