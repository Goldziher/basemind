//! A call that waits in MCP admission reports it to the engine's events sink. The recorder is shared
//! with the other test modules of this crate, because the sink is process-wide and a second install
//! would replace the first.

use std::sync::{Mutex, OnceLock, PoisonError};

use super::*;
use crate::events::{EngineEvent, EngineEvents};

static EVENTS: Mutex<Vec<EngineEvent>> = Mutex::new(Vec::new());

struct Recorder;

impl EngineEvents for Recorder {
    fn on_event(&self, event: &EngineEvent) {
        EVENTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
    }
}

/// Install the recorder as the process-wide sink, once.
pub(crate) fn install_recorder() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| crate::events::set_events(std::sync::Arc::new(Recorder)));
}

/// Every event recorded so far.
pub(crate) fn recorded() -> Vec<EngineEvent> {
    EVENTS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

#[tokio::test]
async fn a_call_that_waits_for_a_heavy_slot_reports_how_long() {
    install_recorder();
    let admission = std::sync::Arc::new(HeavyAdmission::new(1, 1, Duration::from_secs(5)));
    let first = admission.admit(WorkClass::Heavy).await.expect("the one permit");
    let before = recorded().len();

    let waiter = {
        let admission = std::sync::Arc::clone(&admission);
        tokio::spawn(async move { admission.admit(WorkClass::Heavy).await.map(drop) })
    };
    tokio::time::sleep(Duration::from_millis(40)).await;
    drop(first);
    waiter.await.expect("join").expect("admitted once the slot frees");

    let waits: Vec<Duration> = recorded()[before..]
        .iter()
        .filter_map(|event| match event {
            EngineEvent::CallQueued {
                heavy: true,
                waited,
                admitted: true,
            } => Some(*waited),
            _ => None,
        })
        .collect();
    assert!(
        waits.iter().any(|waited| *waited >= Duration::from_millis(30)),
        "{waits:?}"
    );
}
