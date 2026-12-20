//! A footprint baseline for a long pass.
//!
//! The footprint gate parks work while the process is over `max_footprint_mb`. A daemon that
//! finished its first scan already holds more than the ceiling (the allocator keeps what the scan
//! grew to), so every later admission waited out the whole `max_wait` and narrowed the drive chunk,
//! a cost paid per batch for memory no batch allocated. A pass that measures the footprint it starts
//! from gates on growth over that baseline instead.
//!
//! The baseline belongs to the engine whose pass declared it (its [`EnginePools`]), so passes of
//! different workspaces running at once keep their own.

#[cfg(any(feature = "documents", test))]
use std::sync::Arc;

#[cfg(any(feature = "documents", test))]
use crate::engine::pools::EnginePools;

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

/// The ceiling for `limit` under the pass of the engine in scope.
pub(crate) fn ceiling_for(limit: u64) -> u64 {
    let baseline = crate::engine::pools::current().map_or(0, |pools| pools.footprint_baseline());
    effective_ceiling(limit, baseline)
}

#[cfg(any(feature = "documents", test))]
/// Holds a baseline for a pass of one engine; its gates return to the plain ceiling when it drops.
#[must_use = "the baseline applies only while the guard is held"]
#[cfg(any(feature = "documents", test))]
pub struct FloorGuard {
    pools: Arc<EnginePools>,
    previous: u64,
}

#[cfg(any(feature = "documents", test))]
impl FloorGuard {
    /// Take the footprint `pools`' probe reads now as the pass's baseline. Without a readable
    /// footprint no baseline is set.
    pub(crate) fn measure(pools: &Arc<EnginePools>) -> Self {
        let baseline = pools.probe().reading().map_or(0, |reading| reading.used_bytes);
        Self::at(pools, baseline)
    }

    pub(crate) fn at(pools: &Arc<EnginePools>, baseline: u64) -> Self {
        let previous = pools.replace_footprint_baseline(baseline);
        Self {
            pools: Arc::clone(pools),
            previous,
        }
    }
}

#[cfg(any(feature = "documents", test))]
impl Drop for FloorGuard {
    fn drop(&mut self) {
        self.pools.replace_footprint_baseline(self.previous);
    }
}

#[cfg(test)]
#[path = "footprint_floor_tests.rs"]
mod tests;
