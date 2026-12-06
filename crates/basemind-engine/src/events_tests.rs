use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use super::*;
use crate::backpressure::{AdmitOutcome, FootprintGate};
use crate::config::Config;
use crate::engine::workspace::{ConfigSource, WorkspaceSpec};
use crate::engine::{Engine, Workspace};
use crate::scan_evidence::PHASE_CANDIDATES;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};
use crate::workspace_id::WorkspaceId;

const MB: u64 = 1024 * 1024;

/// Every event the sink was given. One sink serves the whole test binary, because it is
/// process-wide; a test reads only the events that carry its own workspace key or its own timing.
static EVENTS: Mutex<Vec<EngineEvent>> = Mutex::new(Vec::new());

/// Serializes the tests that install, replace or read the process default, so a builder-sink test
/// and a process-default test never observe one another's sink.
static SERIAL: Mutex<()> = Mutex::new(());

struct Recorder;

impl EngineEvents for Recorder {
    fn on_event(&self, event: &EngineEvent) {
        EVENTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
    }
}

/// The process default recorder, installed once and restored by a test that temporarily replaces it.
fn install_recorder() -> Arc<dyn EngineEvents> {
    static INSTALLED: OnceLock<Arc<dyn EngineEvents>> = OnceLock::new();
    let recorder = INSTALLED.get_or_init(|| {
        let recorder: Arc<dyn EngineEvents> = Arc::new(Recorder);
        set_events(Arc::clone(&recorder));
        recorder
    });
    Arc::clone(recorder)
}

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A recorder of this test's own: the builder sink of one engine in the isolation tests.
#[derive(Default)]
struct Own {
    events: Mutex<Vec<EngineEvent>>,
}

impl Own {
    fn take(&self) -> Vec<EngineEvent> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl EngineEvents for Own {
    fn on_event(&self, event: &EngineEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.clone());
    }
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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
    let _serial = serial();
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

/// The workspace an event names, when it names one.
fn workspace_of(event: &EngineEvent) -> Option<&WorkspaceId> {
    match event {
        EngineEvent::ScanPhase { workspace, .. }
        | EngineEvent::ScanProgress { workspace, .. }
        | EngineEvent::DegradedFile { workspace, .. }
        | EngineEvent::Evicted { workspace } => Some(workspace),
        _ => None,
    }
}

fn engine_with(sink: Arc<dyn EngineEvents>) -> Engine {
    Engine::builder().events(sink).build().expect("engine")
}

/// A one-file workspace under `engine`, and the id its events carry.
fn workspace_under(engine: &Engine) -> (Workspace, WorkspaceId, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("main.rs"), b"fn main() {}\n").expect("write");
    std::fs::write(dir.path().join("basemind.toml"), "\"$schema\" = \"v1\"\n").expect("config marker");
    let spec = WorkspaceSpec::path(dir.path()).config(ConfigSource::Explicit(Arc::new(config(dir.path()))));
    let workspace = Workspace::open(engine, spec).expect("open workspace");
    let id = WorkspaceId::from_root(dir.path());
    (workspace, id, dir)
}

/// Reinstalls the process default when a test that replaced it ends, even on a panic.
struct RestoreDefault;

impl Drop for RestoreDefault {
    fn drop(&mut self) {
        set_events(install_recorder());
    }
}

#[test]
fn two_engines_keep_their_events_sinks_apart() {
    let _serial = serial();
    install_recorder();
    init_isolated_cache();
    let (sink_a, sink_b) = (Arc::new(Own::default()), Arc::new(Own::default()));
    let engine_a = engine_with(Arc::clone(&sink_a) as Arc<dyn EngineEvents>);
    let engine_b = engine_with(Arc::clone(&sink_b) as Arc<dyn EngineEvents>);
    let (workspace_a, id_a, _dir_a) = workspace_under(&engine_a);
    let (workspace_b, id_b, _dir_b) = workspace_under(&engine_b);

    workspace_a.rescan(None, EmbedMode::Deferred, false).expect("scan a");
    workspace_b.rescan(None, EmbedMode::Deferred, false).expect("scan b");

    let events_a = sink_a.take();
    assert!(
        events_a.iter().any(|event| workspace_of(event) == Some(&id_a)),
        "the engine's sink hears its scan"
    );
    assert!(
        events_a.iter().all(|event| workspace_of(event) != Some(&id_b)),
        "the other engine's scan never reaches this sink: {events_a:?}"
    );
    let events_b = sink_b.take();
    assert!(events_b.iter().any(|event| workspace_of(event) == Some(&id_b)));
    assert!(events_b.iter().all(|event| workspace_of(event) != Some(&id_a)));
    assert!(
        recorded()
            .iter()
            .all(|event| { workspace_of(event) != Some(&id_a) && workspace_of(event) != Some(&id_b) }),
        "a builder sink replaces the process default"
    );
}

#[test]
fn an_engine_without_a_builder_sink_uses_the_process_default() {
    let _serial = serial();
    let _default = install_recorder();
    init_isolated_cache();
    let engine = Engine::builder().build().expect("engine without a sink");
    let (workspace, id, _dir) = workspace_under(&engine);

    workspace.rescan(None, EmbedMode::Deferred, false).expect("scan");

    assert!(
        recorded().iter().any(|event| workspace_of(event) == Some(&id)),
        "the process default hears the engine that set none"
    );
}

#[test]
fn setting_the_process_default_after_build_does_not_replace_a_builder_sink() {
    let _serial = serial();
    let _default = install_recorder();
    init_isolated_cache();
    let sink = Arc::new(Own::default());
    let engine = engine_with(Arc::clone(&sink) as Arc<dyn EngineEvents>);
    let (workspace, id, _dir) = workspace_under(&engine);

    let later = Arc::new(Own::default());
    set_events(Arc::clone(&later) as Arc<dyn EngineEvents>);
    let _restore = RestoreDefault;
    workspace.rescan(None, EmbedMode::Deferred, false).expect("scan");

    assert!(
        sink.take().iter().any(|event| workspace_of(event) == Some(&id)),
        "the builder sink still hears the scan"
    );
    assert!(
        later.take().iter().all(|event| workspace_of(event) != Some(&id)),
        "the later process default hears nothing from this engine"
    );
}

#[test]
fn a_gate_built_from_an_engines_workspace_reports_to_that_engine() {
    let _serial = serial();
    install_recorder();
    init_isolated_cache();
    let (sink_a, sink_b) = (Arc::new(Own::default()), Arc::new(Own::default()));
    let engine_a = engine_with(Arc::clone(&sink_a) as Arc<dyn EngineEvents>);
    let engine_b = engine_with(Arc::clone(&sink_b) as Arc<dyn EngineEvents>);
    let (workspace_a, _id, _dir_a) = workspace_under(&engine_a);
    let (_workspace_b, _id_b, _dir_b) = workspace_under(&engine_b);

    let samples = AtomicU32::new(0);
    let gate = FootprintGate::with_sampler(200, || {
        if samples.fetch_add(1, Ordering::SeqCst) < 4 {
            Some(500 * MB)
        } else {
            Some(50 * MB)
        }
    })
    .with_timing(Duration::from_millis(5), Duration::from_secs(5))
    .with_events(workspace_a.events());

    assert_eq!(gate.admit(), AdmitOutcome::Throttled);

    assert!(
        sink_a.take().iter().any(|event| matches!(
            event,
            EngineEvent::CallQueued {
                heavy: true,
                admitted: true,
                ..
            }
        )),
        "the engine's sink hears the wait"
    );
    assert!(sink_b.take().is_empty(), "the other engine's sink hears nothing");
}

/// A probe that is under the ceiling on its first reading and over it for the next few: the drive's
/// admit passes, the per-file extract gate has to park once, and the second reading lets it through.
#[derive(Default)]
struct ParkOnce {
    reads: AtomicU32,
}

impl crate::memory_probe::MemoryProbe for ParkOnce {
    fn reading(&self) -> Option<crate::sysres::MemoryReading> {
        let reads = self.reads.fetch_add(1, Ordering::SeqCst);
        Some(crate::sysres::MemoryReading {
            used_bytes: if (1..=4).contains(&reads) { 500 * MB } else { 10 * MB },
            limit_bytes: Some(100 * MB),
            limit_is_enforced: true,
            source: crate::sysres::MemorySource::CgroupV2,
        })
    }
}

#[test]
fn a_workspace_takes_only_the_first_events_sink() {
    let _serial = serial();
    install_recorder();
    init_isolated_cache();
    let engine = engine_with(Arc::new(Own::default()) as Arc<dyn EngineEvents>);
    let (workspace, _id, _dir) = workspace_under(&engine);

    let late = Sink::fixed(Arc::new(Own::default()));
    assert!(
        !workspace.set_events(late),
        "a second sink must be refused, not silently kept"
    );
}

#[test]
fn a_per_file_gate_wait_reports_only_to_the_engine_that_ran_the_scan() {
    let _serial = serial();
    let _default = install_recorder();
    init_isolated_cache();
    let (sink_a, sink_b) = (Arc::new(Own::default()), Arc::new(Own::default()));
    let engine_a = Engine::builder()
        .events(Arc::clone(&sink_a) as Arc<dyn EngineEvents>)
        .memory_probe(Arc::new(ParkOnce::default()))
        .build()
        .expect("engine a");
    let _engine_b = engine_with(Arc::clone(&sink_b) as Arc<dyn EngineEvents>);
    let dir = tempfile::tempdir().expect("tempdir");
    // A fresh file over the per-file admit threshold: its extraction goes through the gate.
    let mut body = String::from("fn main() {}\n");
    while body.len() < 1_200_000 {
        body.push_str("// padding for the per-file admission gate\n");
    }
    std::fs::write(dir.path().join("large.rs"), &body).expect("write");
    std::fs::write(dir.path().join("basemind.toml"), "\"$schema\" = \"v1\"\n").expect("config marker");
    let mut config = config(dir.path());
    config.resources.max_footprint_mb = crate::config::MaxFootprint::Mebibytes(100);
    let spec = WorkspaceSpec::path(dir.path()).config(ConfigSource::Explicit(Arc::new(config)));
    let workspace = Workspace::open(&engine_a, spec).expect("open workspace");
    let before = recorded().len();

    workspace.rescan(None, EmbedMode::Deferred, false).expect("scan");

    assert!(
        sink_a
            .take()
            .iter()
            .any(|event| matches!(event, EngineEvent::CallQueued { .. })),
        "the engine's sink hears the per-file gate's wait"
    );
    assert!(sink_b.take().is_empty(), "the other engine's sink hears nothing");
    assert!(
        recorded()[before..]
            .iter()
            .all(|event| !matches!(event, EngineEvent::CallQueued { .. })),
        "no gate on an engine's scan may report to the process default"
    );
}
