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
//! The sink is process-wide ([`set_events`]): the engine emits from threads that hold no handle to
//! a workspace. Each event that belongs to a workspace names it by its
//! [`crate::store_layout::workspace_key`], which is also the `workspace` field of the spans, so a
//! host with several repositories scanning at once tells them apart.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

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

/// Something the engine did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EngineEvent {
    /// A scan pass of the workspace entered or left one of its phases (the `PHASE_*` constants of
    /// [`crate::scan_evidence`]). Each phase that starts finishes, in order, with no overlap.
    ScanPhase {
        workspace: String,
        phase: String,
        state: ScanPhaseState,
    },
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

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SINK: RwLock<Option<Arc<dyn EngineEvents>>> = RwLock::new(None);

/// Send the engine's events to `sink`, replacing the previous one. The previous sink is dropped
/// after the registry lock is released, so its destructor may call back into this module.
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

/// Deliver the event `make` builds to the sink, building nothing when there is none.
pub(crate) fn emit(make: impl FnOnce() -> EngineEvent) {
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
