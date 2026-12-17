//! Pacing for the document store's index upkeep.
//!
//! Upkeep (an index update that merges the full-text partitions, then a compaction) costs time in
//! proportion to the store, not to the rows a scan wrote. A scan that writes thirty-two documents
//! still pays for the whole corpus, so a long run of small batches spends nearly all its time in
//! upkeep. [`UpkeepThrottle`] lets a scan skip upkeep while the last one finished less than
//! [`WAIT_PER_COST`] times its own cost ago, which bounds upkeep to a fixed share of wall time
//! whatever the batch size. Rows written meanwhile stay searchable (the unindexed tail is scanned),
//! and a whole-tree pass bypasses the pacing so the store always ends indexed.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many times its own cost an upkeep waits before the next may run: upkeep takes at most
/// `1 / (1 + WAIT_PER_COST)` of the time between the first and the last batch of a run.
const WAIT_PER_COST: u32 = 4;

/// When the last upkeep finished and what it cost. Shared by every clone of a store handle.
#[derive(Debug, Clone, Default)]
pub(crate) struct UpkeepThrottle {
    last: Arc<Mutex<Option<(Instant, Duration)>>>,
}

impl UpkeepThrottle {
    /// Whether an upkeep may run at `now`: none has run yet, or the wait its cost earned is over.
    pub(crate) fn due(&self, now: Instant) -> bool {
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        last.is_none_or(|(finished, cost)| now >= finished + cost.saturating_mul(WAIT_PER_COST))
    }

    /// Note an upkeep that finished at `finished` after taking `cost`.
    pub(crate) fn record(&self, finished: Instant, cost: Duration) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((finished, cost));
    }
}

#[cfg(test)]
#[path = "upkeep_tests.rs"]
mod tests;
