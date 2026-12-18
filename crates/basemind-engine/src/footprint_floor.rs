//! A footprint baseline for a long pass.
//!
//! The footprint gate parks work while the process is over `max_footprint_mb`. A daemon that
//! finished its first scan already holds more than the ceiling (the allocator keeps what the scan
//! grew to), so every later admission waited out the whole `max_wait` and narrowed the drive chunk,
//! a cost paid per batch for memory no batch allocated. A pass that measures the footprint it starts
//! from gates on growth over that baseline instead.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::memory_probe::MemoryProbe;

/// The baseline of the pass in progress, in bytes; `0` when no pass declared one.
static BASELINE_BYTES: AtomicU64 = AtomicU64::new(0);

/// The growth over a baseline that is tolerated, as a divisor of the configured ceiling.
const GROWTH_DIVISOR: u64 = 4;

/// The ceiling an admission compares the footprint with: `limit` when the baseline fits under it,
/// else the baseline plus a quarter of `limit` of growth. A disabled gate (`limit == 0`) stays so.
pub(crate) fn effective_ceiling(limit: u64, baseline: u64) -> u64 {
    if limit == 0 || baseline <= limit {
        return limit;
    }
    baseline.saturating_add(limit / GROWTH_DIVISOR)
}

/// The ceiling for `limit` under the pass in progress.
pub(crate) fn ceiling_for(limit: u64) -> u64 {
    effective_ceiling(limit, BASELINE_BYTES.load(Ordering::Relaxed))
}

/// Holds a baseline for a pass; the gate returns to the plain ceiling when it drops.
#[must_use = "the baseline applies only while the guard is held"]
pub struct FloorGuard(());

impl FloorGuard {
    /// Take the footprint the scan's probe reads now as the pass's baseline. Without a readable footprint no
    /// baseline is set.
    pub fn measure() -> Self {
        Self::at(
            crate::memory_probe::current_probe()
                .reading()
                .map_or(0, |reading| reading.used_bytes),
        )
    }

    fn at(baseline: u64) -> Self {
        BASELINE_BYTES.store(baseline, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for FloorGuard {
    fn drop(&mut self) {
        BASELINE_BYTES.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[path = "footprint_floor_tests.rs"]
mod tests;
