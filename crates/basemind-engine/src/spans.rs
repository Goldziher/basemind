//! The engine's tracing spans: their names, their field names and the constructors that build them.
//!
//! A subscriber computes per-phase and per-lane latency from the span tree, so every span of the
//! engine is declared here and nowhere else. The tree of one scan is
//!
//! ```text
//! scan{workspace, view}
//! ├── scan_phase{phase}            one per phase the pass enters, in order
//! │   └── scan_lane{lane}          each optional lane, under the phase that runs it
//! └── ...
//! ```
//!
//! Every operation outside a scan is rooted at an `op{op, workspace, view, waited_ms}` span: a query
//! or tool call, a rescan, a warm, a publish, a blob sweep. The garbage collector, the git-history
//! build and an embedding pass have root spans of their own. An `op` that waited for an admission slot
//! records the wait on itself ([`record_wait`]); the wait is not a span of its own.
//!
//! Spans mark phases, lanes and operations only. Per-file work stays event-only: a span per file would cost
//! more than the work it times. No field ever carries a file path, a symbol name, query text or
//! source text; a field is a workspace key, a view name, a phase or lane name, or a count.
//!
//! Every span is built at `DEBUG`, so the default (`info`) stderr output, which prints the span
//! context before each event, is unchanged; `-v` or `RUST_LOG=basemind_engine=debug` turns them on.
//!
//! Tracing context does not cross a rayon worker. [`carry`] re-enters the span that was current when
//! it was called inside the closure it wraps, which is how work handed to a worker pool stays under
//! the span of the scan that handed it over.

use std::path::Path;

use tracing::Span;

/// Root span of one scan pass.
pub const SCAN: &str = "scan";
/// One phase of a scan pass; the phases are the `PHASE_*` constants of [`crate::scan_evidence`].
pub const SCAN_PHASE: &str = "scan_phase";
/// One optional lane of a scan pass; the lanes are the `LANE_*` constants of [`crate::scanner_lanes`].
pub const SCAN_LANE: &str = "scan_lane";
/// Build of the git-history index.
pub const GIT_HISTORY_BUILD: &str = "git_history_build";
/// One embedding pass, from `crate::embeddings::begin_embed_pass` to its guard's drop.
pub const EMBED_PASS: &str = "embed_pass";
/// One garbage-collection run over the cache.
pub const GC: &str = "gc";
/// One named operation outside a scan, such as a query or a tool call.
pub const OP: &str = "op";

/// Field of [`SCAN`]: the [`crate::store_layout::workspace_key`] of the scanned root.
pub const FIELD_WORKSPACE: &str = "workspace";
/// Field of [`SCAN`]: the view the pass writes (`working`, `staged`, `rev-<sha>`).
pub const FIELD_VIEW: &str = "view";
/// Field of [`SCAN_PHASE`]: the phase name.
pub const FIELD_PHASE: &str = "phase";
/// Field of [`SCAN_LANE`]: the lane name.
pub const FIELD_LANE: &str = "lane";
/// Field of [`OP`]: the operation name, such as a tool name or `watch_rescan`.
pub const FIELD_OP: &str = "op";
/// Field of [`OP`]: whole milliseconds the call waited for an admission slot, absent when it did not wait.
pub const FIELD_WAITED_MS: &str = "waited_ms";

// String fields go in with `%`: the Chrome trace layer formats a plain `&str` with `Debug`, which
// quotes and escapes it, and the quotes would otherwise leak into the trace.

/// The root span of a scan of the workspace `workspace` into `view`.
pub fn scan(workspace: &crate::workspace_id::WorkspaceId, view: &str) -> Span {
    tracing::debug_span!("scan", workspace = %workspace, view = %view)
}

/// The span of one phase of a scan pass.
pub fn scan_phase(phase: &str) -> Span {
    tracing::debug_span!("scan_phase", phase = %phase)
}

/// The span of one optional lane of a scan pass.
pub fn scan_lane(lane: &str) -> Span {
    tracing::debug_span!("scan_lane", lane = %lane)
}

/// The span of one git-history index build.
pub fn git_history_build() -> Span {
    tracing::debug_span!("git_history_build")
}

/// The span of one embedding pass.
pub fn embed_pass() -> Span {
    tracing::debug_span!("embed_pass")
}

/// The span of one garbage-collection run.
pub fn gc() -> Span {
    tracing::debug_span!("gc")
}

/// The span of the operation `name` on the workspace at `root`. The workspace key is computed only
/// when the span is enabled, so a build that traces nothing pays no path canonicalization.
pub fn op(name: &str, root: &Path) -> Span {
    let span = op_unscoped(name);
    if !span.is_disabled() {
        span.record(
            FIELD_WORKSPACE,
            tracing::field::display(crate::store_layout::workspace_key(root)),
        );
    }
    span
}

/// The span of the operation `name` when the caller has no workspace yet: the daemon and the MCP
/// server open it before the request names one.
pub fn op_unscoped(name: &str) -> Span {
    tracing::debug_span!(
        "op",
        op = %name,
        workspace = tracing::field::Empty,
        view = tracing::field::Empty,
        waited_ms = tracing::field::Empty,
    )
}

/// [`op`] for an operation that writes or reads one named `view`.
pub fn op_in_view(name: &str, root: &Path, view: &str) -> Span {
    let span = op(name, root);
    span.record(FIELD_VIEW, tracing::field::display(view));
    span
}

/// [`op_in_view`] for a workspace the caller already resolved by identity: the span names that
/// workspace, not one derived from its root again.
pub fn op_in_view_of(name: &str, workspace: &crate::workspace_id::WorkspaceId, view: &str) -> Span {
    let span = op_unscoped(name);
    if !span.is_disabled() {
        span.record(FIELD_WORKSPACE, tracing::field::display(workspace.as_str()));
    }
    span.record(FIELD_VIEW, tracing::field::display(view));
    span
}

/// Record on the current span that the call waited `waited` for an admission slot. A span without a
/// `waited_ms` field ignores it, so it is safe to call under any span.
pub fn record_wait(waited: std::time::Duration) {
    let millis = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
    Span::current().record(FIELD_WAITED_MS, millis);
}

/// Holds the span of the phase a scan pass is in. Entering the next phase closes the previous
/// phase's span first, so the phase spans of a pass are siblings under its root, never nested.
#[derive(Default)]
pub struct PhaseSpan {
    current: Option<tracing::span::EnteredSpan>,
    /// The workspace the phases belong to, for the [`crate::events`] they report; none for a holder
    /// made by `default`, which reports nothing.
    workspace: Option<crate::workspace_id::WorkspaceId>,
    /// The engine's sink, or the process default when the scan runs outside an engine.
    events: crate::events::Sink,
    phase: Option<String>,
}

impl PhaseSpan {
    /// A holder for a scan of the workspace `workspace` reporting to `events`: each phase it enters
    /// and leaves is also reported to that sink as a
    /// [`ScanPhase`](crate::events::EngineEvent::ScanPhase) event.
    pub fn for_workspace(workspace: &crate::workspace_id::WorkspaceId, events: crate::events::Sink) -> Self {
        Self {
            current: None,
            workspace: Some(workspace.clone()),
            events,
            phase: None,
        }
    }

    /// Close the current phase's span and open `phase`'s.
    pub fn enter(&mut self, phase: &str) {
        self.finish();
        self.current = Some(scan_phase(phase).entered());
        self.phase = Some(phase.to_string());
        self.report(phase, crate::events::ScanPhaseState::Started);
    }

    fn finish(&mut self) {
        drop(self.current.take());
        if let Some(phase) = self.phase.take() {
            self.report(&phase, crate::events::ScanPhaseState::Finished);
        }
    }

    fn report(&self, phase: &str, state: crate::events::ScanPhaseState) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        crate::events::Sink::emit(&self.events, || crate::events::EngineEvent::ScanPhase {
            workspace: workspace.clone(),
            phase: phase.to_string(),
            state,
        });
    }
}

impl Drop for PhaseSpan {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Wrap `work` so it runs inside the span that is current at this call, wherever it ends up
/// running. Hand the result to `ThreadPool::install` or `spawn`: a rayon worker has no tracing
/// context of its own.
pub fn carry<R>(work: impl FnOnce() -> R) -> impl FnOnce() -> R {
    let span = Span::current();
    move || span.in_scope(work)
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;
