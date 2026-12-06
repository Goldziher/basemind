//! A typed stream of what the engine is doing, for a host that runs it for many repositories.
//!
//! The engine's `tracing` spans (see [`crate::spans`]) answer "where did the time go"; this is the
//! in-process seam for the host that wants the state changes themselves as values: a scan entering
//! and leaving a phase, a call that waited for admission, a cache sweep. One sink receives them,
//! and the default is none, so an engine nobody listens to pays one relaxed atomic load per event.
//!
//! Nothing here leaves the process: the events are values handed to the host's own code, and the
//! engine's local-only telemetry stance is unchanged. No event carries a file path, a symbol name
//! or query text.
//!
//! A host gives an engine its own sink through
//! [`EngineBuilder::events`](crate::engine::EngineBuilder::events), and every workspace, scan and
//! gate opened under that engine reports to it. The sink a builder installs takes precedence over
//! the process default [`set_events`] installs; an engine built without one (and every path outside
//! an engine) reads the process default per event, so a host that installs one process-wide still
//! hears from it, including when that happens after the engine was built. Each event that belongs
//! to a workspace names it by its [`WorkspaceId`] (by default the
//! [`crate::store_layout::workspace_key`] of its root, which is also the `workspace` field of the
//! spans), so a host with several repositories scanning at once tells them apart.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use crate::workspace_id::WorkspaceId;

/// Receives the engine's events. Called on the thread that produced the event, possibly from
/// several threads at once, so an implementation must be quick and must not block or panic.
pub trait EngineEvents: Send + Sync {
    /// One event; a host that wants a subset ignores the rest.
    fn on_event(&self, event: &EngineEvent);
}

/// Where a scan phase is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScanPhaseState {
    /// The pass entered the phase.
    Started,
    /// The pass left the phase, because the next one began or the pass ended, including by an error
    /// or a cancel.
    Finished,
}

/// Why a file is degraded ([`EngineEvent::DegradedFile`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DegradedFileReason {
    /// The file parsed with syntax errors; the symbols around them are indexed.
    ParseErrors,
    /// The parse ran past its timeout and the file has no symbols until a later scan retries it.
    ParseTimedOut,
    /// Extraction failed and the file keeps its previous entry, if it had one.
    ExtractFailed,
    /// A document was chunked by the linear fallback rather than its structure.
    DocumentFallback,
}

/// Something the engine did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineEvent {
    /// A scan pass of the workspace entered or left one of its phases (the `PHASE_*` constants of
    /// [`crate::scan_evidence`]). Each phase that starts finishes, in order, with no overlap.
    ScanPhase {
        workspace: WorkspaceId,
        phase: String,
        state: ScanPhaseState,
    },
    /// A scan pass of the workspace has gone through `scanned` of its `total` candidate files, after
    /// each chunk of the extract phase. `scanned` never exceeds `total`; the last event of a pass
    /// that was not cancelled has them equal.
    ScanProgress {
        workspace: WorkspaceId,
        scanned: usize,
        total: usize,
    },
    /// A file was indexed in a lesser form than it should have been: the scan carries on and the
    /// file is searchable, but `reason` says what it lacks. The event names no file.
    DegradedFile {
        workspace: WorkspaceId,
        reason: DegradedFileReason,
    },
    /// The daemon released the workspace's in-RAM index because it sat idle. The index on disk is
    /// untouched and the next call reopens it.
    Evicted { workspace: WorkspaceId },
    /// A piece of heavy work waited `waited` for a memory-footprint admission slot and was then
    /// admitted; `admitted` is false when it was let through only because the wait ran out, and true when the
    /// footprint fell under the ceiling first.
    CallQueued {
        heavy: bool,
        waited: Duration,
        admitted: bool,
    },
    /// A cache sweep finished and reclaimed `reclaimed_bytes` of disk, `removed` of it as orphaned
    /// blob files.
    Gc { reclaimed_bytes: u64, removed: u64 },
}

/// The sink an engine hands the work it opens: its own when
/// [`EngineBuilder::events`](crate::engine::EngineBuilder::events) set one, else the process
/// default, consulted per event. Cloning is one `Arc` clone, so a scan carries it to every worker
/// once instead of reading the process registry on the hot path.
#[derive(Clone, Default)]
pub struct Sink(Option<Arc<dyn EngineEvents>>);

impl Sink {
    /// The sink `sink`, which no process default replaces.
    pub fn fixed(sink: Arc<dyn EngineEvents>) -> Self {
        Self(Some(sink))
    }

    /// The process default, read every time an event is emitted until a builder sink replaces it.
    pub fn process_default() -> Self {
        Self(None)
    }

    /// Whether an event would reach a sink.
    pub fn is_listening(&self) -> bool {
        self.0.is_some() || is_listening()
    }

    /// Deliver the event `make` builds to this sink, building nothing when it hears nothing.
    pub fn emit(&self, make: impl FnOnce() -> EngineEvent) {
        if let Some(sink) = &self.0 {
            sink.on_event(&make());
        } else {
            emit(make);
        }
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SINK: RwLock<Option<Arc<dyn EngineEvents>>> = RwLock::new(None);

/// Send the engine's events to `sink` as this process's default, replacing the previous one. An
/// engine built with its own sink through
/// [`EngineBuilder::events`](crate::engine::EngineBuilder::events) keeps that one: the builder's
/// sink wins over the process default. The previous sink is dropped after the registry lock is
/// released, so its destructor may call back into this module.
pub fn set_events(sink: Arc<dyn EngineEvents>) {
    let previous = SINK.write().unwrap_or_else(PoisonError::into_inner).replace(sink);
    drop(previous);
    ACTIVE.store(true, Ordering::Release);
}

/// Stop delivering events; the engine goes back to emitting nothing.
pub fn clear_events() {
    ACTIVE.store(false, Ordering::Release);
    let previous = SINK.write().unwrap_or_else(PoisonError::into_inner).take();
    drop(previous);
}

/// Whether a sink is installed, for a caller that would do work only to build an event.
pub fn is_listening() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Deliver the event `make` builds to the sink, building nothing when there is none. A host layer
/// above the engine (the MCP call-admission path) reports its own events through it.
pub fn emit(make: impl FnOnce() -> EngineEvent) {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let sink = SINK.read().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(sink) = sink {
        sink.on_event(&make());
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
