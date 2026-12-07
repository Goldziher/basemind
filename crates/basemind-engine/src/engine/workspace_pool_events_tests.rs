//! The pool reports a workspace it drops from RAM to the sink it owns. Included from
//! `workspace_pool.rs`, whose fixtures `super` resolves to.

use std::sync::{Mutex, PoisonError};

use super::*;
use crate::events::{EngineEvent, EngineEvents, Sink};
use crate::workspace_id::WorkspaceId;

#[derive(Default)]
struct Recorder(Mutex<Vec<EngineEvent>>);

impl Recorder {
    fn recorded(&self) -> Vec<EngineEvent> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl EngineEvents for Recorder {
    fn on_event(&self, event: &EngineEvent) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
    }
}

fn evictions_of(events: &[EngineEvent], workspace: &WorkspaceId) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, EngineEvent::Evicted { workspace: evicted } if evicted == workspace))
        .count()
}

#[test]
fn an_idle_sweep_reports_each_workspace_it_drops() {
    store::init_isolated_cache();
    let recorder = std::sync::Arc::new(Recorder::default());
    let mut pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    pool.set_events(Sink::fixed(recorder.clone()));
    let workspace = super::tests::workspace_with_sources();
    let id = WorkspaceId::from_root(workspace.path());
    drop(pool.get_or_open(workspace.path()).expect("open workspace"));
    assert_eq!(evictions_of(&recorder.recorded(), &id), 0, "nothing evicted yet");

    assert_eq!(pool.evict_idle(std::time::Duration::ZERO), 1);

    assert_eq!(
        evictions_of(&recorder.recorded(), &id),
        1,
        "the sweep reports the workspace it dropped"
    );
}

/// A poisoned index whose reopen fails leaves the pool only AFTER the pass released its store: the
/// host hears the eviction through the sink, and the next request reopens the root instead of
/// meeting the dead entry's held index lock.
#[test]
fn a_poisoned_index_that_cannot_reopen_is_evicted_after_the_pass() {
    store::init_isolated_cache();
    let recorder = std::sync::Arc::new(Recorder::default());
    let mut pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    pool.set_events(Sink::fixed(recorder.clone()));
    let workspace = super::tests::workspace_with_sources();
    let root = workspace.path();
    pool.rescan(root, None, false, false, &ScanCancel::default())
        .expect("scan the workspace");
    let id = WorkspaceId::from_root(root);

    // A second handle on the group stands in for a sibling worktree's view and makes the reopen
    // wait out and fail (`StillOpen`), which is the poisoned path that evicts the entry.
    let held = pool
        .with_workspace(root, |store| store.index_db.clone())
        .expect("hot workspace")
        .expect("index handle");
    held.record_commit_error(&crate::index::IndexError::Fjall(fjall::Error::Poisoned));

    let failed = pool.rescan(root, None, true, false, &ScanCancel::default());
    assert!(failed.is_err(), "the poisoned pass reports its failure: {failed:?}");
    assert_eq!(
        evictions_of(&recorder.recorded(), &id),
        1,
        "the sink hears the eviction instead of a silent map removal"
    );
    assert_eq!(pool.len(), 0, "the poisoned entry left the pool");

    drop(held);
    pool.rescan(root, None, false, false, &ScanCancel::default())
        .expect("the root reopens after the eviction released its lock");
}
