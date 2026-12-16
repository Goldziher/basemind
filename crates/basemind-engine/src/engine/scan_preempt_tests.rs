//! Tests for [`super`]: a client-waited named-path rescan preempts a client-less background pass.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::pool_config::PoolConfig;
use crate::store;

const SCAN_WAIT: Duration = Duration::from_secs(30);
const PATIENCE: Duration = Duration::from_secs(20);

/// A workspace of `files` small Rust sources.
fn workspace(files: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("run git init");
    assert!(status.success());
    for index in 0..files {
        std::fs::write(
            dir.path().join(format!("f{index}.rs")),
            format!("pub fn f{index}() -> u32 {{ {index} }}\n"),
        )
        .expect("write source");
    }
    dir
}

fn pool() -> WorkspacePool {
    store::init_isolated_cache();
    WorkspacePool::with_config(PoolConfig::default().with_hot_cap(4).with_scan_wait(SCAN_WAIT))
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_named_client_rescan_cancels_the_background_pass_holding_the_store() {
    let pool = pool();
    let ws = workspace(2);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let hold = entry.preemption.hold(ScanClass::Background, &background);
    assert!(hold.is_some());

    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            let started = Instant::now();
            let named = Some(vec![ws.path().join("f0.rs")]);
            let outcome = pool.rescan(ws.path(), named, false, false, &ScanCancel::new());
            (outcome, started.elapsed())
        });
        wait_until("the client to ask the background pass to stop", || background.is_cancelled());
        // The pass ends: its registration and the lock it held go.
        drop(hold);
        drop(guard);
        let (outcome, waited) = client.join().expect("client thread");
        let (stats, cancelled) = outcome.expect("the client rescan ran");
        assert!(!cancelled);
        assert!(stats.updated >= 1, "the named file was indexed: {stats:?}");
        assert!(waited < SCAN_WAIT, "the client did not wait out `scan_wait`: {waited:?}");
    });
}

#[test]
fn a_whole_tree_client_rescan_leaves_the_background_pass_alone() {
    let pool = pool();
    let ws = workspace(2);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let hold = entry.preemption.hold(ScanClass::Background, &background);

    std::thread::scope(|scope| {
        let client = scope.spawn(|| pool.rescan(ws.path(), None, false, false, &ScanCancel::new()));
        wait_until("the client to wait for the store", || entry.preemption.clients_waiting());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!background.is_cancelled(), "only a named-path rescan preempts");
        drop(hold);
        drop(guard);
        client.join().expect("client thread").expect("the client rescan ran");
    });
}

#[test]
fn a_client_pass_is_never_registered_as_preemptible() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let client = ScanCancel::new();

    assert!(entry.preemption.hold(ScanClass::Client, &client).is_none());
    entry.preemption.preempt();
    assert!(!client.is_cancelled());
}

#[test]
fn a_background_pass_waits_for_the_clients_ahead_of_it() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let waiting = entry.preemption.client_wait();
    let got_it = AtomicBool::new(false);

    std::thread::scope(|scope| {
        let background = scope.spawn(|| {
            let guard = entry.lock_store(ScanClass::Background, false, SCAN_WAIT, || false);
            got_it.store(true, Ordering::SeqCst);
            guard.is_ok()
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!got_it.load(Ordering::SeqCst), "the background pass took the store past a waiting client");
        drop(waiting);
        assert!(background.join().expect("background thread"));
    });
}

#[test]
fn a_background_pass_preempted_by_a_client_resumes_and_finishes_the_tree() {
    const FILES: usize = 1500;
    let pool = pool();
    let ws = workspace(FILES);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let drain = ScanCancel::new();

    std::thread::scope(|scope| {
        let background = scope.spawn(|| pool.rescan_background(ws.path(), None, true, false, false, &drain));
        wait_until("the background pass to hold the store", || {
            entry.preemption.holder.lock().unwrap_or_else(PoisonError::into_inner).is_some()
        });
        let named = Some(vec![ws.path().join("f0.rs")]);
        let (_, client_cancelled) = pool
            .rescan(ws.path(), named, false, false, &ScanCancel::new())
            .expect("the client rescan ran");
        assert!(!client_cancelled);

        let (stats, cancelled) = background.join().expect("background thread").expect("background pass");
        assert!(!cancelled, "a preempted pass resumes, it does not report itself cancelled");
        assert!(!drain.is_cancelled());
        let indexed = entry.store.lock().unwrap_or_else(PoisonError::into_inner).index.files.len();
        assert_eq!(indexed, FILES, "every file is indexed once the pass has resumed ({stats:?})");
    });
}

#[test]
fn a_drained_background_pass_is_reported_cancelled_and_not_resumed() {
    let pool = pool();
    let ws = workspace(2);
    let drain = ScanCancel::new();
    drain.cancel();

    let (stats, cancelled) = pool
        .rescan_background(ws.path(), None, true, false, false, &drain)
        .expect("the pass returns");
    assert!(cancelled);
    assert_eq!(stats.scanned, 0);
}

#[test]
fn resumed_passes_add_up_their_file_counts() {
    let first = ScanStats {
        scanned: 10,
        updated: 4,
        removed: 1,
        ..ScanStats::default()
    };
    let second = ScanStats {
        scanned: 6,
        updated: 0,
        removed: 2,
        ..ScanStats::default()
    };
    let total = accumulate(first, second);
    assert_eq!((total.scanned, total.updated, total.removed), (16, 4, 3));
}
