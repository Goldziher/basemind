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
fn settled(name: &str, root: &Path, answer: Result<Value, EngineError>) -> Result<Value, String> {
    let mut value = answer
        .map_err(|error| error.to_string())
        .map_err(|message| message.replace(&root.display().to_string(), "<root>"))?;
    if name == "index_status" {
        return Ok(value["file_count"].clone());
    }
    // A save stamps the wall clock, which two calls cannot share.
    if name == "memory_save"
        && let Some(object) = value.as_object_mut()
    {
        object.remove("created_at");
        object.remove("updated_at");
    }
    // A rescan reports the workspace root it ran on and how long it took; two calls against two
    // directories cannot share either, and a refused root is already normalized above.
    if name == "index_rescan"
        && let Some(object) = value.as_object_mut()
    {
        object.remove("root");
        object.remove("elapsed_ms");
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
        &ws.root,
        op(ws, params).map(|answer| serde_json::to_value(answer).expect("answer serializes")),
    )
}

/// What `Workspace::call` answers for the same parameters.
fn through_call(ws: &Workspace, name: &str, params: &Value) -> Result<Value, String> {
    let request: Request = serde_json::from_value(json!({ "op": name, "params": params })).expect("request");
    assert_eq!(request.name(), name);
    settled(
        name,
        &ws.root,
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
                &ws.root,
                ws.code_grep_until(params, &|| false)
                    .map(|answer| serde_json::to_value(answer).expect("answer serializes")),
            )
        }),
        row("code_search", json!({"query": "main"}), |ws, n, p| {
            let params: CodeSearchParams = serde_json::from_value(p.clone()).expect("params");
            settled(
                n,
                &ws.root,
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
                &ws.root,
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
        row("code_tests", json!({"symbol": "main"}), |ws, n, p| {
            direct(ws, n, p, Workspace::code_tests)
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
                &ws.root,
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
    // The reads share one empty workspace. A call that writes (memory, the rescan) gets a fresh
    // pair, so neither side sees the other's change; their root paths are normalized, since a
    // refused-root error names the directory.
    let shared_dir = tempfile::tempdir().expect("tempdir");
    let shared = workspace(shared_dir.path());
    for (name, params, call_direct) in table() {
        let mutating = matches!(
            name,
            "index_rescan" | "memory_save" | "memory_delete" | "memory_clear" | "memory_export" | "memory_import"
        );
        let (through, direct) = if mutating {
            let call_dir = tempfile::tempdir().expect("tempdir");
            let direct_dir = tempfile::tempdir().expect("tempdir");
            (
                through_call(&workspace(call_dir.path()), name, &params),
                call_direct(&workspace(direct_dir.path()), name, &params),
            )
        } else {
            (
                through_call(&shared, name, &params),
                call_direct(&shared, name, &params),
            )
        };
        assert_eq!(through, direct, "{name}");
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
fn every_request_round_trips_through_serde() {
    for (name, params, _) in table() {
        let request: Request =
            serde_json::from_value(json!({ "op": name, "params": params })).expect("the table row is a request");
        let wire = serde_json::to_value(&request).expect("serializes");
        let back: Request = serde_json::from_value(wire.clone()).expect("its own wire form is a request");
        assert_eq!(serde_json::to_value(&back).expect("serializes"), wire, "{name}");
    }
}

/// Answers whose `Serialize` writes rendered rows, not the answer's own fields: the wire form keeps
/// less than the typed answer does (a row shows its line and text, not the byte offset behind them),
/// so reading it back cannot rebuild the same value. Their wire form is still round-tripped; only the
/// typed comparison is skipped. Naming them here is the allowlist: a new rendered answer must be
/// added with its reason, and a name that is not an operation fails the test.
const RENDERED_ROWS: &[(&str, &str)] = &[
    ("code_symbols", "`results` are `<path>:<line>: <signature>` rows"),
    ("code_grep", "`hits` is a file -> symbol -> rendered row map"),
    ("code_refs", "`hits` are path-grouped call-site maps"),
    ("code_search", "the page flattens the ranking's fields into one object"),
    ("docs_search", "the page flattens the document search's page object"),
    ("git_log", "commit and symbol-history rows are rendered strings"),
    ("git_blame", "`hunks` are rendered rows under a per-sha commit map"),
    ("git_by_path", "commit rows are rendered objects"),
    ("code_explain", "`callers` is a path-grouped map"),
];

/// How an answer was checked: through its typed value, or only through its wire form.
#[derive(Debug, PartialEq, Eq)]
enum Checked {
    Typed,
    Wire,
}

/// Round-trip an answer through its own wire form: the JSON `Serialize` writes reads back into the
/// same type, and writes the same JSON again.
fn round_trip_wire<T: Serialize + DeserializeOwned>(name: &str, value: &T) -> Checked {
    let wire = serde_json::to_value(value).expect("the answer serializes");
    let back: T = serde_json::from_value(wire.clone()).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(
        serde_json::to_value(&back).expect("serializes again"),
        wire,
        "{name}: the answer does not round-trip through its wire form"
    );
    Checked::Wire
}

/// [`round_trip_wire`], and the typed answer must also compare equal to the one that was written.
fn round_trip_typed<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(name: &str, value: &T) -> Checked {
    round_trip_wire(name, value);
    let wire = serde_json::to_value(value).expect("the answer serializes");
    let back: T = serde_json::from_value(wire).expect("the answer reads back");
    assert_eq!(&back, value, "{name}: the typed answer changed on the way back");
    Checked::Typed
}

/// The typed round-trip for a field-shaped answer, or the wire-only one for a rendered answer.
/// Matching every [`Response`] variant means a new operation cannot be added without deciding.
fn round_trip(name: &str, response: &Response) -> Checked {
    match response {
        Response::CodeOutline(answer) => round_trip_typed(name, answer),
        Response::CodeRead(answer) => round_trip_typed(name, answer),
        Response::CodeSymbols(answer) => round_trip_wire(name, answer),
        Response::CodeGrep(answer) => round_trip_wire(name, answer),
        #[cfg(feature = "code-search")]
        Response::CodeSearch(answer) => round_trip_wire(name, answer),
        #[cfg(not(feature = "code-search"))]
        Response::CodeSearch(answer) => round_trip_typed(name, answer),
        Response::CodeRefs(answer) => round_trip_wire(name, answer),
        Response::FindFiles(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "documents")]
        Response::DocsSearch(answer) => round_trip_wire(name, answer),
        #[cfg(not(feature = "documents"))]
        Response::DocsSearch(answer) => round_trip_typed(name, answer),
        Response::GitLog(answer) => round_trip_wire(name, answer),
        Response::GitBlame(answer) => round_trip_wire(name, answer),
        Response::GitDiff(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "memory")]
        Response::MemorySave(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "memory"))]
        Response::MemorySave(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "memory")]
        Response::MemorySearch(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "memory"))]
        Response::MemorySearch(answer) => round_trip_typed(name, answer),
        Response::IndexStatus(answer) => round_trip_typed(name, answer),
        Response::IndexRescan(answer) => round_trip_typed(name, answer),
        Response::GitChurn(answer) => round_trip_typed(name, answer),
        Response::GitHotspots(answer) => round_trip_typed(name, answer),
        Response::GitByPath(answer) => round_trip_wire(name, answer),
        Response::CodeCycles(answer) => round_trip_typed(name, answer),
        Response::CodeDeadcode(answer) => round_trip_typed(name, answer),
        Response::CodeExplain(answer) => round_trip_wire(name, answer),
        Response::CodeImpact(answer) => round_trip_typed(name, answer),
        Response::CodeMigrationCheck(answer) => round_trip_typed(name, answer),
        Response::CodePath(answer) => round_trip_typed(name, answer),
        Response::CodeContracts(answer) => round_trip_typed(name, answer),
        Response::CodeSafeDelete(answer) => round_trip_typed(name, answer),
        Response::CodeRenamePlan(answer) => round_trip_typed(name, answer),
        Response::CodeSignatureCheck(answer) => round_trip_typed(name, answer),
        Response::CodeContext(answer) => round_trip_typed(name, answer),
        Response::CodeTests(answer) => round_trip_typed(name, answer),
        Response::CodeUntested(answer) => round_trip_typed(name, answer),
        Response::GitSymbolDiff(answer) => round_trip_typed(name, answer),
        Response::GitCochange(answer) => round_trip_typed(name, answer),
        Response::Overview(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "code-search")]
        Response::CodeChunk(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "code-search"))]
        Response::CodeChunk(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "memory")]
        Response::MemoryDelete(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "memory"))]
        Response::MemoryDelete(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "memory")]
        Response::MemoryClear(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "memory"))]
        Response::MemoryClear(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "memory")]
        Response::MemoryExport(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "memory"))]
        Response::MemoryExport(answer) => round_trip_typed(name, answer),
        #[cfg(feature = "memory")]
        Response::MemoryImport(answer) => round_trip_typed(name, answer),
        #[cfg(not(feature = "memory"))]
        Response::MemoryImport(answer) => round_trip_typed(name, answer),
    }
}

/// Every operation answers on an empty fixture either through its typed value or, for a rendered
/// answer in [`RENDERED_ROWS`], at least through its wire form. `index_status` and `index_rescan`
/// always answer, so the check cannot pass by finding nothing.
#[test]
fn every_answer_reads_back_from_its_wire_form() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A git repository is an accepted workspace root, so `index_rescan` answers too.
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git init");
    let ws = workspace(dir.path());
    let rows = table();
    let names: Vec<&str> = rows.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(names, Request::NAMES);
    for (name, reason) in RENDERED_ROWS {
        assert!(
            Request::NAMES.contains(name),
            "`{name}` is in RENDERED_ROWS but not an operation; drop the entry"
        );
        assert!(!reason.is_empty(), "`{name}`: say why its answer is rendered");
    }

    let mut checked = 0;
    for &name in Request::NAMES {
        let (_, params, _) = rows
            .iter()
            .find(|(row, _, _)| *row == name)
            .expect("a table row per operation");
        let request: Request = serde_json::from_value(json!({ "op": name, "params": params })).expect("a request");
        let Ok(response) = ws.call(request, &CallControl::none()) else {
            // Not every operation answers on an empty fixture; the two that always do are asserted
            // below, so this cannot hide a table whose every row errors.
            continue;
        };
        let wire = serde_json::to_value(&response).expect("the answer serializes");
        // `Response`'s wire form is the answer alone, so its untagged reader cannot name the
        // operation; the typed per-variant check below is what asserts identity.
        serde_json::from_value::<Response>(wire.clone())
            .unwrap_or_else(|error| panic!("{name}: Response does not read the answer back: {error}"));
        let rendered = RENDERED_ROWS.iter().any(|(rendered, _)| *rendered == name);
        assert_eq!(
            round_trip(name, &response),
            if rendered { Checked::Wire } else { Checked::Typed },
            "{name}: rendered-row answers are wire-checked, field-shaped ones typed"
        );
        checked += 1;
    }
    assert!(
        checked >= 2,
        "index_status and index_rescan answer on an empty fixture, so at least two answers read back: {checked}"
    );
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

#[test]
fn rescanning_a_named_excluded_path_reports_why() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    std::fs::create_dir_all(root.join("vendor")).expect("mkdir");
    std::fs::write(root.join("vendor/x.py"), b"x = 1\n").expect("write");
    std::fs::write(root.join("kept.py"), b"y = 2\n").expect("write");
    std::fs::write(root.join("basemind.toml"), b"").expect("a workspace config");
    let ws = workspace(&root);
    let response = ws
        .rescan_own(crate::engine::types::index::IndexRescanParams {
            paths: Some(vec!["vendor/x.py".to_string(), "kept.py".to_string()]),
        })
        .expect("rescan");
    assert_eq!(response.not_indexed.len(), 1, "{:?}", response.not_indexed);
    assert!(
        response.not_indexed[0].starts_with("vendor/x.py: it matches the built-in exclude `**/vendor/**`"),
        "{:?}",
        response.not_indexed
    );
}

#[test]
fn index_rescan_with_empty_paths_is_rejected_not_a_full_scan() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    let ws = workspace(&root);
    let error = ws
        .rescan_own(crate::engine::types::index::IndexRescanParams {
            paths: Some(Vec::new()),
        })
        .expect_err("an empty list names nothing");
    assert!(error.to_string().contains("`paths` is empty"), "{error}");
    assert!(matches!(error, EngineError::InvalidArgument(_)), "{error:?}");
}

/// A Go call through another package's import is not a caller of this package's definition: the
/// pinned callers answer grades it `elsewhere` rather than `name_only`.
#[test]
fn a_go_call_through_another_packages_import_is_graded_elsewhere() {
    use crate::engine::types::refs::{CodeRefsParams, CodeRefsResult, Resolution};
    use crate::path::RelPath;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .expect("git init");
    assert!(status.success(), "git init");
    std::fs::create_dir_all(root.join("a")).expect("a");
    std::fs::create_dir_all(root.join("b")).expect("b");
    std::fs::write(root.join("a/a.go"), b"package a\n\nfunc New() {}\n").expect("a.go");
    std::fs::write(root.join("b/b.go"), b"package b\n\nfunc New() {}\n").expect("b.go");
    std::fs::write(
        root.join("main.go"),
        b"package main\n\nimport \"x/b\"\n\nfunc main() { b.New() }\n",
    )
    .expect("main.go");
    let ws = workspace(&root);
    ws.rescan_own(crate::engine::types::index::IndexRescanParams { paths: None })
        .expect("rescan");

    let params = CodeRefsParams {
        name: Some("New".to_string()),
        relation: Some("callers".to_string()),
        path: Some(RelPath::from("a/a.go")),
        ..serde_json::from_value(json!({})).expect("defaults")
    };
    let CodeRefsResult::Callers(answer) = ws.code_refs(params).expect("callers") else {
        panic!("callers answer");
    };
    let row = answer
        .hits
        .iter()
        .find(|hit| hit.path == RelPath::from("main.go"))
        .expect("the qualified call is listed, graded");
    assert_eq!(row.resolution, Resolution::Elsewhere, "{row:?}");
}

/// `code_refs` relation `implementations` accepts `path`/`line` to pin the base and scopes the
/// answer to that definition's language family: a TypeScript class is no implementor of a Java
/// interface it merely spells.
#[test]
fn implementations_pin_the_definition_by_path_and_skip_another_language_family() {
    use crate::engine::types::refs::{CodeRefsParams, CodeRefsResult};
    use crate::path::RelPath;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(&root)
        .status()
        .expect("git init");
    assert!(status.success(), "git init");
    std::fs::write(
        root.join("Message.java"),
        b"interface Message {}\nclass Child implements Message {}\n",
    )
    .expect("java");
    std::fs::write(
        root.join("other.ts"),
        b"interface Message {}\nclass Other implements Message {}\n",
    )
    .expect("ts");
    let ws = workspace(&root);
    ws.rescan_own(crate::engine::types::index::IndexRescanParams { paths: None })
        .expect("rescan");

    let params = |path: Option<&str>| CodeRefsParams {
        name: Some("Message".to_string()),
        relation: Some("implementations".to_string()),
        path: path.map(RelPath::from),
        line: path.map(|_| 1),
        ..serde_json::from_value(json!({})).expect("defaults")
    };
    let CodeRefsResult::Implementations(pinned) = ws.code_refs(params(Some("Message.java"))).expect("pinned") else {
        panic!("implementations answer");
    };
    assert_eq!(pinned.total, 1, "{:?}", pinned.hits);
    assert_eq!(pinned.hits[0].path.to_string(), "Message.java");

    let CodeRefsResult::Implementations(unpinned) = ws.code_refs(params(None)).expect("unpinned") else {
        panic!("implementations answer");
    };
    assert_eq!(
        unpinned.total, 2,
        "the unpinned name is defined in two families: {:?}",
        unpinned.hits
    );
    assert!(
        unpinned.notes.iter().any(|note| note.contains("language family")),
        "{:?}",
        unpinned.notes
    );
}
