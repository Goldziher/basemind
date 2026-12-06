use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::*;
use crate::engine::types::grep::CodeGrepParams;
use crate::engine::types::search::{CodeSearchParams, DocsSearchParams, GetChunkParams};

fn workspace(root: &Path) -> Workspace {
    crate::store::init_isolated_cache();
    let store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        crate::engine::workspace::OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

/// An operation's answer as the comparison reads it: its JSON without the top-level `elapsed_us`
/// each call measures for itself, or its error text. `index_status` carries more timings, so only
/// its file count is compared.
fn settled(name: &str, answer: Result<Value, EngineError>) -> Result<Value, String> {
    let mut value = answer.map_err(|error| error.to_string())?;
    if name == "index_status" {
        return Ok(value["file_count"].clone());
    }
    if let Some(object) = value.as_object_mut() {
        object.remove("elapsed_us");
    }
    Ok(value)
}

/// What the method answers when called directly with the parameters.
fn direct<P: DeserializeOwned, R: Serialize>(
    ws: &Workspace,
    name: &str,
    params: &Value,
    op: fn(&Workspace, P) -> Result<R, EngineError>,
) -> Result<Value, String> {
    let params: P = serde_json::from_value(params.clone()).expect("params of the table row");
    settled(
        name,
        op(ws, params).map(|answer| serde_json::to_value(answer).expect("answer serializes")),
    )
}

/// What `Workspace::call` answers for the same parameters.
fn through_call(ws: &Workspace, name: &str, params: &Value) -> Result<Value, String> {
    let request: Request = serde_json::from_value(json!({ "op": name, "params": params })).expect("request");
    assert_eq!(request.name(), name);
    settled(
        name,
        ws.call(request, &CallControl::none())
            .map(|response| serde_json::to_value(response).expect("response serializes")),
    )
}

type Direct = fn(&Workspace, &str, &Value) -> Result<Value, String>;

fn row(name: &'static str, params: Value, call_direct: Direct) -> (&'static str, Value, Direct) {
    (name, params, call_direct)
}

/// One row per operation: its name, minimal parameters and the direct call to compare with.
fn table() -> Vec<(&'static str, Value, Direct)> {
    vec![
        row("code_outline", json!({"path": "src/lib.rs"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_outline)
        }),
        row("code_read", json!({"path": "src/lib.rs"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_read)
        }),
        row("code_symbols", json!({"name": "main"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_symbols)
        }),
        row("code_grep", json!({"pattern": "fn"}), |ws, n, p| {
            let params: CodeGrepParams = serde_json::from_value(p.clone()).expect("params");
            settled(
                n,
                ws.code_grep_until(params, &|| false)
                    .map(|answer| serde_json::to_value(answer).expect("answer serializes")),
            )
        }),
        row("code_search", json!({"query": "main"}), |ws, n, p| {
            let params: CodeSearchParams = serde_json::from_value(p.clone()).expect("params");
            settled(
                n,
                ws.code_search(params, &|| false)
                    .map(|answer| serde_json::to_value(answer).expect("answer serializes")),
            )
        }),
        row("code_refs", json!({"name": "main"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_refs)
        }),
        row("find_files", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::find_files)
        }),
        row("docs_search", json!({"query": "readme"}), |ws, n, p| {
            let params: DocsSearchParams = serde_json::from_value(p.clone()).expect("params");
            settled(
                n,
                ws.docs_search(params, &|| false)
                    .map(|answer| serde_json::to_value(answer).expect("answer serializes")),
            )
        }),
        row("git_log", json!({}), |ws, n, p| direct(ws, n, p, Workspace::git_log)),
        row("git_blame", json!({"path": "src/lib.rs"}), |ws, n, p| {
            direct(ws, n, p, Workspace::git_blame)
        }),
        row("git_diff", json!({}), |ws, n, p| direct(ws, n, p, Workspace::git_diff)),
        row("memory_save", json!({"key": "k", "value": "v"}), |ws, n, p| {
            direct(ws, n, p, Workspace::memory_save)
        }),
        row("memory_search", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::memory_search)
        }),
        row("index_status", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::index_status)
        }),
        row("index_rescan", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::rescan_own)
        }),
        row("git_churn", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::git_churn)
        }),
        row("git_hotspots", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::git_hotspots)
        }),
        row("git_by_path", json!({"pattern": "src"}), |ws, n, p| {
            direct(ws, n, p, Workspace::git_by_path)
        }),
        row("code_cycles", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_cycles)
        }),
        row("code_deadcode", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_deadcode)
        }),
        row("code_explain", json!({"target": "main"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_explain)
        }),
        row("code_impact", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_impact)
        }),
        row("code_migration_check", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_migration_check)
        }),
        row("code_path", json!({"from": "a", "to": "b"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_path)
        }),
        row("code_contracts", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_contracts)
        }),
        row("code_safe_delete", json!({"symbol": "main"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_safe_delete)
        }),
        row(
            "code_rename_plan",
            json!({"symbol": "main", "new_name": "entry"}),
            |ws, n, p| direct(ws, n, p, Workspace::code_rename_plan),
        ),
        row(
            "code_signature_check",
            json!({"symbol": "main", "new_signature": "fn main()"}),
            |ws, n, p| direct(ws, n, p, Workspace::code_signature_check),
        ),
        row("code_context", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::task_context)
        }),
        row("code_untested", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_untested)
        }),
        row("git_symbol_diff", json!({"base": "HEAD"}), |ws, n, p| {
            direct(ws, n, p, Workspace::symbol_diff)
        }),
        row("git_cochange", json!({"path": "src/lib.rs"}), |ws, n, p| {
            direct(ws, n, p, Workspace::git_cochange)
        }),
        row("overview", json!({}), |ws, n, p| direct(ws, n, p, Workspace::overview)),
        row("code_chunk", json!({"path": "src/lib.rs"}), |ws, n, p| {
            let params: GetChunkParams = serde_json::from_value(p.clone()).expect("params");
            settled(
                n,
                ws.code_chunk(params)
                    .map(|answer| serde_json::to_value(answer).expect("answer serializes")),
            )
        }),
        row("memory_delete", json!({"key": "k"}), |ws, n, p| {
            direct(ws, n, p, Workspace::memory_delete)
        }),
        row("memory_clear", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::memory_clear)
        }),
        row("memory_export", json!({}), |ws, n, p| {
            direct(ws, n, p, Workspace::memory_export)
        }),
        row("memory_import", json!({"content": ""}), |ws, n, p| {
            direct(ws, n, p, Workspace::memory_import)
        }),
    ]
}

#[test]
fn every_operation_answers_as_its_method_does() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = workspace(dir.path());
    for (name, params, call_direct) in table() {
        assert_eq!(
            through_call(&ws, name, &params),
            call_direct(&ws, name, &params),
            "{name}"
        );
    }
}

#[test]
fn the_table_names_every_operation_once_in_the_order_the_enum_lists_them() {
    let names: Vec<&str> = table().iter().map(|(name, _, _)| *name).collect();
    assert_eq!(names, Request::NAMES);
}

#[test]
fn a_request_serializes_with_the_name_of_its_operation_and_a_response_reports_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = workspace(dir.path());
    for (name, params, _) in table() {
        let request: Request = serde_json::from_value(json!({ "op": name, "params": params })).expect("request");
        assert_eq!(serde_json::to_value(&request).expect("serializes")["op"], name);
        if let Ok(response) = ws.call(request, &CallControl::none()) {
            assert_eq!(response.name(), name);
        }
    }
}

#[test]
fn an_unknown_operation_is_not_a_request() {
    let parsed = serde_json::from_value::<Request>(json!({ "op": "code_teleport", "params": {} }));
    assert!(parsed.is_err());
}

#[test]
fn a_call_the_caller_cancelled_fails_with_cancelled_and_runs_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = workspace(dir.path());
    let cancelled = || true;
    let request = Request::IndexStatus(serde_json::from_value(json!({})).expect("params"));
    let error = ws
        .call(request, &CallControl::with_cancel(&cancelled))
        .expect_err("cancelled before it starts");
    assert!(matches!(error, EngineError::Cancelled), "{error}");
}

#[test]
fn a_call_nothing_cancels_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = workspace(dir.path());
    let not_cancelled = || false;
    let request = Request::IndexStatus(serde_json::from_value(json!({})).expect("params"));
    let response = ws
        .call(request, &CallControl::with_cancel(&not_cancelled))
        .expect("index_status answers");
    assert!(matches!(response, Response::IndexStatus(_)));
}
