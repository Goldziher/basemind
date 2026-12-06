//! What a scan chunk tells the [`crate::events`] sink: its progress and the files it indexed in a
//! lesser form. Reported once per chunk, before the chunk's outcomes are absorbed.

use crate::events::{self, DegradedFileReason, EngineEvent};
use crate::scanner::{FileResult, FileStatus};
use crate::store::Store;

/// Report `outcomes`, the next chunk of a pass over `total` candidates of which `scanned_before` are
/// done, to the engine's `events` sink: one [`EngineEvent::DegradedFile`] per degraded file, then one
/// [`EngineEvent::ScanProgress`]. Builds nothing when the sink hears nothing. The events name the
/// identity `store` opened under, so two ids at one root stay apart.
pub(crate) fn report_chunk(
    events: &events::Sink,
    store: &Store,
    outcomes: &[FileResult],
    scanned_before: usize,
    total: usize,
) {
    if !events.is_listening() {
        return;
    }
    let workspace = &store.identity.workspace;
    for reason in outcomes.iter().filter_map(|outcome| degraded(&outcome.status)) {
        events.emit(|| EngineEvent::DegradedFile {
            workspace: workspace.clone(),
            reason,
        });
    }
    events.emit(|| EngineEvent::ScanProgress {
        workspace: workspace.clone(),
        scanned: scanned_before.saturating_add(outcomes.len()).min(total),
        total,
    });
}

/// How `status` left its file degraded, when it did.
fn degraded(status: &FileStatus) -> Option<DegradedFileReason> {
    match status {
        FileStatus::Updated { had_errors: true, .. } => Some(DegradedFileReason::ParseErrors),
        FileStatus::ParseTimedOut => Some(DegradedFileReason::ParseTimedOut),
        FileStatus::ExtractFailed { .. } => Some(DegradedFileReason::ExtractFailed),
        #[cfg(feature = "documents")]
        FileStatus::DocIndexed { degraded: true, .. } => Some(DegradedFileReason::DocumentFallback),
        _ => None,
    }
}

#[cfg(test)]
#[path = "scanner_events_tests.rs"]
mod tests;
