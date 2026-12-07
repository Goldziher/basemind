//! The seam between the process's measurements and a metrics backend.
//!
//! Every function is a no-op in a build without the `otel` feature, so call sites record
//! unconditionally; with the feature, [`crate::otel`] supplies the instruments behind these names.
//! No argument carries a path, a query or any other content: a tool name, a phase name, a count or a
//! duration.

use std::time::Duration;

/// How a tool call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The call answered with a result.
    Ok,
    /// The call answered with a result that reports a refusal or a failure (`isError`).
    ToolError,
    /// The call failed with a protocol error instead of a result.
    Error,
}

impl Outcome {
    /// The attribute value naming this outcome.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::ToolError => "tool_error",
            Self::Error => "error",
        }
    }
}

/// One tool call finished: its name, how it ended and how long it ran.
pub fn record_tool_call(tool: &'static str, outcome: Outcome, elapsed: Duration) {
    #[cfg(test)]
    recorded::push(tool, outcome, elapsed);
    #[cfg(feature = "otel")]
    crate::otel::metrics::tool_call(tool, outcome.as_str(), elapsed);
    #[cfg(not(any(test, feature = "otel")))]
    let _ = (tool, outcome, elapsed);
}

/// How long a call waited for admission to the heavy lane.
pub fn record_admission_wait(waited: Duration) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::admission_wait(waited);
    #[cfg(not(feature = "otel"))]
    let _ = waited;
}

/// Wall time of one scan phase (`candidates`, `extract`, `purge`, `flush`, `resolve`, `lanes`).
pub fn record_scan_phase(phase: &'static str, elapsed: Duration) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::scan_phase(phase, elapsed);
    #[cfg(not(feature = "otel"))]
    let _ = (phase, elapsed);
}

/// The file counts of one finished scan: files seen, left unchanged, read and failed.
pub fn record_scan_counts(scanned: usize, unchanged: usize, read: usize, failed: usize) {
    #[cfg(feature = "otel")]
    for (state, count) in [
        ("scanned", scanned),
        ("unchanged", unchanged),
        ("read", read),
        ("failed", failed),
    ] {
        crate::otel::metrics::scan_files(state, count as u64);
    }
    #[cfg(not(feature = "otel"))]
    let _ = (scanned, unchanged, read, failed);
}

/// The size on disk of a scanned workspace's index and vector stores, by its cache directory
/// ([`crate::store::Store::basemind_dir`]) so a caller-supplied id is measured where it lives.
pub fn record_store_size(workspace_dir: &std::path::Path) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::record_store_size(workspace_dir);
    #[cfg(not(feature = "otel"))]
    let _ = workspace_dir;
}

/// Wall time of one embedding batch.
pub fn record_embedding_batch(elapsed: Duration) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::embedding_batch(elapsed);
    #[cfg(not(feature = "otel"))]
    let _ = elapsed;
}

/// A test-only recorder of [`record_tool_call`], per thread so parallel tests do not see each other.
#[cfg(test)]
pub(crate) mod recorded {
    use std::cell::RefCell;
    use std::time::Duration;

    use super::Outcome;

    thread_local! {
        static TOOL_CALLS: RefCell<Vec<(String, Outcome, Duration)>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn push(tool: &str, outcome: Outcome, elapsed: Duration) {
        TOOL_CALLS.with(|calls| calls.borrow_mut().push((tool.to_owned(), outcome, elapsed)));
    }

    /// Take the tool calls recorded on this thread since the last call.
    pub(crate) fn take_tool_calls() -> Vec<(String, Outcome, Duration)> {
        TOOL_CALLS.with(|calls| std::mem::take(&mut *calls.borrow_mut()))
    }
}
