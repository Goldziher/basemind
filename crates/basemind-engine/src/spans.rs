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
//! Spans mark phases and lanes only. Per-file work stays event-only: a span per file would cost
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
/// One embedding pass, from [`crate::embeddings::begin_embed_pass`] to its guard's drop.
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
/// Field of [`OP`]: the operation name.
pub const FIELD_NAME: &str = "name";

/// The root span of a scan of `root` into `view`.
pub fn scan(root: &Path, view: &str) -> Span {
    let workspace = crate::store_layout::workspace_key(root);
    tracing::debug_span!("scan", workspace = %workspace, view = view)
}

/// The span of one phase of a scan pass.
pub fn scan_phase(phase: &str) -> Span {
    tracing::debug_span!("scan_phase", phase = phase)
}

/// The span of one optional lane of a scan pass.
pub fn scan_lane(lane: &str) -> Span {
    tracing::debug_span!("scan_lane", lane = lane)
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

/// The span of one named operation.
pub fn op(name: &str) -> Span {
    tracing::debug_span!("op", name = name)
}

/// Holds the span of the phase a scan pass is in. Entering the next phase closes the previous
/// phase's span first, so the phase spans of a pass are siblings under its root, never nested.
#[derive(Default)]
pub struct PhaseSpan {
    current: Option<tracing::span::EnteredSpan>,
}

impl PhaseSpan {
    /// Close the current phase's span and open `phase`'s.
    pub fn enter(&mut self, phase: &str) {
        drop(self.current.take());
        self.current = Some(scan_phase(phase).entered());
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
