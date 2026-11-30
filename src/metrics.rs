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
pub fn record_tool_call(tool: &str, outcome: Outcome, elapsed: Duration) {
    #[cfg(test)]
    recorded::push(tool, outcome, elapsed);
    #[cfg(not(test))]
    let _ = (tool, outcome, elapsed);
}

/// How long a call waited for admission to the heavy lane.
pub fn record_admission_wait(_waited: Duration) {}

/// Wall time of one scan phase (`candidates`, `extract`, `purge`, `flush`, `resolve`, `lanes`).
pub fn record_scan_phase(_phase: &str, _elapsed: Duration) {}

/// The file counts of one finished scan: files seen, left unchanged, read and failed.
pub fn record_scan_counts(_scanned: usize, _unchanged: usize, _read: usize, _failed: usize) {}

/// Wall time of one embedding batch.
pub fn record_embedding_batch(_elapsed: Duration) {}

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
