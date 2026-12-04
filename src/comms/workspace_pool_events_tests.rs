//! The pool reports a workspace it drops from RAM to the engine's events sink. Included from
//! `workspace_pool_tests.rs`, whose fixtures `super` resolves to.

use super::*;
use crate::events::EngineEvent;
use crate::mcp::admission::events_tests::{install_recorder, recorded};
use crate::workspace_id::WorkspaceId;

fn evictions_of(workspace: &WorkspaceId) -> usize {
    recorded()
        .iter()
        .filter(|event| matches!(event, EngineEvent::Evicted { workspace: evicted } if evicted == workspace))
        .count()
}

#[test]
fn an_idle_sweep_reports_each_workspace_it_drops() {
    install_recorder();
    store::init_isolated_cache();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let workspace = workspace_with_sources();
    let id = WorkspaceId::from_root(workspace.path());
    drop(pool.get_or_open(workspace.path()).expect("open workspace"));
    assert_eq!(evictions_of(&id), 0, "nothing evicted yet");

    assert_eq!(pool.evict_idle(Duration::ZERO), 1);

    assert_eq!(evictions_of(&id), 1, "the sweep reports the workspace it dropped");
}
