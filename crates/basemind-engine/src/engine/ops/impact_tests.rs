//! `code impact` over a synthetic graph (the walk, cycle marks, files outside the graph) and through
//! a scanned Rust crate (file, symbol and diff targets, depth, refusals).

use super::*;
use crate::engine::ops::graph_report::tests::{I, graph_of};

fn roles() -> crate::config::PathRoles {
    crate::config::PathRoles::from_scan(&crate::config::ConfigV1::with_defaults().scan)
}

fn rows(response: &ImpactResponse) -> Vec<(String, u8, String, bool)> {
    response
        .affected
        .iter()
        .map(|hit| (hit.path.to_string(), hit.depth, hit.via.to_string(), hit.in_cycle))
        .collect()
}

fn targets(paths: &[&str]) -> Targets {
    Targets {
        kind: "file",
        truncated: false,
        paths: paths.iter().map(|path| RelPath::from(*path)).collect(),
        definitions: Vec::new(),
        scope_files: None,
    }
}

/// `leaf` is imported by `mid`, which `top` and the cycle `p <-> q` import.
fn chain_graph() -> ImportGraph {
    graph_of(
        &[
            ("mid", "leaf", I),
            ("top", "mid", I),
            ("p", "mid", I),
            ("p", "q", I),
            ("q", "p", I),
        ],
        "rust",
        true,
    )
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
fn workspace_for_answers() -> (tempfile::TempDir, Workspace) {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    crate::engine::ops::graph_report::tests::rust_crate(dir.path());
    let ws = crate::engine::ops::graph_report::tests::scanned_workspace(dir.path(), false);
    (dir, ws)
}

#[test]
fn the_walk_reports_each_file_once_at_its_depth_and_marks_cycles() {
    let graph = chain_graph();
    let one = answer(&graph, targets(&["leaf"]), WalkLimits::new(None), Tiers::RUNTIME);
    assert_eq!(rows(&one), [("mid".to_string(), 1, "leaf".to_string(), false)]);
    assert_eq!((one.truncated, one.truncated_reason), (true, Some("depth".to_string())));

    let deep = answer(
        &graph,
        targets(&["leaf", "gone"]),
        WalkLimits::new(Some(5)),
        Tiers::RUNTIME,
    );
    assert_eq!(
        rows(&deep),
        [
            ("mid".to_string(), 1, "leaf".to_string(), false),
            ("p".to_string(), 2, "mid".to_string(), true),
            ("top".to_string(), 2, "mid".to_string(), false),
            ("q".to_string(), 3, "p".to_string(), true),
        ]
    );
    assert_eq!(deep.affected_files, 4);
    assert!(!deep.truncated && deep.truncated_reason.is_none());
    assert_eq!(deep.not_in_graph, [RelPath::from("gone")]);

    let down = answer(&graph, targets(&["top"]), WalkLimits::new(Some(5)), Tiers::RUNTIME);
    let imports: Vec<(String, u8, String)> = down
        .dependencies
        .iter()
        .map(|hit| (hit.path.to_string(), hit.depth, hit.via.to_string()))
        .collect();
    assert_eq!(
        imports,
        [
            ("mid".to_string(), 1, "top".to_string()),
            ("leaf".to_string(), 2, "mid".to_string())
        ]
    );
    assert_eq!(down.dependencies_truncated_reason, None);
    let shallow = answer(&graph, targets(&["top"]), WalkLimits::new(None), Tiers::RUNTIME);
    assert_eq!(shallow.dependencies_truncated_reason, Some("depth".to_string()));

    let from_cycle = answer(&graph, targets(&["q"]), WalkLimits::new(None), Tiers::RUNTIME);
    assert_eq!(from_cycle.targets_in_cycles, [RelPath::from("q")]);
}

#[test]
fn the_answer_buckets_its_impacted_files_and_orders_the_work() {
    let graph = graph_of(
        &[
            ("mid", "leaf", I),
            ("tests/top_test.rs", "mid", I),
            ("vendor/v.rs", "mid", I),
        ],
        "rust",
        true,
    );
    let mut response = answer(&graph, targets(&["leaf"]), WalkLimits::new(Some(2)), Tiers::RUNTIME);
    super::impact_order::finish(&mut response, &roles());
    assert_eq!(response.impacted_files, 3);
    assert_eq!(
        response.buckets,
        ImpactBuckets {
            prod: 1,
            config: 0,
            test: 1,
            external: 1
        }
    );
    let order: Vec<(String, u8)> = response
        .order
        .iter()
        .map(|step| (step.path.to_string(), step.depth))
        .collect();
    assert_eq!(
        order,
        [
            ("leaf".to_string(), 0),
            ("mid".to_string(), 1),
            ("tests/top_test.rs".to_string(), 2),
            ("vendor/v.rs".to_string(), 2)
        ]
    );
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod scanned {
    use super::*;
    use crate::engine::ops::graph_report::tests::{git, rust_crate, scanned_workspace, write};

    fn affected(response: &ImpactResponse) -> Vec<(String, u8)> {
        response
            .affected
            .iter()
            .map(|hit| (hit.path.to_string(), hit.depth))
            .collect()
    }

    #[test]
    fn a_file_and_a_symbol_reach_their_importers_by_depth() {
        let (_dir, ws) = workspace_for_answers();
        let by_file = ws
            .code_impact(ImpactParams {
                path: Some(RelPath::from("src/c.rs")),
                ..ImpactParams::default()
            })
            .expect("impact");
        assert_eq!(by_file.target, "file");
        assert_eq!(affected(&by_file), [("src/d.rs".to_string(), 1)]);
        assert!(by_file.notes.is_empty(), "{:?}", by_file.notes);

        let by_symbol = ws
            .code_impact(ImpactParams {
                symbol: Some("ay".to_string()),
                depth: Some(2),
                ..ImpactParams::default()
            })
            .expect("impact");
        assert_eq!(by_symbol.target, "symbol");
        assert_eq!(by_symbol.targets, [RelPath::from("src/a.rs")]);
        assert_eq!(by_symbol.definitions.len(), 1);
        assert_eq!(by_symbol.definitions[0].kind, "function");
        assert_eq!(
            affected(&by_symbol),
            [
                ("src/b.rs".to_string(), 1),
                ("src/c.rs".to_string(), 1),
                ("src/d.rs".to_string(), 2)
            ]
        );
        assert_eq!(by_symbol.targets_in_cycles, [RelPath::from("src/a.rs")]);
        assert!(by_symbol.affected[0].in_cycle && !by_symbol.affected[1].in_cycle);

        let with_decls = ws
            .code_impact(ImpactParams {
                path: Some(RelPath::from("src/c.rs")),
                include_module_decls: true,
                ..ImpactParams::default()
            })
            .expect("impact");
        assert_eq!(
            affected(&with_decls),
            [("src/d.rs".to_string(), 1), ("src/lib.rs".to_string(), 1)]
        );
    }

    #[test]
    fn a_symbol_lists_graded_callers_and_what_it_depends_on() {
        let (_dir, ws) = workspace_for_answers();
        let impact = ws
            .code_impact(ImpactParams {
                symbol: Some("ay".to_string()),
                depth: Some(2),
                ..ImpactParams::default()
            })
            .expect("impact");
        let direct: Vec<_> = impact
            .callers
            .iter()
            .filter(|caller| caller.depth == 1)
            .map(|caller| {
                (
                    caller.path.to_string(),
                    caller.line,
                    caller.symbol.clone().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            direct,
            [
                ("src/b.rs".to_string(), 3, "_x".to_string()),
                ("src/c.rs".to_string(), 2, "sea".to_string())
            ]
        );
        assert!(
            impact
                .callers
                .iter()
                .all(|caller| caller.calls == "ay" || caller.depth == 2)
        );
        for caller in &impact.callers {
            assert_eq!(
                caller.proven,
                matches!(caller.resolution.as_str(), "same_file" | "imported"),
                "{caller:?}"
            );
        }
        // A caller is followed to the next depth only when its edge is proven.
        let sea_proven = impact
            .callers
            .iter()
            .any(|caller| caller.path == RelPath::from("src/c.rs") && caller.proven);
        let indirect: Vec<_> = impact
            .callers
            .iter()
            .filter(|caller| caller.depth == 2)
            .map(|caller| (caller.path.to_string(), caller.line, caller.calls.as_str()))
            .collect();
        if sea_proven {
            assert_eq!(indirect, [("src/d.rs".to_string(), 2, "sea")]);
        } else {
            assert!(indirect.is_empty(), "{indirect:?}");
        }
        assert_eq!(impact.callers_truncated_reason, None);

        assert_eq!(impact.calls.len(), 1, "{:?}", impact.calls);
        let callee = &impact.calls[0];
        assert_eq!(
            (callee.from.to_string(), callee.name.as_str()),
            ("src/a.rs".to_string(), "bee")
        );
        assert_eq!(callee.proven, callee.path == Some(RelPath::from("src/b.rs")));
        assert_eq!(callee.resolution, if callee.proven { "imported" } else { "name_only" });

        let imports: Vec<_> = impact
            .dependencies
            .iter()
            .map(|hit| (hit.path.to_string(), hit.depth, hit.in_cycle))
            .collect();
        assert_eq!(imports, [("src/b.rs".to_string(), 1, true)]);
        assert_eq!(impact.targets_in_cycles, [RelPath::from("src/a.rs")]);

        let shallow = ws
            .code_impact(ImpactParams {
                symbol: Some("ay".to_string()),
                ..ImpactParams::default()
            })
            .expect("impact");
        assert!(shallow.callers.iter().all(|caller| caller.depth == 1));
        assert_eq!(
            shallow.callers_truncated_reason,
            sea_proven.then_some("depth".to_string()),
            "depth 1 stops short of the proven caller `sea`'s callers"
        );
    }

    fn workspace_with_files(extra: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        rust_crate(dir.path());
        for (path, body) in extra {
            write(dir.path(), path, body);
        }
        let ws = scanned_workspace(dir.path(), false);
        (dir, ws)
    }

    fn symbol_impact(ws: &Workspace, name: &str) -> ImpactResponse {
        ws.code_impact(ImpactParams {
            symbol: Some(name.to_string()),
            ..ImpactParams::default()
        })
        .expect("impact")
    }

    /// One Rust file with no imports: a healthy index whose answers must keep exactly the shape
    /// they had before the degraded summary existed. The literal is the pre-change JSON.
    #[test]
    fn a_healthy_index_answers_byte_for_byte_as_before() {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "basemind.toml", "");
        write(
            dir.path(),
            "Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
        );
        write(dir.path(), "src/lib.rs", "pub fn a() {}\n");
        let ws = scanned_workspace(dir.path(), false);
        let response = ws
            .code_impact(ImpactParams {
                path: Some(RelPath::from("src/lib.rs")),
                ..ImpactParams::default()
            })
            .expect("impact");

        assert_eq!(
            serde_json::to_string(&response.coverage).expect("coverage json"),
            r#"{"files":0,"edges":0,"languages":[{"language":"rust","files":1,"importers":0,"edges":0,"external":0,"unresolved":0}],"no_imports":["rust"],"skipped_files":1}"#
        );
        let mut actual = serde_json::to_value(&response).expect("json");
        actual["elapsed_us"] = 0.into();
        assert_eq!(
            actual,
            serde_json::json!({
                "target": "file",
                "targets": ["src/lib.rs"],
                "not_in_graph": ["src/lib.rs"],
                "depth": 1,
                "affected_files": 0,
                "affected": [],
                "impacted_files": 0,
                "buckets": {"prod": 0, "config": 0, "test": 0, "external": 0},
                "order": [{"path": "src/lib.rs", "depth": 0, "bucket": "prod"}],
                "coverage": {
                    "files": 0,
                    "edges": 0,
                    "languages": [{
                        "language": "rust",
                        "files": 1,
                        "importers": 0,
                        "edges": 0,
                        "external": 0,
                        "unresolved": 0
                    }],
                    "no_imports": ["rust"],
                    "skipped_files": 1
                },
                "elapsed_us": 0
            })
        );
    }

    /// A file over the stack-graph node cap: its references are name-only, and the shared coverage,
    /// the status and the reference answers say why instead of leaving "nothing depends on it" to
    /// be read as proven.
    #[cfg(feature = "code-intel-stack")]
    #[test]
    fn an_over_cap_file_reports_node_cap_in_the_coverage_the_status_and_code_refs() {
        use crate::engine::types::index::IndexStatusParams;
        use crate::engine::types::refs::{CodeRefsParams, CodeRefsResult};

        let body = crate::intel::degraded::over_cap_python();
        let (_dir, ws) = workspace_with_files(&[("big.py", body.as_str())]);
        let response = ws
            .code_impact(ImpactParams {
                path: Some(RelPath::from("big.py")),
                ..ImpactParams::default()
            })
            .expect("impact");
        let degraded = response.coverage.resolution_degraded.expect("node_cap reported");
        assert_eq!(degraded.by_reason.get("node_cap"), Some(&1));
        assert_eq!(degraded.examples[0].path, RelPath::from("big.py"));

        let status = ws.index_status(IndexStatusParams::default()).expect("status");
        let degraded = status
            .resolution_degraded
            .clone()
            .expect("status reports the same summary");
        assert_eq!(degraded.by_reason.get("node_cap"), Some(&1));
        assert_eq!(degraded.examples[0].path, RelPath::from("big.py"));
        let status_json = serde_json::to_value(&status).expect("status json");
        assert_eq!(
            status_json["resolution_degraded"]["by_reason"]["node_cap"], 1,
            "{status_json}"
        );

        let refs = |relation: Option<&str>, name: &str, path: Option<&str>| {
            ws.code_refs(CodeRefsParams {
                name: Some(name.to_string()),
                relation: relation.map(str::to_string),
                path: path.map(RelPath::from),
                line: None,
                column: None,
                depth: None,
                match_mode: None,
                limit: None,
                cursor: None,
                max_tokens: None,
                resolution: None,
                changed: None,
                encoding: Default::default(),
            })
            .expect("code_refs")
        };
        let implementation_note = match refs(Some("implementations"), "Trait", None) {
            CodeRefsResult::Implementations(answer) => answer.resolution_note.expect("implementations say why"),
            other => panic!("expected implementations, got {other:?}"),
        };
        assert!(
            implementation_note.contains("node_cap") && implementation_note.contains("big.py"),
            "{implementation_note}"
        );
        let caller_note = match refs(Some("callers"), "big", Some("big.py")) {
            CodeRefsResult::Callers(answer) => answer.resolution_note.expect("callers say why"),
            other => panic!("expected callers, got {other:?}"),
        };
        assert!(caller_note.contains("node_cap"), "{caller_note}");
    }

    /// A repository with no degraded file answers exactly as before: no summary appears on the
    /// status, and `code_refs` keeps the note (or its absence) it always had.
    #[test]
    fn a_healthy_index_answers_code_refs_and_the_status_as_before() {
        use crate::engine::types::refs::{CodeRefsParams, CodeRefsResult};

        let (_dir, ws) = workspace_with_files(&[]);
        let status = ws
            .index_status(crate::engine::types::index::IndexStatusParams::default())
            .expect("status");
        let status_json = serde_json::to_value(&status).expect("status json");
        assert!(
            status_json.get("resolution_degraded").is_none(),
            "absent, not null: {status_json}"
        );

        let callers = match ws
            .code_refs(CodeRefsParams {
                name: Some("bee".to_string()),
                relation: None,
                path: Some(RelPath::from("src/b.rs")),
                line: None,
                column: None,
                depth: None,
                match_mode: None,
                limit: None,
                cursor: None,
                max_tokens: None,
                resolution: None,
                changed: None,
                encoding: Default::default(),
            })
            .expect("callers")
        {
            CodeRefsResult::Callers(answer) => answer,
            other => panic!("expected callers, got {other:?}"),
        };
        assert_eq!(callers.resolution_note.as_deref(), Some("unsupported for rust"));

        let implementations = match ws
            .code_refs(CodeRefsParams {
                name: Some("Trait".to_string()),
                relation: Some("implementations".to_string()),
                path: None,
                line: None,
                column: None,
                depth: None,
                match_mode: None,
                limit: None,
                cursor: None,
                max_tokens: None,
                resolution: None,
                changed: None,
                encoding: Default::default(),
            })
            .expect("implementations")
        {
            CodeRefsResult::Implementations(answer) => answer,
            other => panic!("expected implementations, got {other:?}"),
        };
        let implementations_json = serde_json::to_value(&implementations).expect("json");
        assert!(
            implementations_json.get("resolution_note").is_none(),
            "absent, not null: {implementations_json}"
        );
    }

    #[test]
    fn depth_is_reported_only_when_a_boundary_definition_has_callers() {
        let (_dir, ws) = workspace_for_answers();
        // `dee` calls `sea` and nothing calls `dee`: depth 1 already lists every caller.
        let complete = symbol_impact(&ws, "sea");
        assert_eq!(complete.callers_truncated_reason, None, "{:?}", complete.callers);
    }

    #[test]
    fn an_unbound_call_to_the_definitions_own_name_is_self_recursion_and_listed_nowhere() {
        let (_dir, ws) = workspace_with_files(&[
            ("src/e.rs", "pub fn bee() {\n    crate::b::bee();\n    bee();\n}\n"),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod e;\n"),
        ]);
        let callees =
            crate::engine::ops::explain::callees_of(&ws, &RelPath::from("src/e.rs"), "bee", 1).expect("callees");
        let listed: Vec<_> = callees
            .iter()
            .map(|callee| (callee.name.as_str(), callee.definition.clone()))
            .collect();
        // The facts do not bind a path-qualified call here, so the name decides: no callee.
        assert!(listed.is_empty(), "{listed:?}");
    }

    #[test]
    fn callees_of_two_definitions_on_one_line_follow_the_name_asked() {
        let (_dir, ws) = workspace_with_files(&[
            ("src/f.rs", "pub fn one() { alpha(); } pub fn two() { omega(); }\n"),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod f;\n"),
        ]);
        let names = |name: &str| -> Vec<String> {
            crate::engine::ops::explain::callees_of(&ws, &RelPath::from("src/f.rs"), name, 1)
                .expect("callees")
                .into_iter()
                .map(|callee| callee.name)
                .collect()
        };
        assert_eq!(names("one"), ["alpha"]);
        assert_eq!(names("two"), ["omega"]);
    }

    #[test]
    fn a_callee_carries_the_line_of_its_call() {
        let (_dir, ws) = workspace_with_files(&[
            ("src/g.rs", "pub fn one() {\n    alpha();\n}\n"),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod g;\n"),
        ]);
        let callees =
            crate::engine::ops::explain::callees_of(&ws, &RelPath::from("src/g.rs"), "one", 1).expect("callees");
        let listed: Vec<_> = callees
            .iter()
            .map(|callee| (callee.name.as_str(), callee.site_line))
            .collect();
        assert_eq!(listed, [("alpha", 2)]);
    }

    #[test]
    fn two_callables_on_one_line_do_not_settle_the_holder_of_a_call_there() {
        let (_dir, ws) = workspace_with_files(&[
            (
                "src/h.rs",
                "pub fn other() { target(); } pub fn decoy() {}\npub fn solo() {\n    target();\n}\n",
            ),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod h;\n"),
        ]);
        let holder = |line| crate::engine::ops::explain::holding_callable_exact(&ws, &RelPath::from("src/h.rs"), line);
        assert_eq!(holder(1).map(|(_, _, exact)| exact), Some(false));
        assert_eq!(holder(3), Some(("solo".to_string(), 2, true)));
    }

    #[test]
    fn a_definition_that_moved_since_the_scan_lists_no_calls_and_says_so() {
        let (dir, ws) = workspace_for_answers();
        write(
            dir.path(),
            "src/a.rs",
            "use crate::b::bee;\npub fn other() { bee(); }\npub fn ay() { bee(); }\n",
        );
        let impact = symbol_impact(&ws, "ay");
        assert!(impact.calls.is_empty(), "{:?}", impact.calls);
        assert!(
            impact
                .notes
                .iter()
                .any(|note| note.contains("changed since the scan and no longer holds `ay` at line 2")),
            "{:?}",
            impact.notes
        );
    }

    #[test]
    fn callees_of_a_definition_that_left_its_line_says_the_file_changed_and_asks_for_a_rescan() {
        let (dir, ws) = workspace_for_answers();
        write(
            dir.path(),
            "src/a.rs",
            "use crate::b::bee;\n\n\n\n\npub fn ay() { bee(); }\n",
        );
        let reason = crate::engine::ops::explain::callees_of(&ws, &RelPath::from("src/a.rs"), "ay", 2)
            .err()
            .expect("the definition is no longer at line 2");
        assert_eq!(
            reason,
            "`src/a.rs` changed since the scan and no longer holds `ay` at line 2: rescan"
        );
    }

    #[test]
    fn a_file_target_lists_its_imports_and_no_call_level_rows() {
        let (_dir, ws) = workspace_for_answers();
        let impact = ws
            .code_impact(ImpactParams {
                path: Some(RelPath::from("src/c.rs")),
                ..ImpactParams::default()
            })
            .expect("impact");
        let imports: Vec<_> = impact
            .dependencies
            .iter()
            .map(|hit| (hit.path.to_string(), hit.depth))
            .collect();
        assert_eq!(imports, [("src/a.rs".to_string(), 1)]);
        assert!(impact.callers.is_empty() && impact.calls.is_empty());
    }

    #[test]
    fn a_diff_walks_from_the_changed_files() {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        rust_crate(root);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "init"]);
        write(root, "src/c.rs", "use crate::a::ay;\npub fn sea() { ay(); ay(); }\n");
        let ws = scanned_workspace(root, true);

        let changed = ws
            .code_impact(ImpactParams {
                diff: Some(String::new()),
                ..ImpactParams::default()
            })
            .expect("impact");
        assert_eq!((changed.target.as_str(), changed.scope_files), ("diff", Some(1)));
        assert_eq!(changed.targets, [RelPath::from("src/c.rs")]);
        assert_eq!(affected(&changed), [("src/d.rs".to_string(), 1)]);

        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "second"]);
        let nothing = ws
            .code_impact(ImpactParams {
                diff: Some("HEAD".to_string()),
                ..ImpactParams::default()
            })
            .expect("impact");
        assert_eq!(nothing.scope_files, Some(0));
        assert!(nothing.affected.is_empty());
        let range = ws
            .code_impact(ImpactParams {
                diff: Some("HEAD~1..HEAD".to_string()),
                ..ImpactParams::default()
            })
            .expect("impact");
        assert_eq!(range.targets, [RelPath::from("src/c.rs")]);
    }

    #[test]
    fn a_malformed_request_is_refused() {
        let (_dir, ws) = workspace_for_answers();
        let refused = |p: ImpactParams| match ws.code_impact(p) {
            Err(EngineError::InvalidArgument(message)) => message,
            other => panic!("refused, got {other:?}"),
        };
        assert!(refused(ImpactParams::default()).contains("exactly one target"));
        let both = refused(ImpactParams {
            path: Some(RelPath::from("src/c.rs")),
            symbol: Some("sea".to_string()),
            ..ImpactParams::default()
        });
        assert!(both.contains("exactly one target"), "{both}");
        let deep = refused(ImpactParams {
            path: Some(RelPath::from("src/c.rs")),
            depth: Some(6),
            ..ImpactParams::default()
        });
        assert!(deep.contains("1 to 5"), "{deep}");
        let unknown = refused(ImpactParams {
            symbol: Some("no_such_thing".to_string()),
            ..ImpactParams::default()
        });
        assert!(unknown.contains("no definition named `no_such_thing`"), "{unknown}");
        let missing = refused(ImpactParams {
            path: Some(RelPath::from("src/nope.rs")),
            ..ImpactParams::default()
        });
        assert!(missing.contains("src/nope.rs"), "{missing}");
        let expanded = refused(ImpactParams {
            diff: Some("HEAD+importers".to_string()),
            ..ImpactParams::default()
        });
        assert!(expanded.contains("+importers"), "{expanded}");
        match ws.code_impact(ImpactParams {
            diff: Some(String::new()),
            ..ImpactParams::default()
        }) {
            Err(EngineError::Unavailable(message)) => assert!(message.contains("git"), "{message}"),
            other => panic!("no repository, got {other:?}"),
        }
    }

    /// Two `render` definitions in different files, each called from its own file. Their parameter
    /// types differ so their `symbol_id`s do: an id names the definition's identity, not its file.
    fn two_renders() -> (tempfile::TempDir, Workspace) {
        // The two definitions differ in their parameter list so their `symbol_id`s differ: an id is
        // content-independent, and two identical definitions would share one.
        workspace_with_files(&[
            ("src/e.rs", "pub fn render() {}\npub fn use_e() { render(); }\n"),
            (
                "src/f.rs",
                "pub fn render(value: u32) { let _ = value; }\npub fn use_f() { render(); }\n",
            ),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod e;\nmod f;\n"),
        ])
    }

    fn pinned(ws: &Workspace, path: &str, line: Option<u32>) -> ImpactResponse {
        ws.code_impact(ImpactParams {
            symbol: Some("render".to_string()),
            symbol_path: Some(RelPath::from(path)),
            symbol_line: line,
            ..ImpactParams::default()
        })
        .expect("impact")
    }

    #[test]
    fn a_pinned_symbol_targets_only_the_definition_in_its_file() {
        let (_dir, ws) = two_renders();
        let both = symbol_impact(&ws, "render");
        assert_eq!(both.definitions.len(), 2, "{:?}", both.definitions);
        let one = pinned(&ws, "src/f.rs", None);
        assert_eq!(one.targets, [RelPath::from("src/f.rs")]);
        // Rust has no resolution engine, so no site is proven to bind to the pinned definition: both
        // files' calls are listed by name only, and none is followed.
        let files: Vec<_> = one.callers.iter().map(|caller| caller.path.to_string()).collect();
        assert_eq!(files, ["src/e.rs", "src/f.rs"], "{:?}", one.callers);
        assert!(one.callers.iter().all(|caller| !caller.proven), "{:?}", one.callers);
    }

    #[test]
    fn a_pin_naming_no_definition_is_refused_with_its_place() {
        let (_dir, ws) = two_renders();
        let refused = |path: &str, line: Option<u32>| match ws.code_impact(ImpactParams {
            symbol: Some("render".to_string()),
            symbol_path: Some(RelPath::from(path)),
            symbol_line: line,
            ..ImpactParams::default()
        }) {
            Err(EngineError::InvalidArgument(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(refused("src/a.rs", None).contains("src/a.rs"));
        assert!(refused("src/e.rs", Some(40)).contains("src/e.rs:40"));
        assert_eq!(pinned(&ws, "src/e.rs", Some(1)).definitions.len(), 1);
    }

    #[test]
    fn a_pin_without_a_symbol_or_a_line_without_a_path_is_refused() {
        let (_dir, ws) = two_renders();
        let refused = |p: ImpactParams| match ws.code_impact(p) {
            Err(EngineError::InvalidArgument(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        let no_symbol = refused(ImpactParams {
            path: Some(RelPath::from("src/e.rs")),
            symbol_path: Some(RelPath::from("src/e.rs")),
            ..ImpactParams::default()
        });
        assert!(no_symbol.contains("symbol_path"), "{no_symbol}");
        let no_path = refused(ImpactParams {
            symbol: Some("render".to_string()),
            symbol_line: Some(1),
            ..ImpactParams::default()
        });
        assert!(no_path.contains("symbol_line"), "{no_path}");
    }

    #[test]
    fn a_caller_names_its_holder_with_file_line_and_kind() {
        let (_dir, ws) = two_renders();
        let impact = pinned(&ws, "src/e.rs", None);
        let holders: Vec<_> = impact
            .callers
            .iter()
            .filter_map(|caller| caller.holder.as_ref())
            .map(|holder| {
                (
                    holder.path.to_string(),
                    holder.name.clone(),
                    holder.line,
                    holder.kind.clone(),
                )
            })
            .collect();
        assert_eq!(
            holders,
            [
                ("src/e.rs".to_string(), "use_e".to_string(), 2, "function".to_string()),
                ("src/f.rs".to_string(), "use_f".to_string(), 2, "function".to_string()),
            ],
            "every name-only site names its holder"
        );
    }

    #[test]
    fn two_holders_of_one_name_in_one_file_are_distinct_rows() {
        let (_dir, ws) = workspace_with_files(&[
            (
                "src/g.rs",
                "pub fn target() {}\nmod one {\n    pub fn run() { super::target(); }\n}\nmod two {\n    pub fn run() { super::target(); }\n}\n",
            ),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod g;\n"),
        ]);
        let impact = symbol_impact(&ws, "target");
        let holders: Vec<_> = impact
            .callers
            .iter()
            .filter_map(|caller| caller.holder.as_ref())
            .map(|holder| (holder.name.as_str(), holder.line))
            .collect();
        assert_eq!(holders, [("run", 3), ("run", 6)], "{:?}", impact.callers);
    }

    fn id_of(ws: &Workspace, path: &str, line: u32) -> String {
        let store = ws.store_read();
        let cache = ws.cache.load_full();
        let (_, l1) = crate::engine::freshness::indexed_outline(&store, &cache, &RelPath::from(path)).expect("outline");
        let ids = crate::extract::symbol_id::symbol_ids(&l1.language, &l1.symbols);
        l1.symbols
            .iter()
            .zip(ids)
            .find(|(symbol, _)| symbol.start_row + 1 == line && symbol.name == "render")
            .map(|(_, id)| id)
            .expect("render id")
    }

    #[test]
    fn a_symbol_id_resolution_is_cached_until_the_index_changes() {
        let (_dir, ws) = two_renders();
        let id = id_of(&ws, "src/f.rs", 1);
        assert_eq!(ws.symbol_ids.builds(), 0, "nothing is built before an id is used");
        resolve_symbol_id(&ws, "code impact", &id).expect("first resolution");
        resolve_symbol_id(&ws, "code impact", &id).expect("second resolution");
        assert_eq!(
            ws.symbol_ids.builds(),
            1,
            "a second resolution reuses the generation's map"
        );
        ws.note_index_changed();
        resolve_symbol_id(&ws, "code impact", &id).expect("third resolution");
        assert_eq!(ws.symbol_ids.builds(), 2, "an index change invalidates the cached map");
    }

    #[test]
    fn a_symbol_id_pins_the_same_definition_as_its_path_and_line() {
        let (_dir, ws) = two_renders();
        let by_id = ws
            .code_impact(ImpactParams {
                symbol: Some(id_of(&ws, "src/f.rs", 1)),
                ..ImpactParams::default()
            })
            .expect("impact by id");
        let by_place = pinned(&ws, "src/f.rs", Some(1));
        assert_eq!(by_id.definitions, by_place.definitions);
        assert_eq!(by_id.callers, by_place.callers);
    }

    #[test]
    fn code_refs_pins_a_definition_by_symbol_id_and_names_it_in_the_answer() {
        use crate::engine::types::refs::{CodeRefsParams, CodeRefsResult};
        let (_dir, ws) = two_renders();
        let refs = |name: String, path: Option<&str>, line: Option<u32>| {
            let params = CodeRefsParams {
                name: Some(name),
                relation: None,
                path: path.map(RelPath::from),
                line,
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
            match ws.code_refs(params) {
                Ok(CodeRefsResult::Callers(callers)) => callers,
                other => panic!("expected callers, got {other:?}"),
            }
        };
        let id = id_of(&ws, "src/f.rs", 1);
        let by_id = refs(id.clone(), None, None);
        let by_place = refs("render".to_string(), Some("src/f.rs"), Some(1));
        assert_eq!(by_id.definition.path, by_place.definition.path);
        assert_eq!(by_id.definition.line, by_place.definition.line);
        assert_eq!(by_id.total, by_place.total);
        assert_eq!(by_id.definition.symbol_id, id);
    }

    #[test]
    fn an_unknown_symbol_id_or_one_beside_a_pin_is_refused() {
        let (_dir, ws) = two_renders();
        let refused = |p: ImpactParams| match ws.code_impact(p) {
            Err(EngineError::InvalidArgument(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        let unknown = refused(ImpactParams {
            symbol: Some("0".repeat(32)),
            ..ImpactParams::default()
        });
        assert!(unknown.contains("symbol_id"), "{unknown}");
        let pinned_twice = refused(ImpactParams {
            symbol: Some(id_of(&ws, "src/e.rs", 1)),
            symbol_path: Some(RelPath::from("src/e.rs")),
            ..ImpactParams::default()
        });
        assert!(pinned_twice.contains("symbol_path"), "{pinned_twice}");
    }

    #[test]
    fn holders_of_two_same_named_definitions_carry_different_symbol_ids() {
        let (_dir, ws) = workspace_with_files(&[
            (
                "src/g.rs",
                "pub fn target() {}\nmod one {\n    pub fn run() { super::target(); }\n}\nmod two {\n    pub fn run() { super::target(); }\n}\n",
            ),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod g;\n"),
        ]);
        let impact = symbol_impact(&ws, "target");
        let ids: Vec<_> = impact
            .callers
            .iter()
            .filter_map(|caller| caller.holder.as_ref())
            .map(|holder| holder.symbol_id.clone())
            .collect();
        assert_eq!(ids.len(), 2, "{:?}", impact.callers);
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().all(|id| is_symbol_id(id)), "{ids:?}");
    }

    #[test]
    fn a_symbol_id_shared_by_two_identical_definitions_is_refused_with_each_place() {
        let (_dir, ws) = workspace_with_files(&[
            ("src/e.rs", "pub fn render() {}\npub fn use_e() { render(); }\n"),
            ("src/f.rs", "pub fn render() {}\npub fn use_f() { render(); }\n"),
            ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\nmod e;\nmod f;\n"),
        ]);
        let id = id_of(&ws, "src/e.rs", 1);
        assert_eq!(
            id,
            id_of(&ws, "src/f.rs", 1),
            "identical definitions share one identity"
        );
        let refused = match ws.code_impact(ImpactParams {
            symbol: Some(id),
            ..ImpactParams::default()
        }) {
            Err(EngineError::InvalidArgument(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(refused.contains("names 2 definitions"), "{refused}");
        assert!(
            refused.contains("src/e.rs:1") && refused.contains("src/f.rs:1"),
            "{refused}"
        );
        // The name with a pin still resolves the one definition, which is the way out.
        assert_eq!(pinned(&ws, "src/e.rs", Some(1)).definitions.len(), 1);
    }

    #[test]
    fn a_name_within_the_definition_cap_is_not_flagged_truncated() {
        let (_dir, ws) = two_renders();
        assert!(!symbol_impact(&ws, "render").targets_truncated);
    }
}
