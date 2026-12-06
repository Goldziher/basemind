//! The stage-1 operations stop on a tripped token or a passed deadline, before any index read, and
//! answer as before under a control that stops nothing.

use std::time::Instant;

use super::graph_report::tests::{rust_crate, scanned_workspace};
use crate::engine::call_control::{CallControl, CancelToken};
use crate::engine::error::EngineError;
use crate::engine::types::deadcode::DeadcodeParams;
use crate::engine::types::explain::ExplainParams;
use crate::engine::types::graph::{CyclesParams, ImpactParams};
use crate::engine::types::refs::CodeRefsParams;
use crate::engine::workspace::Workspace;
use crate::path::RelPath;

type Run = fn(&Workspace, &CallControl) -> Result<(), EngineError>;

fn refs(ws: &Workspace, control: &CallControl) -> Result<(), EngineError> {
    let params = CodeRefsParams {
        name: Some("bee".to_owned()),
        relation: None,
        path: None,
        line: None,
        column: None,
        depth: None,
        match_mode: None,
        limit: None,
        cursor: None,
        max_tokens: None,
        encoding: Default::default(),
        resolution: None,
        changed: None,
    };
    ws.code_refs_until(params, control).map(drop)
}

fn impact(ws: &Workspace, control: &CallControl) -> Result<(), EngineError> {
    let params = ImpactParams {
        path: Some(RelPath::from("src/a.rs")),
        ..ImpactParams::default()
    };
    ws.code_impact_until(params, control).map(drop)
}

fn deadcode(ws: &Workspace, control: &CallControl) -> Result<(), EngineError> {
    ws.code_deadcode_until(DeadcodeParams::default(), control).map(drop)
}

fn cycles(ws: &Workspace, control: &CallControl) -> Result<(), EngineError> {
    ws.code_cycles_until(CyclesParams::default(), control).map(drop)
}

fn explain(ws: &Workspace, control: &CallControl) -> Result<(), EngineError> {
    let params = ExplainParams {
        target: "src/a.rs".to_owned(),
        ..ExplainParams::default()
    };
    ws.code_explain_until(params, control).map(drop)
}

const OPERATIONS: [(&str, Run); 5] = [
    ("code_refs", refs),
    ("code_impact", impact),
    ("code_deadcode", deadcode),
    ("code_cycles", cycles),
    ("code_explain", explain),
];

fn fixture() -> (tempfile::TempDir, Workspace) {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    rust_crate(dir.path());
    let ws = scanned_workspace(dir.path(), false);
    (dir, ws)
}

#[test]
fn a_tripped_token_stops_every_stage_one_operation_with_cancelled() {
    let (_dir, ws) = fixture();
    let token = CancelToken::new();
    token.cancel();
    let control = CallControl::new().with_cancel(token);
    for (name, run) in OPERATIONS {
        assert!(matches!(run(&ws, &control), Err(EngineError::Cancelled)), "{name}");
    }
}

#[test]
fn a_passed_deadline_stops_every_stage_one_operation_before_it_starts() {
    let (_dir, ws) = fixture();
    let control = CallControl::new().with_deadline(Instant::now());
    for (name, run) in OPERATIONS {
        assert!(matches!(run(&ws, &control), Err(EngineError::Cancelled)), "{name}");
    }
}

#[test]
fn a_control_that_stops_nothing_changes_no_answer() {
    let (_dir, ws) = fixture();
    let control = CallControl::new();
    for (name, run) in OPERATIONS {
        assert!(run(&ws, &control).is_ok(), "{name}");
    }
}
