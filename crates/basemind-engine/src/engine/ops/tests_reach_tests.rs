//! `code tests` and `code untested` over synthetic graphs and impact answers (reach, route grades,
//! run hints, scope and limit), and through a scanned Rust crate.

use super::*;
use crate::engine::ops::graph_report::tests::{I, graph_of};
use crate::engine::types::graph::{ImpactBuckets, ImpactCaller, ImpactHit, ImpactStep};

fn roles() -> crate::config::PathRoles {
    crate::config::PathRoles::from_scan(&crate::config::ConfigV1::with_defaults().scan)
}

fn hit(path: &str, depth: u8, via: &str) -> ImpactHit {
    ImpactHit {
        path: RelPath::from(path),
        depth,
        via: RelPath::from(via),
        in_cycle: false,
    }
}

fn caller(path: &str, depth: u8, resolution: &'static str) -> ImpactCaller {
    ImpactCaller {
        path: RelPath::from(path),
        line: 3,
        depth,
        symbol: None,
        holder: None,
        calls: "target".to_string(),
        resolution: (resolution).to_string(),
        proven: matches!(resolution, "same_file" | "imported"),
    }
}

fn step(path: &str, depth: u8) -> ImpactStep {
    ImpactStep {
        path: RelPath::from(path),
        depth,
        bucket: bucket_of(&RelPath::from(path), &roles()),
    }
}

/// An impact answer for the target `src/lib.rs` holding the given routes and order of work.
fn impact(affected: Vec<ImpactHit>, callers: Vec<ImpactCaller>, order: Vec<ImpactStep>) -> ImpactResponse {
    ImpactResponse {
        target: ("file").to_string(),
        targets: vec![RelPath::from("src/lib.rs")],
        definitions: Vec::new(),
        targets_truncated: false,
        scope_files: None,
        targets_in_cycles: Vec::new(),
        not_in_graph: Vec::new(),
        depth: DEPTH_MAX,
        affected_files: affected.len(),
        affected,
        truncated: true,
        truncated_reason: Some(("depth").to_string()),
        callers,
        callers_truncated_reason: None,
        dependencies: Vec::new(),
        dependencies_truncated_reason: None,
        calls: Vec::new(),
        impacted_files: order.len(),
        buckets: ImpactBuckets::default(),
        order,
        changes: None,
        coverage: crate::engine::types::graph::GraphCoverage::default(),
        notes: vec!["a note".to_string()],
        notice: None,
        elapsed_us: 0,
    }
}

#[test]
fn a_run_hint_names_the_framework_and_a_command_per_language() {
    let hint = |path: &str, js| run_hint(&RelPath::from(path), js);
    let cargo = Some(("cargo", "cargo test --test reach".to_string()));
    assert_eq!(hint("tests/reach.rs", JsRunner::Npm), cargo);
    assert_eq!(hint("crates/x/tests/reach.rs", JsRunner::Npm), cargo);
    assert_eq!(
        hint("src/a_tests.rs", JsRunner::Npm),
        Some(("cargo", "cargo test".to_string()))
    );
    assert_eq!(
        hint("pkg/test_a.py", JsRunner::Npm),
        Some(("pytest", "pytest pkg/test_a.py".to_string()))
    );
    assert_eq!(
        hint("web/a.test.ts", JsRunner::Vitest),
        Some(("vitest", "npx vitest run web/a.test.ts".to_string()))
    );
    assert_eq!(
        hint("web/a.spec.js", JsRunner::Jest),
        Some(("jest", "npx jest web/a.spec.js".to_string()))
    );
    assert_eq!(
        hint("web/a.test.tsx", JsRunner::Npm),
        Some(("npm", "npm test".to_string()))
    );
    assert_eq!(
        hint("pkg/a_test.go", JsRunner::Npm),
        Some(("go", "go test ./pkg".to_string()))
    );
    assert_eq!(hint("a_test.go", JsRunner::Npm), Some(("go", "go test .".to_string())));
    assert_eq!(
        hint("spec/a_spec.rb", JsRunner::Npm),
        Some(("rspec", "bundle exec rspec spec/a_spec.rb".to_string()))
    );
    assert_eq!(hint("tests/fixtures/data.txt", JsRunner::Npm), None);
    assert_eq!(hint("tests/has space.py", JsRunner::Npm), None);
    assert_eq!(
        hint("tests/test_user's.py", JsRunner::Npm),
        Some(("pytest", r"pytest 'tests/test_user'\''s.py'".to_string()))
    );
}

#[test]
fn the_js_runner_is_read_from_the_root_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(JsRunner::detect(dir.path()), JsRunner::Npm);
    std::fs::write(dir.path().join("package.json"), r#"{"devDependencies":{"jest":"29"}}"#).unwrap();
    assert_eq!(JsRunner::detect(dir.path()), JsRunner::Jest);
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"devDependencies":{"jest":"29","vitest":"2"}}"#,
    )
    .unwrap();
    assert_eq!(JsRunner::detect(dir.path()), JsRunner::Vitest);
}

#[test]
fn a_test_carries_the_grade_of_its_best_route() {
    let answer = impact(
        vec![
            hit("src/mid.rs", 1, "src/lib.rs"),
            hit("tests/by_import.rs", 2, "src/mid.rs"),
        ],
        vec![
            caller("tests/by_call.rs", 1, "name_only"),
            caller("tests/mixed.rs", 1, "name_only"),
            caller("tests/mixed.rs", 1, "same_file"),
            caller("tests/both.rs", 1, "name_only"),
        ],
        vec![],
    );
    let mut with_import = answer;
    with_import.affected.push(hit("tests/both.rs", 1, "src/lib.rs"));
    let route = |path: &str| route_of(&RelPath::from(path), &with_import);
    assert_eq!(
        route("tests/by_import.rs"),
        ("import".to_string(), "imported".to_string())
    );
    assert_eq!(route("tests/by_call.rs"), ("call".to_string(), "name_only".to_string()));
    assert_eq!(route("tests/mixed.rs"), ("call".to_string(), "same_file".to_string()));
    assert_eq!(route("tests/both.rs"), ("import".to_string(), "imported".to_string()));
}

#[test]
fn only_test_files_past_the_target_are_listed_with_distinct_run_commands() {
    let answer = impact(
        vec![
            hit("src/mid.rs", 1, "src/lib.rs"),
            hit("tests/a.rs", 2, "src/mid.rs"),
            hit("tests/b.rs", 2, "src/mid.rs"),
        ],
        vec![caller("web/c.test.ts", 1, "name_only")],
        vec![
            step("src/lib.rs", 0),
            step("src/mid.rs", 1),
            step("web/c.test.ts", 1),
            step("tests/a.rs", 2),
            step("tests/b.rs", 2),
            step("vendor/tests/v.rs", 2),
        ],
    );
    let response = tests_of(answer, JsRunner::Vitest, None);
    let rows: Vec<(String, u8, String, String)> = response
        .tests
        .iter()
        .map(|test| {
            (
                test.path.to_string(),
                test.depth,
                test.reached_by.clone(),
                test.grade.clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "web/c.test.ts".to_string(),
                1,
                "call".to_string(),
                "name_only".to_string()
            ),
            (
                "tests/a.rs".to_string(),
                2,
                "import".to_string(),
                "imported".to_string()
            ),
            (
                "tests/b.rs".to_string(),
                2,
                "import".to_string(),
                "imported".to_string()
            ),
        ]
    );
    assert_eq!(response.test_files, 3);
    assert_eq!(
        response.run,
        [
            "npx vitest run web/c.test.ts",
            "cargo test --test a",
            "cargo test --test b"
        ]
    );
    assert_eq!(response.tests[0].framework, Some("vitest".to_string()));
    assert_eq!(response.targets, [RelPath::from("src/lib.rs")]);
    assert_eq!(
        (response.truncated, response.truncated_reason),
        (true, Some("depth".to_string()))
    );
    assert_eq!(response.notes, ["a note"]);
}

#[test]
fn a_stopped_caller_walk_makes_the_test_list_truncated() {
    let mut answer = impact(Vec::new(), Vec::new(), Vec::new());
    answer.truncated = false;
    answer.truncated_reason = None;
    answer.callers_truncated_reason = Some(("scan_cap").to_string());
    let response = tests_of(answer, JsRunner::Npm, None);
    assert_eq!(
        (response.truncated, response.truncated_reason),
        (true, Some("scan_cap".to_string()))
    );
}

#[test]
fn a_target_no_test_reaches_has_no_tests() {
    let answer = impact(
        vec![hit("src/mid.rs", 1, "src/lib.rs")],
        vec![],
        vec![step("src/lib.rs", 0), step("src/mid.rs", 1)],
    );
    let response = tests_of(answer, JsRunner::Npm, None);
    assert!(response.tests.is_empty() && response.run.is_empty());
    assert_eq!(response.test_files, 0);
}

#[test]
fn test_reach_follows_imports_from_every_test_file() {
    let graph = graph_of(
        &[
            ("tests/t.rs", "src/a.rs", I),
            ("src/a.rs", "src/b.rs", I),
            ("src/c.rs", "src/b.rs", I),
            ("src/c.rs", "src/d.rs", I),
        ],
        "rust",
        true,
    );
    let reach = TestReach::of(&graph, &roles());
    assert_eq!(reach.test_files, 1);
    let file = |path: &str| reach.of_file(&RelPath::from(path));
    assert_eq!(file("src/a.rs"), (true, 1));
    assert_eq!(file("src/b.rs"), (true, 2));
    assert_eq!(file("src/c.rs"), (false, 0));
    assert_eq!(file("src/d.rs"), (false, 1));
    assert_eq!(file("src/not_in_graph.rs"), (false, 0));
}

#[test]
fn a_graph_without_tests_reaches_nothing() {
    let graph = graph_of(&[("src/a.rs", "src/b.rs", I)], "rust", true);
    let reach = TestReach::of(&graph, &roles());
    assert_eq!(reach.test_files, 0);
    assert_eq!(reach.of_file(&RelPath::from("src/b.rs")), (false, 1));
}

#[test]
fn only_the_repositorys_production_code_is_judged() {
    let judged = |path: &str, language: &str| is_production_code(&RelPath::from(path), language, &roles());
    assert!(judged("src/a.rs", "rust"));
    assert!(!judged("tests/a.rs", "rust"));
    assert!(!judged("src/a_test.go", "go"));
    assert!(!judged("vendor/a.go", "go"));
    assert!(!judged(".basemind/a.rs", "rust"));
    assert!(!judged("config/a.py", "python"));
    assert!(!judged("README.md", "markdown"));
}

#[test]
fn a_scope_is_a_file_or_a_directory() {
    let within = |path: &str, scope: Option<&str>| in_scope(&RelPath::from(path), scope);
    assert!(within("src/a.rs", None));
    assert!(within("src/a.rs", Some("")));
    assert!(within("src/a.rs", Some("src")));
    assert!(within("src/a.rs", Some("src/a.rs")));
    assert!(!within("src/a.rs", Some("sr")));
    assert!(!within("src/a.rs", Some("lib")));
}

#[test]
fn the_limit_is_one_to_the_maximum() {
    assert_eq!(untested_limit(None).unwrap(), 100);
    assert_eq!(untested_limit(Some(1)).unwrap(), 1);
    assert_eq!(untested_limit(Some(10_000)).unwrap(), 10_000);
    for bad in [0, 10_001] {
        let error = untested_limit(Some(bad)).expect_err("out of range");
        assert!(error.to_string().contains("`limit` is 1 to 10000"), "{error}");
    }
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod scanned {
    use super::*;
    use crate::engine::ops::graph_report::tests::{git, rust_crate, scanned_workspace, write};

    /// A Rust crate with one function and the integration test that imports and calls it.
    fn crate_with_a_test(root: &std::path::Path) {
        write(root, "basemind.toml", "");
        write(
            root,
            "Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
        );
        write(root, "src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
        write(
            root,
            "tests/reach.rs",
            "use fixture::add;\n\n#[test]\nfn adds() {\n    assert_eq!(add(1, 2), 3);\n}\n",
        );
    }

    /// [`scanned_workspace`] over `root`, holding a git-history index built in `history_dir`.
    fn scanned_with_history(root: &std::path::Path, history_dir: &std::path::Path) -> Workspace {
        let repo = std::sync::Arc::new(crate::git::Repo::discover(root).expect("repo"));
        let index = crate::git_history::GitHistoryIndex::open(history_dir).expect("history index");
        crate::git_history::builder::sync(&index, &repo, history_dir).expect("build the index");
        let ws = Workspace::new(
            crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store"),
            root.to_path_buf(),
            std::sync::Arc::new(crate::config::Config::with_defaults()),
            Some(repo),
            std::sync::Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
            Some(std::sync::Arc::new(index)),
            crate::engine::workspace::OpenOptions {
                background: false,
                read_only: false,
                forwards_writes: false,
                lazy_cache: false,
                history_sync: None,
                memory_owner: |_| "owner".to_string(),
            },
        );
        ws.rescan(None, crate::scanner::EmbedMode::Deferred, false)
            .expect("scan");
        ws
    }

    fn tests_for_symbol(ws: &Workspace, symbol: &str) -> TestsResponse {
        ws.code_tests(CodeTestsParams(ImpactParams {
            symbol: Some(symbol.to_string()),
            ..ImpactParams::default()
        }))
        .expect("tests")
    }

    #[test]
    fn a_symbol_target_lists_its_same_crate_test_with_import_and_call_evidence() {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        crate_with_a_test(dir.path());
        let ws = scanned_workspace(dir.path(), false);
        let response = tests_for_symbol(&ws, "add");
        assert_eq!(response.target, "symbol");
        assert_eq!(response.targets, [RelPath::from("src/lib.rs")]);
        assert_eq!(response.test_files, 1);
        let hit = &response.tests[0];
        assert_eq!(hit.path, RelPath::from("tests/reach.rs"));
        assert_eq!((hit.reached_by.as_str(), hit.grade.as_str()), ("import", "imported"));
        assert_eq!(hit.evidence, ["import", "name_call"]);
        assert!(
            response.notes.iter().any(|note| note.contains("co_change")),
            "a workspace without git says why co_change is missing: {:?}",
            response.notes
        );
    }

    #[test]
    fn a_test_committed_with_the_target_adds_co_change_evidence() {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        crate_with_a_test(root);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "add and its test"]);
        let history = tempfile::tempdir().expect("history dir");
        let ws = scanned_with_history(root, history.path());
        let response = tests_for_symbol(&ws, "add");
        assert_eq!(response.tests[0].evidence, ["import", "name_call", "co_change"]);
        assert!(
            !response.notes.iter().any(|note| note.contains("co_change")),
            "the index answered, so no note says it did not: {:?}",
            response.notes
        );
    }

    #[test]
    fn untested_symbols_are_ranked_by_the_fan_in_of_their_file() {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        rust_crate(dir.path());
        let ws = scanned_workspace(dir.path(), false);
        let response = ws.code_untested(UntestedParams::default()).expect("untested");
        assert_eq!(response.tested_files, 0);
        assert_eq!(response.untested_files, 5);
        assert_eq!(response.untested_symbols, response.symbols.len());
        assert!(!response.truncated);
        let first = &response.symbols[0];
        assert_eq!((first.name.as_str(), first.fan_in), ("ay", 2));
        let last = response.symbols.last().expect("a symbol");
        assert_eq!((last.name.as_str(), last.fan_in), ("dee", 0));
        assert!(
            response.notes.contains(&NO_TESTS_NOTE.to_string()),
            "{:?}",
            response.notes
        );

        let limited = ws
            .code_untested(UntestedParams {
                limit: Some(1),
                ..UntestedParams::default()
            })
            .expect("untested");
        assert_eq!(limited.symbols.len(), 1);
        assert!(limited.truncated);
        assert_eq!(limited.untested_symbols, response.untested_symbols);

        let scoped = ws
            .code_untested(UntestedParams {
                path: Some("src/c.rs".to_string()),
                ..UntestedParams::default()
            })
            .expect("untested");
        assert_eq!(scoped.untested_files, 1);
        assert!(
            scoped
                .symbols
                .iter()
                .all(|symbol| symbol.path == RelPath::from("src/c.rs"))
        );
    }

    #[test]
    fn tests_of_a_file_no_test_imports_is_empty_and_walks_to_the_deepest_level() {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        rust_crate(dir.path());
        let ws = scanned_workspace(dir.path(), false);
        let response = ws
            .code_tests(CodeTestsParams(ImpactParams {
                path: Some(RelPath::from("src/c.rs")),
                ..ImpactParams::default()
            }))
            .expect("tests");
        assert_eq!(response.target, "file");
        assert!(response.tests.is_empty());
        assert!(
            !response.truncated,
            "the walk ran to its end, not the default depth of 1"
        );
    }
}

#[test]
fn a_test_file_names_its_evidence_and_the_stem_it_is_named_after() {
    let stems = [
        ("tests/test_lib.py", "lib"),
        ("tests/lib_test.go", "lib"),
        ("tests/lib_tests.rs", "lib"),
        ("web/lib.test.ts", "lib"),
        ("src/test/LibTest.java", "lib"),
        ("spec/lib_spec.rb", "lib"),
        ("tests/other.rs", "other"),
        ("tests/test.rs", "test"),
    ];
    for (path, want) in stems {
        assert_eq!(tested_stem(&RelPath::from(path)), want, "{path}");
    }
    let answer = impact(
        vec![
            hit("tests/lib_test.rs", 1, "src/lib.rs"),
            hit("tests/other.rs", 1, "src/lib.rs"),
        ],
        vec![
            caller("tests/lib_test.rs", 1, "imported"),
            caller("tests/named.rs", 1, "name_only"),
        ],
        vec![
            step("src/lib.rs", 0),
            step("tests/lib_test.rs", 1),
            step("tests/other.rs", 1),
            step("tests/named.rs", 1),
        ],
    );
    let response = tests_of(answer, JsRunner::Npm, None);
    let evidence: Vec<(String, Vec<String>)> = response
        .tests
        .iter()
        .map(|test| (test.path.to_string(), test.evidence.clone()))
        .collect();
    assert_eq!(
        evidence,
        [
            (
                "tests/lib_test.rs".to_string(),
                vec![
                    "import".to_string(),
                    "name_call".to_string(),
                    "name_convention".to_string()
                ]
            ),
            ("tests/other.rs".to_string(), vec!["import".to_string()]),
            ("tests/named.rs".to_string(), vec!["name_call".to_string()]),
        ]
    );
}

#[test]
fn a_test_that_changed_with_the_target_carries_co_change_evidence() {
    let answer = impact(
        vec![hit("tests/lib_test.rs", 1, "src/lib.rs")],
        vec![],
        vec![step("src/lib.rs", 0), step("tests/lib_test.rs", 1)],
    );
    let co_changed: AHashSet<RelPath> = [RelPath::from("tests/lib_test.rs")].into_iter().collect();
    let response = tests_of(answer, JsRunner::Npm, Some(&co_changed));
    assert_eq!(
        response.tests[0].evidence,
        ["import", "co_change", "name_convention"],
        "co_change sits between the graph evidence and the name convention"
    );
}
