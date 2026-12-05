//! The robustness pass of the hardening harness: every tool, called with the input a caller gets
//! wrong or a repository makes awkward, against an empty, a populated and a stale index and while a
//! rescan runs. A call passes when it answers (with or without a `notice`) or is refused with a typed
//! error the tool documents (`structuredContent.error`, or the JSON-RPC code of the same kind). It
//! fails on a panic (an `internal` error), a timeout, a broken transport, an error with no kind, an
//! answer where a refusal was required, and any text the case forbids (the content of a file outside
//! the repository).
//!
//! Run through `scripts/harden.sh` with `BASEMIND_HARDEN_VERBS=1`, which appends one record per case,
//! without timings, to the same NDJSON the golden pass writes.

use std::collections::BTreeMap;

use rmcp::model::{CallToolResult, ErrorCode};
use serde_json::Value;
use tokio::task::JoinSet;

use super::{Status, VerbRecord, append_verbs};
use crate::ServiceHandle;
use cases::{Robust, State, Want};

#[path = "robustness_cases.rs"]
mod cases;
#[cfg(test)]
#[path = "robustness_tests.rs"]
mod tests;

/// Rounds of the concurrent-scan pass; each edits the tree first so the rescan has work to do.
const CONCURRENT_ROUNDS: usize = 3;

/// The fields of a call's result the verdict reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Raw {
    pub is_error: bool,
    pub structured: Option<Value>,
    pub text: String,
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Answered { notice: bool, text: String },
    Typed { kind: String, text: String },
    Broken(String),
}

fn raw_of(result: &CallToolResult) -> Raw {
    Raw {
        is_error: result.is_error == Some(true),
        structured: result.structured_content.clone(),
        text: crate::text_of(result),
    }
}

/// The kind a JSON-RPC error stands for: the one its data names, else the one its code maps to.
pub fn kind_of_error(error: &rmcp::ErrorData) -> String {
    let named = error
        .data
        .as_ref()
        .and_then(|data| data.get("error"))
        .and_then(Value::as_str);
    if let Some(kind) = named {
        return kind.to_string();
    }
    if error.code == ErrorCode::INVALID_PARAMS {
        "invalid_argument".to_string()
    } else if error.code == ErrorCode::INVALID_REQUEST {
        "unavailable".to_string()
    } else {
        "internal".to_string()
    }
}

/// Read a result: an error result must name its kind, and `internal` is a panic or an unmapped failure.
pub fn classify(raw: &Raw) -> Outcome {
    if !raw.is_error {
        let body = if raw.text.is_empty() {
            Value::Null
        } else {
            basemind::wire::decode(&raw.text).unwrap_or_else(|_| Value::String(raw.text.clone()))
        };
        let notice = body.get("notice").is_some_and(|notice| !notice.is_null());
        return Outcome::Answered {
            notice,
            text: format!("{body} {}", raw.text),
        };
    }
    let kind = raw
        .structured
        .as_ref()
        .and_then(|structured| structured.get("error"))
        .and_then(Value::as_str);
    match kind {
        None => Outcome::Broken(format!("an error with no kind: {}", raw.text)),
        Some("internal") => Outcome::Broken(format!("an internal error: {}", raw.text)),
        Some(kind) => Outcome::Typed {
            kind: kind.to_string(),
            text: raw.text.clone(),
        },
    }
}

/// Whether the call is refused in a way the harness already treats as no defect: a feature-gated tool
/// or an agent tool the daemon serves.
fn tolerated(case: &Robust, outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Typed { text, .. } if crate::tolerated_failure(case.tool, text))
}

/// The verdict on one call: its status and the notes that say what was wrong.
pub fn judge(case: &Robust, outcome: &Outcome) -> (Status, Vec<String>) {
    if tolerated(case, outcome) {
        return (Status::Skipped, Vec::new());
    }
    let mut notes = Vec::new();
    match (outcome, case.want) {
        (Outcome::Broken(reason), _) => notes.push(reason.clone()),
        (Outcome::Typed { kind, .. }, Want::Typed(kinds) | Want::Either(kinds)) if !kinds.contains(&kind.as_str()) => {
            notes.push(format!("refused with `{kind}`, expected one of {kinds:?}"));
        }
        (Outcome::Typed { kind, .. }, Want::Answers) => {
            notes.push(format!("refused with `{kind}`, expected an answer"))
        }
        (Outcome::Answered { .. }, Want::Typed(kinds)) => notes.push(format!("answered, expected one of {kinds:?}")),
        _ => {}
    }
    let text = match outcome {
        Outcome::Answered { text, .. } | Outcome::Typed { text, .. } => text.as_str(),
        Outcome::Broken(_) => "",
    };
    if let Some(forbidden) = case.forbid.filter(|forbidden| text.contains(forbidden)) {
        notes.push(format!(
            "the call returned `{forbidden}`, which lies outside the repository"
        ));
    }
    let status = if notes.is_empty() { Status::Pass } else { Status::Fail };
    (status, notes)
}

async fn call(svc: &ServiceHandle, tool: &'static str, args: &Value) -> Outcome {
    let params = crate::call_params(tool, args);
    let outcome = tokio::time::timeout(crate::TOOL_TIMEOUT, svc.call_tool(params)).await;
    interpret(outcome)
}

fn interpret(outcome: Result<Result<CallToolResult, rmcp::ServiceError>, tokio::time::error::Elapsed>) -> Outcome {
    match outcome {
        Err(_) => Outcome::Broken(format!("timeout after {:?}", crate::TOOL_TIMEOUT)),
        Ok(Err(rmcp::ServiceError::McpError(error))) => match kind_of_error(&error) {
            kind if kind == "internal" => Outcome::Broken(format!("an internal error: {}", error.message)),
            kind => Outcome::Typed {
                kind,
                text: error.message.to_string(),
            },
        },
        Ok(Err(error)) => Outcome::Broken(format!("transport failure: {error}")),
        Ok(Ok(result)) => classify(&raw_of(&result)),
    }
}

fn record(case: &Robust, status: Status, notes: Vec<String>, outcome: &Outcome) -> VerbRecord {
    let mut facts: BTreeMap<String, u64> = BTreeMap::new();
    match outcome {
        Outcome::Answered { notice, .. } => {
            facts.insert("answered".to_string(), 1);
            facts.insert("notice".to_string(), u64::from(*notice));
        }
        Outcome::Typed { .. } => {
            facts.insert("typed_error".to_string(), 1);
        }
        Outcome::Broken(_) => {}
    }
    VerbRecord {
        label: case.label.clone(),
        tool: case.tool.to_string(),
        status,
        calls: 0,
        p50_us: 0,
        p95_us: 0,
        true_positives: u32::from(status == Status::Pass),
        missed: u32::from(status == Status::Fail),
        spurious: 0,
        notes,
        facts,
    }
}

async fn run_state(svc: &ServiceHandle, state: State, records: &mut Vec<VerbRecord>) {
    for case in cases::table().iter().filter(|case| case.state == state) {
        let outcome = call(svc, case.tool, &case.args).await;
        let (status, notes) = judge(case, &outcome);
        records.push(record(case, status, notes, &outcome));
    }
}

/// Calls that overlap a rescan of the same index: every one answers or is refused with a typed error.
async fn run_concurrent(svc: &ServiceHandle, root: &std::path::Path, records: &mut Vec<VerbRecord>) {
    for round in 0..CONCURRENT_ROUNDS {
        std::fs::write(
            root.join(format!("src/round_{round}.rs")),
            format!("pub fn round_{round}() {{}}\n"),
        )
        .expect("write a file for the rescan to find");
        let mut calls = JoinSet::new();
        for (tool, args) in cases::concurrent_calls() {
            let peer = svc.peer().clone();
            calls.spawn(async move {
                let params = crate::call_params(tool, &args);
                let outcome = tokio::time::timeout(crate::TOOL_TIMEOUT, peer.call_tool(params)).await;
                (tool, interpret(outcome))
            });
        }
        while let Some(joined) = calls.join_next().await {
            let (tool, outcome) = match joined {
                Ok(done) => done,
                Err(error) => (
                    "index_status",
                    Outcome::Broken(format!("a call task panicked: {error}")),
                ),
            };
            let case = Robust::concurrent(tool);
            let (status, notes) = judge(&case, &outcome);
            records.push(record(&case, status, notes, &outcome));
        }
    }
}

fn require_throwaway_state() {
    assert!(
        std::env::var_os(basemind::store::DATA_HOME_ENV).is_some() && std::env::var_os("BASEMIND_COMMS_DIR").is_some(),
        "set BASEMIND_DATA_HOME and BASEMIND_COMMS_DIR to a throwaway directory (scripts/harden.sh does)"
    );
}

fn print_table(records: &[VerbRecord]) {
    eprintln!("[robustness] {:<56} {:>7}  outcome", "case", "status");
    for record in records {
        let outcome = record.facts.keys().cloned().collect::<Vec<_>>().join("+");
        eprintln!("[robustness] {:<56} {:>7?}  {outcome}", record.label, record.status);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "verb robustness pass; invoke via scripts/harden.sh with BASEMIND_HARDEN_VERBS=1"]
async fn harden_robustness() {
    require_throwaway_state();
    basemind::cli::env_config::install_from_env().expect("install the engine configuration");
    let outside = tempfile::tempdir().expect("outside dir");
    let mut records: Vec<VerbRecord> = Vec::new();

    let empty = tempfile::tempdir().expect("empty root");
    let svc = crate::connect(empty.path()).await;
    run_state(&svc, State::Empty, &mut records).await;
    let _ = svc.cancel().await;

    let stale = tempfile::tempdir().expect("stale root");
    cases::build_fixture(stale.path(), outside.path(), false);
    let stale_root = stale.path().to_path_buf();
    tokio::task::spawn_blocking(move || crate::run_scan(&stale_root))
        .await
        .expect("scan join");
    cases::make_stale(stale.path());
    let svc = crate::connect(stale.path()).await;
    run_state(&svc, State::Stale, &mut records).await;
    let _ = svc.cancel().await;

    let populated = tempfile::tempdir().expect("populated root");
    cases::build_fixture(populated.path(), outside.path(), true);
    let populated_root = populated.path().to_path_buf();
    tokio::task::spawn_blocking(move || crate::run_scan(&populated_root))
        .await
        .expect("scan join");
    let svc = crate::connect(populated.path()).await;
    run_state(&svc, State::Populated, &mut records).await;
    run_concurrent(&svc, populated.path(), &mut records).await;
    let _ = svc.cancel().await;

    print_table(&records);
    append_verbs("robustness", &records);
    let failures: Vec<String> = records
        .iter()
        .filter(|record| record.status == Status::Fail)
        .map(|record| format!("{}: {}", record.label, record.notes.join("; ")))
        .collect();
    assert!(
        failures.is_empty(),
        "{} robustness case(s) panicked or answered outside the contract:\n  - {}",
        failures.len(),
        failures.join("\n  - ")
    );
}
