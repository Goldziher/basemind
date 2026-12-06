use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use super::*;
use crate::backpressure::{AdmitOutcome, FootprintGate};
use crate::config::Config;
use crate::scan_evidence::PHASE_CANDIDATES;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};
use crate::workspace_id::WorkspaceId;

const MB: u64 = 1024 * 1024;

/// Every event the sink was given. One sink serves the whole test binary, because it is
/// process-wide; a test reads only the events that carry its own workspace key or its own timing.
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

fn install_recorder() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| set_events(std::sync::Arc::new(Recorder)));
}

fn recorded() -> Vec<EngineEvent> {
    EVENTS.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn config(root: &Path) -> Config {
    let mut config = crate::config::default_for_root(root);
    config.documents.embed = false;
    config.code_search.embed = false;
    config
}

fn scan_workspace() -> WorkspaceId {
    install_recorder();
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("main.rs"), b"fn main() {}\n").expect("write");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    scan(
        dir.path(),
        &mut store,
        &config(dir.path()),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
    WorkspaceId::from_root(dir.path())
}

/// The phase events of `workspace`, as `(phase, state)` in the order they were delivered.
fn phase_events(workspace: &WorkspaceId) -> Vec<(String, ScanPhaseState)> {
    recorded()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::ScanPhase {
                workspace: key,
                phase,
                state,
            } if &key == workspace => Some((phase, state)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_scan_reports_each_phase_started_then_finished_in_order() {
    let workspace = scan_workspace();
    let events = phase_events(&workspace);

    assert_eq!(events.first().map(|(phase, _)| phase.as_str()), Some(PHASE_CANDIDATES));
    assert!(events.len() >= 4, "several phases, each reported twice: {events:?}");
    assert_eq!(events.len() % 2, 0, "every phase that started finished: {events:?}");
    for pair in events.chunks(2) {
        assert_eq!(pair[0].1, ScanPhaseState::Started, "{events:?}");
        assert_eq!(pair[1].1, ScanPhaseState::Finished, "{events:?}");
        assert_eq!(
            pair[0].0, pair[1].0,
            "a phase finishes before the next starts: {events:?}"
        );
    }
}

#[test]
fn a_scan_reports_progress_ending_at_its_candidate_total() {
    let workspace = scan_workspace();
    let progress: Vec<(usize, usize)> = recorded()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::ScanProgress {
                workspace: key,
                scanned,
                total,
            } if key == workspace => Some((scanned, total)),
            _ => None,
        })
        .collect();

    assert_eq!(progress.last(), Some(&(1, 1)), "one file, scanned: {progress:?}");
    assert!(progress.iter().all(|(scanned, total)| scanned <= total), "{progress:?}");
}

#[test]
fn two_workspaces_report_disjoint_phase_streams() {
    let first = scan_workspace();
    let second = scan_workspace();
    assert_ne!(first, second);
    for workspace in [&first, &second] {
        let events = phase_events(workspace);
        assert!(!events.is_empty());
        assert_eq!(events.len() % 2, 0);
    }
    let all: usize = recorded()
        .iter()
        .filter(|event| matches!(event, EngineEvent::ScanPhase { workspace, .. } if workspace == &first || workspace == &second))
        .count();
    assert_eq!(all, phase_events(&first).len() + phase_events(&second).len());
}

/// Two ids at one root are two workspaces to the event stream too: a scan opened under an id
/// reports that id, and none of its events are attributed to the root-derived workspace. Before the
/// store identity reached `report_chunk`/`PhaseSpan`, both scans reported `workspace_key(root)` and
/// a host's per-id progress view merged them.
#[test]
fn a_scan_under_a_supplied_id_reports_its_events_by_that_id() {
    install_recorder();
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("main.rs"), b"fn main() {}\n").expect("write");
    let named = WorkspaceId::new("host-ws").expect("workspace id");
    let identity = crate::workspace_id::StoreIdentity::resolve(dir.path(), Some(named.clone()), None);
    let mut store = Store::open_with_identity(dir.path(), VIEW_WORKING, crate::store::LockHolder::Serve, identity)
        .expect("open under the id");
    scan(
        dir.path(),
        &mut store,
        &config(dir.path()),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");

    let phases = phase_events(&named);
    assert!(!phases.is_empty(), "the phases are reported under the supplied id");
    let progress: Vec<(usize, usize)> = recorded()
        .into_iter()
        .filter_map(|event| match event {
            EngineEvent::ScanProgress {
                workspace: key,
                scanned,
                total,
            } if key == named => Some((scanned, total)),
            _ => None,
        })
        .collect();
    assert_eq!(progress.last(), Some(&(1, 1)), "one file: {progress:?}");

    let derived = WorkspaceId::from_root(dir.path());
    assert_ne!(named, derived, "the fixture would be vacuous if the ids were equal");
    assert!(
        phase_events(&derived).is_empty(),
        "none of the named workspace's events may be attributed to the root-derived one"
    );
}

#[test]
fn a_call_that_waits_for_admission_reports_how_long() {
    install_recorder();
    let samples = AtomicU32::new(0);
    let gate = FootprintGate::with_sampler(200, || {
        if samples.fetch_add(1, Ordering::SeqCst) < 4 {
            Some(500 * MB)
        } else {
            Some(50 * MB)
        }
    })
    .with_timing(Duration::from_millis(5), Duration::from_secs(5));
    let before = recorded().len();

    assert_eq!(gate.admit(), AdmitOutcome::Throttled);

    let queued: Vec<Duration> = recorded()[before..]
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
        queued.iter().any(|waited| *waited >= Duration::from_millis(10)),
        "{queued:?}"
    );
}

#[test]
fn a_call_that_waits_out_its_admission_reports_it_was_not_admitted_in_time() {
    install_recorder();
    let state: &'static crate::backpressure::AdmissionState =
        Box::leak(Box::new(crate::backpressure::AdmissionState::new()));
    let under = FootprintGate::with_sampler(100, || Some(10 * MB)).with_admissions(state);
    let running = under.admit_exclusive();
    let over = FootprintGate::with_sampler(100, || Some(500 * MB))
        .with_timing(Duration::from_millis(1), Duration::from_millis(123))
        .with_admissions(state);
    let before = recorded().len();

    let admission = over.admit_exclusive();

    assert_eq!(admission.outcome(), AdmitOutcome::Serialized);
    let timed_out = recorded()[before..].iter().any(|event| {
        matches!(
            event,
            EngineEvent::CallQueued { heavy: true, waited, admitted: false } if *waited >= Duration::from_millis(123)
        )
    });
    assert!(timed_out, "a wait that ran out reports admitted: false");
    drop((admission, running));
}
