//! Telemetry-row recording for tool calls: the `record_call_to` hook the engine adapter runs
//! around every verb-tool call.

use std::time::{Duration, Instant};

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::Value;

use crate::engine::savings;
use crate::engine::telemetry::Telemetry;
use crate::metrics::{self, Outcome};

/// The response text of a tool result, so telemetry can route it through the real tokenizer; the
/// byte length is recovered as `.len()` for the rows that report raw response bytes. Image /
/// resource / link content is skipped — basemind tools only ever return text.
///
/// Borrows on the common single-`Content::Text` path (every tool that goes through
/// `json_result` returns exactly one item), so `record_call` allocates nothing there; only a
/// multi-content result pays one concatenation.
fn result_text(result: &CallToolResult) -> std::borrow::Cow<'_, str> {
    let mut texts = result.content.iter().filter_map(|c| match c {
        ContentBlock::Text(t) => Some(t.text.as_str()),
        _ => None,
    });
    let Some(first) = texts.next() else {
        return std::borrow::Cow::Borrowed("");
    };
    match texts.next() {
        None => std::borrow::Cow::Borrowed(first),
        Some(second) => {
            let mut text = String::with_capacity(first.len() + second.len());
            text.push_str(first);
            text.push_str(second);
            for rest in texts {
                text.push_str(rest);
            }
            std::borrow::Cow::Owned(text)
        }
    }
}

/// How one tool call ended, for the metrics facade: recorded for every call, failures included,
/// unlike the telemetry row.
struct CallOutcome {
    tool: &'static str,
    elapsed: Duration,
    outcome: Outcome,
    response_bytes: u64,
}

impl CallOutcome {
    fn of(tool: &'static str, elapsed: Duration, result: &Result<CallToolResult, McpError>) -> Self {
        let (outcome, response_bytes) = match result {
            Ok(r) => {
                let outcome = if r.is_error == Some(true) {
                    Outcome::ToolError
                } else {
                    Outcome::Ok
                };
                (outcome, result_text(r).len() as u64)
            }
            Err(_) => (Outcome::Error, 0),
        };
        Self {
            tool,
            elapsed,
            outcome,
            response_bytes,
        }
    }

    fn emit(&self) {
        tracing::debug!(
            tool = self.tool,
            outcome = self.outcome.as_str(),
            response_bytes = self.response_bytes,
            "tool call finished"
        );
        metrics::record_tool_call(self.tool, self.outcome, self.elapsed);
    }
}

/// Record one tool-call row to `.basemind/telemetry.jsonl`, costed against `corpus` bytes, and report
/// the call's outcome to [`metrics`]. The row is best-effort: errors are logged via `tracing::warn!`
/// and swallowed so a misbehaving telemetry write can never break a tool response. Only successful
/// calls produce rows — error responses don't carry a meaningful "saved" number — while every call
/// reaches the metrics.
pub(crate) fn record_call_to(
    root: &std::path::Path,
    telemetry: &Telemetry,
    corpus: u64,
    tool: &'static str,
    params: &Value,
    started: Instant,
    result: &Result<CallToolResult, McpError>,
) {
    let elapsed = started.elapsed();
    CallOutcome::of(tool, elapsed, result).emit();
    let Ok(r) = result else { return };
    let elapsed_us: u64 = elapsed.as_micros().try_into().unwrap_or(u64::MAX);
    let resp_text = result_text(r);
    let resp_bytes = resp_text.len() as u64;
    let savings = if r.is_error == Some(true) {
        savings::refusal_at(root, resp_text.as_ref())
    } else {
        savings::estimate_from_text_at(root, tool, corpus, resp_text.as_ref())
    };
    telemetry.record(tool, params, resp_bytes, elapsed_us, &savings);
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
