//! Every way into a scan holds the pool's blob-GC gate, the hosted read stack's rescan included.

use std::sync::Arc;
use std::time::Duration;

use super::WorkspacePool;

fn one_file_repo() -> tempfile::TempDir {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().unwrap();
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(root.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(root.path().join("a.rs"), "pub fn a() {}\n").unwrap();
    root
}

/// While a sweep has the gate, a hosted rescan does not start.
#[test]
fn a_hosted_rescan_waits_for_a_running_sweep() {
    let root = one_file_repo();
    let pool = Arc::new(WorkspacePool::new(2));
    let gate = pool.blob_gc_gate();
    let sweeping = gate.try_sweep(Duration::ZERO).expect("nothing is scanning");

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let scan = {
        let (pool, root) = (Arc::clone(&pool), root.path().to_path_buf());
        std::thread::spawn(move || {
            let scanned = pool.hosted_rescan(&root, None, true, false, false);
            let _ = done_tx.send(());
            scanned
        })
    };
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the scan ran while the sweep held the gate"
    );

    drop(sweeping);
    let (stats, _) = scan.join().unwrap().expect("the scan runs once the sweep is done");
    assert_eq!(stats.updated, 1);
}

/// A scan holds the gate for as long as it runs: while a hosted rescan is in progress a sweep must
/// find the gate taken. The check watches the running scan instead of timing a sweep against it, so
/// a scan that never takes the gate fails the test whatever the machine's speed.
#[test]
fn a_hosted_rescan_holds_the_gate_while_it_runs() {
    let root = one_file_repo();
    let pool = Arc::new(WorkspacePool::new(2));
    let gate = pool.blob_gc_gate();

    let scan = {
        let (pool, root) = (Arc::clone(&pool), root.path().to_path_buf());
        std::thread::spawn(move || pool.hosted_rescan(&root, None, true, false, false))
    };
    let mut gate_taken = false;
    while !gate_taken && !scan.is_finished() {
        gate_taken = gate.try_sweep(Duration::ZERO).is_none();
        std::thread::yield_now();
    }
    let (stats, _) = scan.join().unwrap().expect("the scan runs");

    assert_eq!(stats.updated, 1);
    assert!(gate_taken, "the scan ran without holding the blob-GC gate");
}

/// A pool registers on its gate, so a scheduler may start on it.
#[test]
fn a_pool_registers_as_a_host_of_its_gate() {
    let pool = WorkspacePool::new(2);
    assert!(pool.blob_gc_gate().has_host());
}
