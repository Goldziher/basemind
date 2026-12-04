//! Memory readings at the stage boundaries of the resolve pass.
//!
//! The scan's `memory` line shows the footprint over time, and the phase peaks name the phase, but
//! neither says which stage of the resolve pass held the bytes. [`record`] writes one `tracing`
//! event at a boundary (chunked compute done, memory handed back, cross-file stitch done, module
//! stitch done) with the process's resident and peak sizes and, where a stage holds a structure of
//! known size, that structure's estimated heap bytes. The engine only emits the event; whatever
//! subscriber the host installed decides where it goes.

use crate::sysres::{self, RssSample};

const MIB: u64 = 1 << 20;

/// One reading, in MiB, as the event reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StageReading {
    pub(crate) rss_mb: Option<u64>,
    pub(crate) peak_rss_mb: Option<u64>,
    pub(crate) resident_mb: Option<u64>,
}

impl StageReading {
    /// `footprint_bytes` (the memory the OS charges the process, as the periodic `memory` line
    /// reads it), the peak in `sample`, and the estimated heap bytes of the structure the stage
    /// keeps, in MiB. Resident size is not reported: pages the allocator handed back stay in it.
    pub(crate) fn new(footprint_bytes: Option<u64>, sample: RssSample, resident_bytes: Option<u64>) -> Self {
        Self {
            rss_mb: footprint_bytes.map(|bytes| bytes / MIB),
            peak_rss_mb: sample.peak_bytes.map(|bytes| bytes / MIB),
            resident_mb: resident_bytes.map(|bytes| bytes / MIB),
        }
    }
}

/// Write the reading of `stage`, which keeps `resident_bytes` of estimated heap in the structure it
/// names (`None` when it keeps none).
pub(crate) fn record(stage: &'static str, resident_bytes: Option<u64>) {
    let reading = StageReading::new(sysres::phys_footprint(), sysres::sample(), resident_bytes);
    tracing::info!(
        stage,
        rss_mb = reading.rss_mb,
        peak_rss_mb = reading.peak_rss_mb,
        resident_mb = reading.resident_mb,
        "resolve stage memory"
    );
}

#[cfg(test)]
#[path = "stage_memory_tests.rs"]
mod tests;
