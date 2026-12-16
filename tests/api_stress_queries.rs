//! Stress of the public query surface with no CLI and no MCP: every `Workspace` operation on an
//! empty index, on an unindexed path and under argument extremes (0, 1, `u32::MAX`, empty, NUL and
//! 1 MB strings, forged cursors), plus the free query and path functions. A call may fail; it must
//! never panic. Deterministic: fixed argument tables and a fixed proptest seed.

mod api_stress_common;

use std::path::Path;

use api_stress_common::*;
use basemind::api::{CallControl, ErrorKind, RelPath, Store, VIEW_WORKING, Workspace};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use serde_json::{Value, json};

fn wire(op: &str, params: Value) -> Value {
    json!({"op": op, "params": params})
}

/// One request per operation of the table, with the numeric extreme `n` in every count, line,
/// depth and size position and the text extreme `t` in every string position.
fn requests(n: &Value, t: &Value) -> Vec<Value> {
    let file = json!("m0.rs");
    vec![
        wire("code_outline", json!({"path": t, "limit": n, "max_tokens": n})),
        wire(
            "code_outline",
            json!({"path": file, "limit": n, "max_tokens": n, "metrics": true, "encoding": "utf16"}),
        ),
        wire("code_read", json!({"path": file, "line": n, "end_line": n})),
        wire("code_read", json!({"path": file, "line": 1, "end_line": n})),
        wire("code_read", json!({"path": file, "line": n})),
        wire("code_read", json!({"path": t, "symbol": t})),
        wire("code_read", json!({"path": file, "symbol": "f0", "line": n})),
        wire("code_read", json!({"path": file, "symbol": t, "kind": t})),
        wire("code_symbols", json!({"name": t, "limit": n, "max_tokens": n})),
        wire(
            "code_symbols",
            json!({"name": "f", "fuzzy": true, "limit": n, "path": t, "language": t, "kind": t}),
        ),
        wire(
            "code_grep",
            json!({"pattern": t, "limit": n, "context": n, "max_tokens": n}),
        ),
        wire(
            "code_grep",
            json!({"pattern": t, "regex": true, "limit": n, "context": n, "path": t}),
        ),
        wire(
            "code_refs",
            json!({"name": t, "limit": n, "depth": n, "line": n, "column": n, "path": file}),
        ),
        wire(
            "code_refs",
            json!({"name": "g0", "relation": "callers", "path": file, "line": n, "column": n, "depth": n}),
        ),
        wire(
            "code_refs",
            json!({"name": t, "relation": "importers", "depth": n, "limit": n}),
        ),
        wire(
            "code_refs",
            json!({"name": t, "relation": "implementations", "limit": n}),
        ),
        wire(
            "code_refs",
            json!({"path": file, "line": n, "column": n, "relation": "definition"}),
        ),
        wire(
            "code_refs",
            json!({"relation": t, "match": t, "resolution": t, "changed": t}),
        ),
        wire(
            "find_files",
            json!({"query": t, "limit": n, "min_lines": n, "path": t, "language": t, "changed": t}),
        ),
        wire(
            "git_log",
            json!({"path": t, "limit": n, "line": n, "symbol": t, "query": t, "since": t, "until": t, "rev": t}),
        ),
        wire(
            "git_log",
            json!({"limit": n, "max_tokens": n, "files": true, "hash_mode": t}),
        ),
        wire(
            "git_blame",
            json!({"path": file, "line": n, "end_line": n, "limit": n, "rev": t}),
        ),
        wire("git_blame", json!({"path": t, "symbol": t})),
        wire("git_diff", json!({"path": t, "from": t, "to": t, "structural": true})),
        wire("index_status", json!({})),
        wire("git_churn", json!({"window": n, "top_k": n, "sort": t, "mailmap": t})),
        wire(
            "git_hotspots",
            json!({"limit": n, "since": t, "until": t, "rev": t, "path": t, "granularity": t, "sort": t}),
        ),
        wire(
            "git_by_path",
            json!({"pattern": t, "window": n, "limit": n, "include_files": true}),
        ),
        wire(
            "code_cycles",
            json!({"max_size": n, "path": t, "check_from": t, "check_to": t}),
        ),
        wire("code_deadcode", json!({"limit": n, "path": t, "kind": t, "tier": t})),
        wire(
            "code_explain",
            json!({"target": t, "limit": n, "depth": n, "max_tokens": n, "sections": t}),
        ),
        wire("code_explain", json!({"target": "f0", "limit": n, "depth": n})),
        wire(
            "code_impact",
            json!({"path": file, "depth": n, "symbol": t, "symbol_line": n, "diff": t}),
        ),
        wire("code_migration_check", json!({"name": t})),
        wire("code_path", json!({"from": t, "to": t, "max_depth": n, "routes": n})),
        wire(
            "code_path",
            json!({"from": "m0.rs", "to": "m1.rs", "max_depth": n, "routes": n}),
        ),
        wire("code_contracts", json!({"limit": n, "path": t})),
        wire("code_safe_delete", json!({"symbol": t})),
        wire("code_rename_plan", json!({"symbol": t, "new_name": t})),
        wire("code_signature_check", json!({"symbol": t, "new_signature": t})),
        wire(
            "code_context",
            json!({"task": t, "token_budget": n, "path": t, "symbol": t}),
        ),
        wire("code_tests", json!({"path": file, "depth": n})),
        wire("code_untested", json!({"limit": n, "path": t})),
        wire("git_symbol_diff", json!({"base": t, "to": t, "path": t})),
        wire(
            "git_cochange",
            json!({"path": file, "min_support": n, "limit": n, "max_files": n, "since": t}),
        ),
        wire("overview", json!({"limit": n, "sections": t})),
        wire(
            "code_search",
            json!({"query": t, "limit": n, "max_tokens": n, "near_line": n, "snippet_lines": n}),
        ),
        wire(
            "docs_search",
            json!({"query": t, "limit": n, "per_doc": n, "max_tokens": n}),
        ),
        wire("code_chunk", json!({"path": file, "byte_start": n})),
        wire("index_rescan", json!({"paths": [t]})),
    ]
}

fn extreme_cases() -> Vec<(Value, Value)> {
    let big = Value::String("x".repeat(1 << 20));
    vec![
        (json!(0), json!("")),
        (json!(1), json!("")),
        (json!(u32::MAX), json!("")),
        (json!(0), json!("m0.rs")),
        (json!(1), json!("m0.rs")),
        (json!(u32::MAX), json!("m0.rs")),
        (json!(u32::MAX), json!("a\0b")),
        (json!(1), json!("\0")),
        (json!(1), json!("../../etc/passwd")),
        (json!(1), json!("/")),
        (json!(1), big),
    ]
}

struct Tally {
    parsed: usize,
    ok: usize,
    panics: Vec<String>,
}

fn run_all(workspace: &Workspace, cases: &[(Value, Value)]) -> Tally {
    let mut tally = Tally {
        parsed: 0,
        ok: 0,
        panics: Vec::new(),
    };
    for (n, t) in cases {
        for request in requests(n, t) {
            match caught(|| call_json(workspace, &request)) {
                Err(message) => {
                    let shown: String = request.to_string().chars().take(160).collect();
                    tally.panics.push(format!("{shown}: {message}"));
                }
                Ok(Err(_)) => {}
                Ok(Ok(answer)) => {
                    tally.parsed += 1;
                    tally.ok += usize::from(answer.is_ok());
                }
            }
        }
    }
    tally
}

fn scanned_repo() -> tempfile::TempDir {
    init();
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    write_corpus(dir.path(), 6);
    git_commit_all(dir.path());
    dir
}

fn assert_no_panics(tally: &Tally, what: &str) {
    assert!(
        tally.panics.is_empty(),
        "{what}: {} request(s) panicked:\n{}",
        tally.panics.len(),
        tally.panics.join("\n")
    );
}

#[test]
fn every_baseline_request_parses_so_the_stress_tables_are_not_vacuous() {
    let baseline = requests(&json!(1), &json!("m0.rs"));
    assert!(baseline.len() >= 45);
    for request in baseline {
        let parsed: Result<basemind::api::Request, _> = serde_json::from_value(request.clone());
        assert!(parsed.is_ok(), "{request} does not parse: {:?}", parsed.err());
    }
}

#[test]
fn every_operation_answers_or_errors_on_an_unscanned_empty_repository() {
    init();
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), false).expect("open without a scan");

    let tally = run_all(&workspace, &extreme_cases());
    assert_no_panics(&tally, "an unscanned empty repository");
    assert!(tally.parsed >= 45 * 6, "the requests ran: {}", tally.parsed);
}

#[test]
fn every_operation_answers_or_errors_on_a_scanned_empty_directory() {
    init();
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and scan nothing");

    let tally = run_all(&workspace, &extreme_cases());
    assert_no_panics(&tally, "a scanned empty directory");
}

#[test]
fn every_operation_survives_the_argument_extremes_on_an_indexed_repository() {
    let dir = scanned_repo();
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and scan");

    let tally = run_all(&workspace, &extreme_cases());
    assert_no_panics(&tally, "an indexed repository");
    assert!(tally.ok > 0, "some requests succeed: the corpus is indexed");
}

#[test]
fn every_operation_survives_paths_that_are_not_indexed() {
    let dir = scanned_repo();
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and scan");

    let spellings = [
        "nope/missing.rs",
        "../m0.rs",
        "./m0.rs",
        "m0.rs/",
        "m0.rs/x",
        "M0.RS",
        "m0.rs\0",
        "/etc/passwd",
        "//",
        ".",
        "..",
        "m0",
        "\u{202e}m0.rs",
    ];
    let cases: Vec<(Value, Value)> = spellings.iter().map(|text| (json!(1), json!(text))).collect();
    let tally = run_all(&workspace, &cases);
    assert_no_panics(&tally, "an unindexed path");

    let answer = call_json(&workspace, &wire("code_outline", json!({"path": "nope/missing.rs"}))).unwrap();
    assert!(answer.is_err(), "an unindexed file has no outline");
}

#[test]
fn a_non_utf8_path_in_the_wire_form_is_an_error_not_a_panic() {
    let dir = scanned_repo();
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and scan");

    for path in [
        json!({"bytes": [255, 254, 0]}),
        json!({"bytes": []}),
        json!({"bytes": [47]}),
    ] {
        for op in ["code_outline", "code_read", "git_blame", "code_chunk"] {
            let params = match op {
                "code_read" => json!({"path": path, "line": 1}),
                _ => json!({"path": path}),
            };
            let request = wire(op, params);
            let outcome = caught(|| call_json(&workspace, &request)).unwrap_or_else(|m| panic!("{request}: {m}"));
            if let Ok(answer) = outcome {
                assert!(answer.is_err(), "{request} names no indexed file");
            }
        }
    }
}

#[test]
fn forged_and_malformed_cursors_are_refused_or_empty_never_a_panic() {
    let dir = scanned_repo();
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and scan");

    let mut cursors = vec![
        String::new(),
        "!!!".into(),
        "AAAA".into(),
        "=".into(),
        "A".repeat(1 << 20),
        "\0".into(),
        "-".repeat(7),
    ];
    for snapshot in 0..8u32 {
        for offset in [
            0u64,
            1,
            2,
            u64::from(u32::MAX),
            1 << 32,
            (1 << 32) | 7,
            u64::MAX - 1,
            u64::MAX,
        ] {
            cursors.push(basemind::testing::encode_in_memory_cursor(offset, snapshot));
        }
    }
    let with_cursor = |cursor: &str| {
        vec![
            wire("code_outline", json!({"path": "m0.rs", "cursor": cursor})),
            wire("code_symbols", json!({"name": "f", "cursor": cursor})),
            wire("code_symbols", json!({"name": "f", "fuzzy": true, "cursor": cursor})),
            wire("code_grep", json!({"pattern": "g", "cursor": cursor})),
            wire("code_refs", json!({"name": "g0", "cursor": cursor})),
            wire(
                "code_refs",
                json!({"name": "m0", "relation": "importers", "cursor": cursor}),
            ),
            wire("find_files", json!({"cursor": cursor})),
            wire("find_files", json!({"query": "m", "cursor": cursor})),
            wire("git_log", json!({"cursor": cursor})),
            wire("git_log", json!({"path": "m0.rs", "cursor": cursor})),
            wire("git_by_path", json!({"pattern": "m0", "cursor": cursor})),
            wire("git_blame", json!({"path": "m0.rs", "cursor": cursor})),
            wire("code_search", json!({"query": "f0", "cursor": cursor})),
            wire("docs_search", json!({"query": "f0", "cursor": cursor})),
        ]
    };
    let mut panics = Vec::new();
    let mut parsed = 0;
    for cursor in &cursors {
        for request in with_cursor(cursor) {
            match caught(|| call_json(&workspace, &request)) {
                Err(message) => panics.push(format!(
                    "{}: {message}",
                    request.to_string().chars().take(120).collect::<String>()
                )),
                Ok(Ok(_)) => parsed += 1,
                Ok(Err(_)) => {}
            }
        }
    }
    assert!(panics.is_empty(), "forged cursors panicked:\n{}", panics.join("\n"));
    assert!(parsed > 100, "the cursor requests ran: {parsed}");
}

#[test]
fn numbers_outside_a_parameters_range_fail_to_parse_instead_of_wrapping() {
    for bad in [
        json!(-1),
        json!(1.5),
        json!(u64::MAX),
        json!("7"),
        json!(u64::from(u32::MAX) + 1),
    ] {
        for (op, field, extra) in [
            ("code_symbols", "limit", json!({"name": "f"})),
            ("code_outline", "max_tokens", json!({"path": "m0.rs"})),
            ("code_read", "line", json!({"path": "m0.rs"})),
            ("code_read", "end_line", json!({"path": "m0.rs", "line": 1})),
            ("git_blame", "line", json!({"path": "m0.rs"})),
            ("code_explain", "depth", json!({"target": "f0"})),
            ("find_files", "min_lines", json!({})),
            ("git_churn", "window", json!({})),
        ] {
            let mut params = extra;
            params[field] = bad.clone();
            let request = wire(op, params);
            let parsed = caught(|| serde_json::from_value::<basemind::api::Request>(request.clone()))
                .unwrap_or_else(|message| panic!("{request}: {message}"));
            assert!(parsed.is_err(), "{request} must not parse");
        }
    }
}

#[test]
fn unknown_operations_and_fields_are_refused() {
    for request in [
        json!({"op": "no_such_op", "params": {}}),
        json!({"op": "code_outline", "params": {"path": "m0.rs", "bogus": 1}}),
        json!({"op": "code_outline"}),
        json!({"op": "", "params": null}),
        json!({}),
        json!([]),
        json!(null),
    ] {
        let parsed = caught(|| serde_json::from_value::<basemind::api::Request>(request.clone()))
            .unwrap_or_else(|message| panic!("{request}: {message}"));
        assert!(parsed.is_err(), "{request} must not parse");
    }
}

#[test]
fn a_call_the_caller_already_cancelled_runs_nothing_and_says_cancelled() {
    let dir = scanned_repo();
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and scan");
    let cancelled = || true;

    for request in requests(&json!(1), &json!("m0.rs")) {
        let parsed: basemind::api::Request = serde_json::from_value(request.clone()).unwrap();
        let error = workspace
            .call(parsed, &CallControl::with_cancel(&cancelled))
            .expect_err("a cancelled call fails");
        assert_eq!(error.kind(), ErrorKind::Cancelled, "{request}");
    }
}

#[test]
fn the_free_query_functions_fail_cleanly_on_an_empty_index_and_an_unindexed_path() {
    init();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), VIEW_WORKING).unwrap();
    let huge = "y".repeat(1 << 20);
    let names = ["", "m0.rs", "a\0b", "../x", huge.as_str()];

    for name in names {
        no_panic("file_outline", || {
            assert!(
                basemind::query::file_outline(&store, name).is_err(),
                "nothing is indexed"
            );
        });
        no_panic("file_outline_l2", || {
            assert!(basemind::query::file_outline_l2(&store, name, dir.path()).is_err());
        });
        no_panic("search_symbols", || {
            basemind::query::search_symbols(&store, name, None).ok()
        });
        no_panic("dependents_of", || basemind::query::dependents_of(&store, name).ok());
        for position in [0, 1, u32::MAX] {
            let rel = RelPath::from(name);
            no_panic("resolved_references", || {
                basemind::query::resolved_references(&store, &rel, position)
            });
            no_panic("definition_of", || {
                basemind::query::definition_of(&store, &rel, position)
            });
        }
    }
    no_panic("search_symbols over every kind", || {
        for kind in [
            basemind::extract::SymbolKind::Function,
            basemind::extract::SymbolKind::Struct,
        ] {
            let _ = basemind::query::search_symbols(&store, "f", Some(kind));
        }
    });
}

#[test]
fn rescan_path_resolution_refuses_bad_spellings_without_panicking() {
    init();
    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), 2);
    let huge = "z".repeat(1 << 20);
    let spellings: Vec<Vec<String>> = vec![
        vec![],
        vec![String::new()],
        vec!["\0".into()],
        vec!["..".into(), "../..".into(), "a/b/../../..".into()],
        vec!["/".into(), "//".into(), "/etc/passwd".into()],
        vec![".".into(), "./".into()],
        vec![huge],
        vec!["m0.rs".into(), "m0.rs".into(), "m1.rs".into()],
        vec!["m0.rs".into(), "nope.rs".into()],
    ];
    for raw in spellings {
        let outcome = no_panic("resolve_rescan_paths", || {
            basemind::engine::scan::resolve_rescan_paths(dir.path(), &raw)
        });
        if raw.iter().any(|spelling| spelling == "nope.rs") {
            assert_eq!(
                outcome.as_ref().unwrap(),
                &vec![dir.path().join("m0.rs")],
                "a path missing from disk and index is left out"
            );
        }
        if raw.is_empty() {
            assert_eq!(outcome.unwrap(), Vec::<std::path::PathBuf>::new());
        }
    }
}

fn run_property<S: Strategy>(strategy: S, body: impl Fn(S::Value) -> Result<(), TestCaseError>) {
    let config = Config {
        cases: 256,
        failure_persistence: None,
        ..Config::default()
    };
    let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &[7u8; 32]);
    let mut runner = TestRunner::new_with_rng(config, rng);
    if let Err(failure) = runner.run(&strategy, body) {
        panic!("{failure}");
    }
}

#[test]
fn path_helpers_never_panic_and_never_let_a_result_escape_the_root() {
    init();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let canonical = root.canonicalize().unwrap();
    let spelling = prop::collection::vec(any::<u8>(), 0..96);

    run_property(spelling, |bytes| {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let normalized = basemind::path::normalize_query_path(&text, &root);
        if !text.starts_with('/')
            && let Some(key) = normalized
        {
            prop_assert!(!key.starts_with('/'), "{text:?} -> {key:?}");
            prop_assert!(!key.split('/').any(|part| part == ".."), "{text:?} -> {key:?}");
        }
        let rel = RelPath::from(bytes.as_slice());
        if let Ok(joined) = basemind::path::lexical_file(&root, &rel) {
            prop_assert!(joined.starts_with(&root), "{rel:?} -> {joined:?}");
        }
        if let Ok(read) = basemind::path::contained_file(&root, &rel) {
            prop_assert!(
                read.starts_with(&root) || read.starts_with(&canonical),
                "{rel:?} -> {read:?}"
            );
        }
        let _ = basemind::path_filter::PathFilter::parse(&text).map(|filter| filter.matches(&bytes));
        let _ = basemind::source_text::as_text(&bytes);
        Ok(())
    });
}

#[test]
fn path_helpers_accept_the_extreme_spellings() {
    let root = Path::new("/definitely/not/a/real/root");
    let huge = "q/".repeat(1 << 19);
    for spelling in ["", "\0", ".", "..", "../../..", "/", "//", huge.as_str()] {
        no_panic("normalize_query_path", || {
            basemind::path::normalize_query_path(spelling, root)
        });
        let rel = RelPath::from(spelling);
        let _ = no_panic("lexical_file", || basemind::path::lexical_file(root, &rel));
        let _ = no_panic("contained_file", || basemind::path::contained_file(root, &rel));
        let _ = no_panic("PathFilter", || {
            basemind::path_filter::PathFilter::parse(spelling).map(|filter| filter.matches(spelling.as_bytes()))
        });
    }
    assert!(basemind::path::lexical_file(root, &RelPath::from("../x")).is_err());
    assert!(basemind::path::lexical_file(root, &RelPath::from("/x")).is_err());
    assert!(basemind::path::lexical_file(root, &RelPath::from("")).is_err());
}
