//! The entry point that scans under an engine's events sink, and what the drive loop tells it.
//!
//! The sink a scan reports to travels on [`crate::scanner_filter::Filters`] (see [`crate::scanner_filter::Filters::events`]),
//! so every per-file, per-document and resolve admission gate reports to the engine that opened the
//! pass. Split from `scanner.rs` and `scanner_drive.rs` to keep both under the module size cap.

use std::path::Path;

use crate::backpressure::FootprintGate;
use crate::config::Config;
use crate::scanner::{EmbedMode, FileResult, Retrieval, ScanCancel, ScanError, ScanObserver, ScanReport, ScanSource};
use crate::scanner_drive::ScanDrive;
use crate::store::Store;

/// [`scan_with_observer`](crate::scanner::scan_with_observer) reporting to the engine's `events`
/// sink instead of the process default.
#[allow(clippy::too_many_arguments)]
pub fn scan_with_observer_with_sink(
    events: &crate::events::Sink,
    root: &Path,
    store: &mut Store,
    config: &Config,
    source: ScanSource,
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    crate::scanner::scan_with_observer_capped_with_sink(
        events,
        root,
        store,
        config,
        source,
        embed,
        cancel,
        observer,
        retrieval,
        crate::store_gc_workspace_cap::WorkspaceCaps::current(),
    )
}

impl ScanDrive<'_> {
    /// The admission gate the drive loop runs between chunks, reporting to this pass's engine sink.
    pub(crate) fn admit_gate(&self) -> FootprintGate<impl Fn() -> Option<u64>> {
        crate::memory_probe::scan_gate(self.config.resources.max_footprint_mb)
            .with_hard_percent(self.config.resources.hard_footprint_percent)
            .with_events(self.filters.events.clone())
    }

    /// Report `produced` as the next chunk of a pass over `total` candidates, of which
    /// `scanned_before` are done.
    pub(crate) fn report_chunk(&self, store: &Store, produced: &[FileResult], scanned_before: usize, total: usize) {
        crate::scanner_events::report_chunk(&self.filters.events, store, produced, scanned_before, total);
    }
}
