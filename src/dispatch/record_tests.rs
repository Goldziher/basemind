use std::time::Instant;

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock};

use super::record_call_to;
use crate::engine::telemetry::Telemetry;
use crate::metrics::{Outcome, recorded};

fn record(result: &Result<CallToolResult, McpError>) -> (Vec<(String, Outcome)>, bool) {
    let dir = tempfile::tempdir().expect("tempdir");
    let telemetry = Telemetry::new(dir.path());
    recorded::take_tool_calls();
    record_call_to(
        std::path::Path::new("/served"),
        &telemetry,
        0,
        "code_grep",
        &serde_json::json!({}),
        Instant::now(),
        result,
    );
    let calls = recorded::take_tool_calls()
        .into_iter()
        .map(|(tool, outcome, _)| (tool, outcome))
        .collect();
    (calls, telemetry.path().exists())
}

#[test]
fn a_failed_call_is_reported_to_the_metrics_without_a_telemetry_row() {
    let failed = Err(McpError::invalid_params("bad cursor", None));
    assert_eq!(record(&failed), (vec![("code_grep".to_owned(), Outcome::Error)], false));
}

#[test]
fn a_call_that_answers_with_a_failure_is_a_tool_error() {
    let refused = Ok(CallToolResult::error(vec![ContentBlock::text("refused")]));
    let (calls, _) = record(&refused);
    assert_eq!(calls, vec![("code_grep".to_owned(), Outcome::ToolError)]);
}

#[test]
fn a_successful_call_is_reported_and_keeps_its_telemetry_row() {
    let answered = Ok(CallToolResult::success(vec![ContentBlock::text("{}")]));
    let (calls, row_written) = record(&answered);
    assert_eq!(calls, vec![("code_grep".to_owned(), Outcome::Ok)]);
    assert!(row_written, "a successful call still writes its telemetry row");
}
