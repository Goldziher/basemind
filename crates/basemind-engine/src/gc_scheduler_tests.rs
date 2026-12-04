use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use super::*;

/// Older than the blob sweep's default grace.
const AGED: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a test waits for the scheduler thread before it fails.
const PATIENCE: Duration = Duration::from_secs(10);

/// A data home holding one aged blob no file map references.
struct Orphan {
    _tmp: tempfile::TempDir,
    data: DataRoot,
    blob: PathBuf,
}

fn orphan() -> Orphan {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = DataRoot::new(tmp.path().join("data"));
    fs::create_dir_all(data.workspaces_dir()).expect("mk workspaces");
    let blobs = data.global_blobs_dir();
    fs::create_dir_all(&blobs).expect("mk blobs");
    let blob = blobs.join(format!("{}.fm.msgpack", "c".repeat(64)));
    fs::write(&blob, b"orphan").expect("write blob");
    fs::File::options()
        .write(true)
        .open(&blob)
        .and_then(|file| file.set_modified(SystemTime::now() - AGED))
        .expect("age the blob");
    Orphan { _tmp: tmp, data, blob }
}

fn hosted_gate() -> (Arc<BlobGcGate>, crate::blob_gc_gate::GateRegistration) {
    let gate = Arc::new(BlobGcGate::default());
    let registration = gate.register_host();
    (gate, registration)
}

fn config(interval_ms: u64) -> GcSchedulerConfig {
    GcSchedulerConfig {
        interval: Duration::from_millis(interval_ms),
        lock_timeout: Duration::from_millis(20),
    }
}

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

#[test]
fn a_scheduled_sweep_reclaims_an_orphan_blob_without_a_daemon() {
    let fixture = orphan();
    let (gate, _registration) = hosted_gate();

    let handle = GcScheduler::spawn(fixture.data.clone(), gate, config(10)).expect("spawn");

    assert!(
        wait_until(|| !fixture.blob.exists()),
        "the scheduler never reclaimed the orphan blob"
    );
    handle.stop();
}

#[test]
fn a_sweep_never_runs_while_a_scan_holds_the_shared_side() {
    let fixture = orphan();
    let (gate, _registration) = hosted_gate();
    let scanning = gate.scanning();

    let handle = GcScheduler::spawn(fixture.data.clone(), Arc::clone(&gate), config(5)).expect("spawn");

    assert!(
        wait_until(|| handle.cycles() >= 3),
        "the scheduler stopped cycling while a scan held the gate"
    );
    assert!(fixture.blob.exists(), "a sweep deleted a blob while a scan was running");

    drop(scanning);
    assert!(
        wait_until(|| !fixture.blob.exists()),
        "the sweep never ran once the scan ended"
    );
    handle.stop();
}

#[test]
fn spawn_refuses_a_gate_no_host_registered_on() {
    let fixture = orphan();
    let gate = Arc::new(BlobGcGate::default());

    let refused = GcScheduler::spawn(fixture.data.clone(), gate, config(10));

    assert!(matches!(refused, Err(GcSchedulerError::NoRegisteredHost)));
    assert!(fixture.blob.exists());
}

#[test]
fn stop_joins_the_thread_and_a_second_spawn_works() {
    let fixture = orphan();
    let (gate, _registration) = hosted_gate();

    let first = GcScheduler::spawn(fixture.data.clone(), Arc::clone(&gate), config(5)).expect("first spawn");
    assert!(wait_until(|| first.cycles() >= 1));
    first.stop();

    let second = GcScheduler::spawn(fixture.data.clone(), gate, config(5)).expect("spawn after stop");
    assert!(wait_until(|| second.cycles() >= 1), "the second scheduler never cycled");
    second.stop();
}

#[test]
fn a_cycle_reports_starved_when_scans_keep_the_gate() {
    let gate = BlobGcGate::default();
    let _scanning = gate.scanning();
    let fixture = orphan();

    let outcome = run_cycle(&fixture.data, &gate, Duration::from_millis(20));

    assert!(matches!(outcome, Err(GcError::Starved(_))));
}
