//! `code context` end to end over a scanned Rust crate: the fidelity tiers, the truncation fields,
//! `estimate`, `if_none_match` and the lifecycle notice, through `Workspace::task_context`.

use crate::engine::types::task_context::{Fidelity, Role, TaskContextParams, TaskContextResponse};
use crate::engine::workspace::Workspace;
use crate::path::RelPath;

use super::graph_report::tests::{rust_crate, scanned_workspace};

/// A workspace over the shared fixture crate, where `ay` (src/a.rs, line 2) calls `bee` and is
/// called by `_x` (src/b.rs) and `sea` (src/c.rs).
fn workspace() -> (tempfile::TempDir, Workspace) {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    rust_crate(dir.path());
    let ws = scanned_workspace(dir.path(), false);
    (dir, ws)
}

fn around_ay() -> TaskContextParams {
    TaskContextParams {
        symbol: Some("ay".to_string()),
        ..TaskContextParams::default()
    }
}

fn pack(ws: &Workspace, params: TaskContextParams) -> TaskContextResponse {
    ws.task_context(params).expect("code context")
}

#[test]
fn the_seed_is_read_in_full_and_everything_it_brings_in_is_graded_lower() {
    let (_dir, ws) = workspace();
    let answer = pack(&ws, around_ay());
    let seed = &answer.items[0];
    assert_eq!(seed.role, Role::Seed);
    assert_eq!(
        (seed.path.clone(), seed.symbol.as_str(), seed.line),
        (RelPath::from("src/a.rs"), "ay", 2)
    );
    assert_eq!(seed.fidelity, Fidelity::Body);
    assert!(
        seed.text.as_deref().is_some_and(|text| text.contains("bee()")),
        "{:?}",
        seed.text
    );

    let callers: Vec<_> = answer.items.iter().filter(|item| item.role == Role::Caller).collect();
    assert!(!callers.is_empty(), "no caller in {:?}", answer.items);
    for caller in &callers {
        assert!(matches!(caller.symbol.as_str(), "_x" | "sea"), "{}", caller.symbol);
        assert!(caller.fidelity < Fidelity::Body);
        assert!(caller.resolution.is_some());
    }
    assert!(answer.items.iter().skip(1).all(|item| item.role != Role::Seed));
    assert!(answer.coverage.contains("seed"), "{}", answer.coverage);
}

#[test]
fn a_roomy_budget_cuts_nothing_and_a_tiny_one_says_what_it_cut() {
    let (_dir, ws) = workspace();
    let roomy = pack(&ws, around_ay());
    assert!(
        (roomy.omitted, roomy.truncated, roomy.budgeted) == (0, false, false),
        "{roomy:?}"
    );
    assert_eq!(roomy.truncated_reason, None);

    let tiny = pack(
        &ws,
        TaskContextParams {
            token_budget: Some(1),
            ..around_ay()
        },
    );
    assert_eq!(tiny.token_budget, 1);
    assert!(tiny.budgeted);
    assert_eq!(tiny.truncated, tiny.omitted > 0);
    assert_eq!(
        tiny.truncated_reason.as_deref(),
        tiny.truncated.then_some("token_budget")
    );
    assert_eq!(
        tiny.items.len() + tiny.omitted,
        roomy.items.len() + roomy.omitted,
        "the budget changes what is kept, never what is considered"
    );
    assert!(tiny.tokens < roomy.tokens);
}

#[test]
fn an_estimate_sizes_the_pack_and_reads_nothing() {
    let (_dir, ws) = workspace();
    let answer = pack(
        &ws,
        TaskContextParams {
            estimate: true,
            ..around_ay()
        },
    );
    assert!(answer.estimate);
    assert_eq!(answer.etag, None);
    assert!(answer.tokens > 0);
    assert!(answer.items.iter().all(|item| item.text.is_none()));
    assert!(
        answer.notes.iter().any(|note| note.starts_with("estimate:")),
        "{:?}",
        answer.notes
    );

    let refused = ws.task_context(TaskContextParams {
        estimate: true,
        if_none_match: Some("0000000000000000".to_string()),
        ..around_ay()
    });
    assert!(refused.is_err());
}

#[test]
fn a_settled_index_gives_an_etag_that_makes_the_next_call_unchanged() {
    let (_dir, ws) = workspace();
    let first = pack(&ws, around_ay());
    // The contract: a pack is tagged exactly while no lifecycle notice is raised.
    assert_eq!(first.etag.is_some(), first.notice.is_none(), "{:?}", first.notice);
    let Some(etag) = first.etag.clone() else {
        return;
    };
    let again = pack(
        &ws,
        TaskContextParams {
            if_none_match: Some(etag.clone()),
            ..around_ay()
        },
    );
    assert!(again.unchanged);
    assert!(again.items.is_empty());
    assert_eq!(again.etag.as_deref(), Some(etag.as_str()));

    let other = pack(
        &ws,
        TaskContextParams {
            if_none_match: Some("not-the-etag".to_string()),
            ..around_ay()
        },
    );
    assert!(!other.unchanged);
    assert_eq!(other.items.len(), first.items.len());
}

#[test]
fn a_symbol_nothing_defines_gives_an_empty_pack_not_an_error() {
    let (_dir, ws) = workspace();
    let answer = pack(
        &ws,
        TaskContextParams {
            symbol: Some("no_such_definition".to_string()),
            ..TaskContextParams::default()
        },
    );
    assert!(answer.items.is_empty());
    assert_eq!(answer.tokens, 0);
}
