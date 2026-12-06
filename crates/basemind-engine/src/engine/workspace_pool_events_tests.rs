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
