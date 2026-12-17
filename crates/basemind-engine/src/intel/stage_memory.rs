//! Memory readings at the stage boundaries of the resolve pass.
//!
//! The scan's `memory` line shows the footprint over time, and the phase peaks name the phase, but
//! neither says which stage of the resolve pass held the bytes. [`record`] writes one `tracing`
//! event at a boundary (chunked compute done, memory handed back, cross-file stitch done, module
//! stitch done) with the process's resident and peak sizes and, where a stage holds a structure of
//! known size, that structure's estimated heap bytes. Two more fields separate where the footprint
//! lives: `admission_mb`, the estimated weight of the stack-graph builds in flight, and
//! `allocator_committed_mb`, what the allocator holds from the OS (the gap to the footprint
//! reading is memory outside the heap; the gap to the live data is freed pages it retains), and
//! `unflushed_mb`, the index rows fjall holds in memtables (reported at the stages that write it). The engine only emits the event; whatever
//! subscriber the host installed decides where it goes.

use crate::sysres::{self, RssSample};

const MIB: u64 = 1 << 20;

/// One reading, in MiB, as the event reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StageReading {
    pub(crate) rss_mb: Option<u64>,
    pub(crate) peak_rss_mb: Option<u64>,
    pub(crate) resident_mb: Option<u64>,
    pub(crate) admission_mb: Option<u64>,
    pub(crate) allocator_committed_mb: Option<u64>,
    pub(crate) unflushed_mb: Option<u64>,
}

impl StageReading {
    /// `footprint_bytes` (the memory the OS charges the process, as the periodic `memory` line
    /// reads it), the peak in `sample`, and the estimated heap bytes of the structure the stage
    /// keeps, in MiB. Resident size is not reported: pages the allocator handed back stay in it.
    /// `admission_bytes` and `committed_bytes` are the stack-graph admission weight held and the
    /// allocator's committed bytes; `unflushed_bytes` is the index's fjall write buffer.
    pub(crate) fn new(
        footprint_bytes: Option<u64>,
        sample: RssSample,
        resident_bytes: Option<u64>,
        admission_bytes: Option<u64>,
        committed_bytes: Option<u64>,
        unflushed_bytes: Option<u64>,
    ) -> Self {
        Self {
            rss_mb: footprint_bytes.map(|bytes| bytes / MIB),
            peak_rss_mb: sample.peak_bytes.map(|bytes| bytes / MIB),
            resident_mb: resident_bytes.map(|bytes| bytes / MIB),
            admission_mb: admission_bytes.map(|bytes| bytes / MIB),
            allocator_committed_mb: committed_bytes.map(|bytes| bytes / MIB),
            unflushed_mb: unflushed_bytes.map(|bytes| bytes / MIB),
        }
    }
}

/// Admission weight held by stack-graph builds in flight; `None` without the stack engine.
fn admission_in_use() -> Option<u64> {
    #[cfg(feature = "code-intel-stack")]
    return Some(crate::intel::stackgraph::admission_in_use_bytes());
    #[cfg(not(feature = "code-intel-stack"))]
    None
}

/// Write the reading of `stage`, which keeps `resident_bytes` of estimated heap in the structure it
/// names (`None` when it keeps none).
pub(crate) fn record(stage: &'static str, resident_bytes: Option<u64>) {
    record_with_unflushed(stage, resident_bytes, None);
}

/// [`record`] for a stage that writes the index: `unflushed_bytes` is the fjall write buffer held
/// at the boundary (`IndexDb::unflushed_bytes`), the share of the footprint that is staged rows
/// not yet on disk.
pub(crate) fn record_with_unflushed(stage: &'static str, resident_bytes: Option<u64>, unflushed_bytes: Option<u64>) {
    let reading = StageReading::new(
        sysres::phys_footprint(),
        sysres::sample(),
        resident_bytes,
        admission_in_use(),
        u64::try_from(crate::allocator::committed_bytes()).ok(),
        unflushed_bytes,
    );
    tracing::info!(
        stage,
        rss_mb = reading.rss_mb,
        peak_rss_mb = reading.peak_rss_mb,
        resident_mb = reading.resident_mb,
        admission_mb = reading.admission_mb,
        allocator_committed_mb = reading.allocator_committed_mb,
        unflushed_mb = reading.unflushed_mb,
        "resolve stage memory"
    );
}

#[cfg(test)]
#[path = "stage_memory_tests.rs"]
mod tests;
