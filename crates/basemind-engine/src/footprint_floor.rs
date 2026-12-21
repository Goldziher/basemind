//! A footprint baseline for a long pass.
//!
//! The footprint gate parks work while the process is over `max_footprint_mb`. A daemon that
//! finished its first scan already holds more than the ceiling (the allocator keeps what the scan
//! grew to), so every later admission waited out the whole `max_wait` and narrowed the drive chunk,
//! a cost paid per batch for memory no batch allocated. The same holds for a daemon that idles just
//! under the ceiling: the first growth of its next pass crosses it. A pass that measures the
//! footprint it starts from gates on growth over that baseline instead.
//!
//! The baseline belongs to the engine whose pass declared it (its [`EnginePools`]), so passes of
//! different workspaces running at once keep their own.

use std::sync::Arc;

use crate::engine::pools::EnginePools;

/// The growth over a baseline that is tolerated, as a divisor of the configured ceiling.
const GROWTH_DIVISOR: u64 = 4;

/// The ceiling an admission compares the footprint with: `limit`, or the baseline plus a quarter of
/// `limit` of growth when that is higher. A disabled gate (`limit == 0`) stays so.
///
/// The allowance applies to every baseline, not only to one over `limit`: a process that idles at
/// 95% of the ceiling would otherwise have 5% of headroom where one that idles over it has a quarter
/// of the limit, and every admission of its next pass waited out the whole `max_wait` as soon as the
/// pass grew a little.
pub(crate) fn effective_ceiling(limit: u64, baseline: u64) -> u64 {
    if limit == 0 {
        return limit;
    }
    limit.max(baseline.saturating_add(limit / GROWTH_DIVISOR))
}

/// The ceiling for `limit` under the pass of the engine in scope.
pub(crate) fn ceiling_for(limit: u64) -> u64 {
    let baseline = crate::engine::pools::current().map_or(0, |pools| pools.footprint_baseline());
    effective_ceiling(limit, baseline)
}

/// Holds a baseline for a pass of one engine; its gates return to the plain ceiling when it drops.
#[must_use = "the baseline applies only while the guard is held"]
pub struct FloorGuard {
    pools: Arc<EnginePools>,
    previous: u64,
}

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

impl Drop for FloorGuard {
    fn drop(&mut self) {
        self.pools.replace_footprint_baseline(self.previous);
    }
}

/// The scope of one whole-tree pass: its engine's pools entered on the thread that drives it, and
/// the footprint it starts from declared as its baseline unless an outer pass already declared one.
///
/// A pass run by a daemon's workspace pool has no engine in scope, so the baseline an outer owner
/// declared on the engine's pools was never read by its gates and every chunk waited out the gate
/// for memory the pass did not allocate. Dropping the scope restores both.
#[must_use = "the scope applies only while it is held"]
pub(crate) struct PassScope {
    // Declared before `_entered` so the baseline is restored while the pools are still in scope.
    _floor: Option<FloorGuard>,
    _entered: crate::engine::pools::Entered,
}

impl PassScope {
    /// Enter `pools` and, when no baseline stands, take the footprint they read now as the baseline.
    pub(crate) fn begin(pools: &Arc<EnginePools>) -> Self {
        let floor = (pools.footprint_baseline() == 0).then(|| FloorGuard::measure(pools));
        Self {
            _floor: floor,
            _entered: crate::engine::pools::enter(pools),
        }
    }

    /// [`Self::begin`] with the footprint supplied, for tests.
    #[cfg(test)]
    pub(crate) fn begin_at(pools: &Arc<EnginePools>, baseline: u64) -> Self {
        let floor = (pools.footprint_baseline() == 0).then(|| FloorGuard::at(pools, baseline));
        Self {
            _floor: floor,
            _entered: crate::engine::pools::enter(pools),
        }
    }
}

#[cfg(test)]
#[path = "footprint_floor_tests.rs"]
mod tests;
