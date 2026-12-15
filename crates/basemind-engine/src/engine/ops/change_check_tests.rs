//! `code safe-delete` and `code rename-plan`: the sorting of call sites and the verdict over
//! synthetic inputs, and both commands through a scanned Rust crate.

use super::*;
use crate::engine::types::LifecycleNotice;
use crate::engine::types::graph::{GraphCoverage, ImpactBuckets};
use crate::path::RelPath;

fn roles() -> crate::config::PathRoles {
    crate::config::PathRoles::from_scan(&crate::config::ConfigV1::with_defaults().scan)
}

fn caller(path: &str, line: u32, resolution: &'static str, depth: u8) -> ImpactCaller {
    ImpactCaller {
        path: RelPath::from(path),
        line,
        depth,
        symbol: None,
        holder: None,
        calls: "f".to_string(),
        resolution: (resolution).to_string(),
        proven: matches!(resolution, "same_file" | "imported"),
    }
}

fn response(callers: Vec<ImpactCaller>) -> ImpactResponse {
    ImpactResponse {
        target: ("symbol").to_string(),
        targets: vec![RelPath::from("src/f.rs")],
        definitions: vec![ImpactDefinition {
            path: RelPath::from("src/f.rs"),
            kind: ("function").to_string(),
            line: 4,
        }],
        targets_truncated: false,
        scope_files: None,
        targets_in_cycles: Vec::new(),
        not_in_graph: Vec::new(),
        depth: 1,
        affected_files: 0,
        affected: Vec::new(),
        truncated: false,
        truncated_reason: None,
        callers,
        callers_truncated_reason: None,
        dependencies: Vec::new(),
        dependencies_truncated_reason: None,
        calls: Vec::new(),
        impacted_files: 0,
        buckets: ImpactBuckets::default(),
        order: Vec::new(),
        changes: None,
        coverage: GraphCoverage::default(),
        notes: Vec::new(),
        notice: None,
        elapsed_us: 0,
    }
}

fn delete_of(response: ImpactResponse) -> SafeDeleteResponse {
    delete_answer("f".to_string(), response, &roles(), 0)
}

#[test]
fn a_symbol_nothing_calls_is_safe_to_delete() {
    let answer = delete_of(response(Vec::new()));
    assert_eq!(answer.verdict, DeleteVerdict::Safe);
    assert_eq!(answer.definitions.len(), 1);
}

#[test]
fn proven_callers_are_sorted_by_where_they_live_and_make_the_delete_unsafe() {
    let answer = delete_of(response(vec![
        caller("src/a.rs", 3, "imported", 1),
        caller("tests/a_test.rs", 9, "same_file", 1),
        caller("vendor/lib.rs", 5, "imported", 1),
    ]));
    assert_eq!(answer.verdict, DeleteVerdict::Unsafe);
    assert_eq!(
        answer
            .callers
            .iter()
            .map(|row| (row.path.to_string(), row.line))
            .collect::<Vec<_>>(),
        [("src/a.rs".to_string(), 3)]
    );
    assert_eq!(answer.test_callers[0].path, RelPath::from("tests/a_test.rs"));
    assert_eq!(answer.other_root_callers[0].path, RelPath::from("vendor/lib.rs"));
    assert!(answer.unverified.is_empty());
}

#[test]
fn a_name_only_site_is_unverified_and_never_breakage() {
    let answer = delete_of(response(vec![caller("src/a.rs", 3, "name_only", 1)]));
    assert_eq!(answer.verdict, DeleteVerdict::Unverified);
    assert!(answer.callers.is_empty());
    assert_eq!(answer.unverified.len(), 1);
}

#[test]
fn deeper_callers_do_not_count_against_a_delete() {
    let answer = delete_of(response(vec![caller("src/a.rs", 3, "imported", 2)]));
    assert_eq!(answer.verdict, DeleteVerdict::Safe);
}

#[test]
fn a_cut_list_a_notice_or_a_pending_resolve_pass_is_never_safe() {
    let mut cut = response(Vec::new());
    cut.callers_truncated_reason = Some(("limit").to_string());
    let cut = delete_of(cut);
    assert_eq!(
        (cut.verdict, cut.truncated_reason),
        (DeleteVerdict::Unverified, Some("limit".to_string()))
    );

    let mut stale = response(Vec::new());
    stale.notice = Some(LifecycleNotice::empty_index());
    assert_eq!(delete_of(stale).verdict, DeleteVerdict::Unverified);

    let mut pending = response(Vec::new());
    pending.notes.push(PROBES_INCOMPLETE.to_string());
    assert_eq!(delete_of(pending).verdict, DeleteVerdict::Unverified);

    let mut deeper = response(Vec::new());
    deeper.callers_truncated_reason = Some(("depth").to_string());
    assert_eq!(delete_of(deeper).verdict, DeleteVerdict::Safe);
}

#[test]
fn the_edit_list_holds_definitions_and_proven_calls_by_path_and_line() {
    let response = response(vec![
        caller("src/z.rs", 1, "imported", 1),
        caller("src/f.rs", 9, "same_file", 1),
        caller("src/a.rs", 2, "name_only", 1),
    ]);
    let sites = sort_sites(&response.callers, &roles());
    let edits: Vec<_> = edits_of(&response, &sites)
        .into_iter()
        .map(|edit| (edit.path.to_string(), edit.line, edit.role))
        .collect();
    assert_eq!(
        edits,
        [
            ("src/f.rs".to_string(), 4, EditRole::Definition),
            ("src/f.rs".to_string(), 9, EditRole::Call),
            ("src/z.rs".to_string(), 1, EditRole::Call),
        ]
    );
    assert_eq!(sites.unverified.len(), 1);
}

#[test]
fn a_call_found_through_an_import_leaves_an_unlisted_import_declaration() {
    let response = response(vec![caller("src/z.rs", 1, "imported", 1)]);
    let edits = edits_of(&response, &sort_sites(&response.callers, &roles()));
    assert!(reaches_through_imports(&edits));

    let response = self::response(vec![caller("src/f.rs", 9, "same_file", 1)]);
    let edits = edits_of(&response, &sort_sites(&response.callers, &roles()));
    assert!(!reaches_through_imports(&edits));
}

#[test]
fn only_symbol_names_are_accepted_as_a_new_name() {
    for name in ["bee", "_x", "$el", "Name2"] {
        assert!(is_name(name), "{name}");
    }
    for name in ["", "a b", "a-b", "a.b", "a(b)"] {
        assert!(!is_name(name), "{name}");
    }
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod scanned {
    use super::*;

    fn workspace() -> (tempfile::TempDir, Workspace) {
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        crate::engine::ops::graph_report::tests::rust_crate(dir.path());
        let ws = crate::engine::ops::graph_report::tests::scanned_workspace(dir.path(), false);
        (dir, ws)
    }

    fn lines(rows: &[ChangeSite]) -> Vec<(String, u32)> {
        rows.iter().map(|row| (row.path.to_string(), row.line)).collect()
    }

    #[test]
    fn deleting_a_called_function_names_every_direct_caller_and_is_never_safe() {
        let (_dir, ws) = workspace();
        let answer = ws
            .code_safe_delete(SafeDeleteParams {
                symbol: "ay".to_string(),
            })
            .expect("safe-delete");
        assert_ne!(answer.verdict, DeleteVerdict::Safe);
        let mut sites = lines(&answer.callers);
        sites.extend(lines(&answer.unverified));
        sites.sort();
        assert_eq!(sites, [("src/b.rs".to_string(), 3), ("src/c.rs".to_string(), 2)]);
    }

    #[test]
    fn renaming_lists_the_definition_and_each_call_and_applies_nothing() {
        let (dir, ws) = workspace();
        let before = std::fs::read_to_string(dir.path().join("src/a.rs")).unwrap();
        let plan = ws
            .code_rename_plan(RenamePlanParams {
                symbol: "ay".to_string(),
                new_name: "ay2".to_string(),
            })
            .expect("rename plan");
        assert!(
            plan.edits.iter().any(|edit| edit.role == EditRole::Definition
                && edit.path == RelPath::from("src/a.rs")
                && edit.line == 2)
        );
        assert!(plan.collisions.is_empty());
        assert_eq!(std::fs::read_to_string(dir.path().join("src/a.rs")).unwrap(), before);
    }

    #[test]
    fn a_rename_onto_an_existing_name_in_a_touched_file_is_a_collision() {
        let (_dir, ws) = workspace();
        let plan = ws
            .code_rename_plan(RenamePlanParams {
                symbol: "bee".to_string(),
                new_name: "_x".to_string(),
            })
            .expect("rename plan");
        assert_eq!(plan.collisions.len(), 1);
        assert_eq!(plan.collisions[0].path, RelPath::from("src/b.rs"));
    }

    #[test]
    fn a_rename_leaves_an_unproven_caller_file_unverified_and_the_plan_incomplete() {
        let (_dir, ws) = workspace();
        let plan = ws
            .code_rename_plan(RenamePlanParams {
                symbol: "ay".to_string(),
                new_name: "bee".to_string(),
            })
            .expect("rename plan");
        #[cfg(not(feature = "code-intel-stack"))]
        {
            // Without the stack, Rust call sites carry no resolution facts, so the call in `src/b.rs`
            // is only a name match: it is not an edit, its file is not touched, and the plan says it
            // is not the whole truth.
            assert!(plan.edits.iter().all(|edit| edit.path != RelPath::from("src/b.rs")));
            assert!(
                plan.unverified
                    .iter()
                    .any(|site| site.path == RelPath::from("src/b.rs"))
            );
            assert!(!plan.complete);
            assert!(plan.collisions.is_empty());
        }
        #[cfg(feature = "code-intel-stack")]
        {
            // With the stack, the import binds the call in `src/b.rs`: it is a proven edit, nothing is
            // unverified, the `bee` defined there collides, and the plan is still incomplete because
            // the `use` declaration reached through the import is not an edit.
            assert!(plan.edits.iter().any(|edit| edit.role == EditRole::Call
                && edit.path == RelPath::from("src/b.rs")
                && edit.resolution == "imported"));
            assert!(plan.unverified.is_empty(), "{:?}", plan.unverified);
            assert!(!plan.complete);
            assert_eq!(plan.collisions.len(), 1);
            assert_eq!(plan.collisions[0].path, RelPath::from("src/b.rs"));
        }
    }

    #[test]
    fn a_new_name_nothing_defines_has_no_collision_and_the_plan_is_answered() {
        let (_dir, ws) = workspace();
        let plan = ws
            .code_rename_plan(RenamePlanParams {
                symbol: "ay".to_string(),
                new_name: "fresh_name".to_string(),
            })
            .expect("rename plan");
        assert!(plan.collisions.is_empty());
    }

    #[test]
    fn bad_requests_are_refused() {
        let (_dir, ws) = workspace();
        for (symbol, new_name) in [("ay", "a b"), ("ay", "ay"), ("ay", "")] {
            let refused = ws.code_rename_plan(RenamePlanParams {
                symbol: symbol.to_string(),
                new_name: new_name.to_string(),
            });
            assert!(refused.is_err(), "{symbol} -> {new_name:?}");
        }
        assert!(
            ws.code_safe_delete(SafeDeleteParams {
                symbol: "no_such_thing".to_string()
            })
            .is_err()
        );
    }
}
