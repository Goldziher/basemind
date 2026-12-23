//! Tests for how a background pass registers itself: its scope, its place in the pool and the wait
//! a whole-tree client reports.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::pool_config::PoolConfig;
use crate::store;

const PATIENCE: Duration = Duration::from_secs(20);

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

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A whole-tree client that waited behind a named scan before a whole-tree pass appeared reports
/// that whole wait, not only the grace it spent behind the pass.
#[test]
fn a_whole_tree_client_reports_the_wait_before_the_pass_appeared_as_well_as_the_grace() {
    store::init_isolated_cache();
    let ws = workspace(1);
    let pool = WorkspacePool::with_config(PoolConfig::default().with_hot_cap(4));
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let head_start = Duration::from_millis(600);

    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            entry
                .lock_store(ScanClass::Client, false, true, Duration::from_secs(30), || false)
                .map(|_| ())
        });
        std::thread::sleep(head_start);
        let _pass = entry.preemption.begin_whole_tree_pass();
        match client.join().expect("client thread") {
            Err((WaitEnd::TimedOut, waited)) => {
                assert!(
                    waited >= WHOLE_TREE_JOIN_GRACE + head_start - Duration::from_millis(50),
                    "the grace and the wait before it: {waited:?}"
                );
            }
            other => panic!("expected a timeout: {other:?}"),
        }
    });
    drop(guard);
}

/// A drained pass over a cold workspace opens nothing.
#[test]
fn a_cancelled_whole_tree_background_pass_opens_no_workspace() {
    store::init_isolated_cache();
    let ws = workspace(1);
    let pool = WorkspacePool::with_config(PoolConfig::default().with_hot_cap(4));
    let cancel = ScanCancel::new();
    cancel.cancel();

    let (_, cancelled) = pool
        .rescan_background(ws.path(), None, false, false, false, &cancel)
        .expect("a cancelled pass is not an error");
    assert!(cancelled);
    assert_eq!(pool.len(), 0, "the cancelled pass opened the workspace");
}

/// Between its attempts a whole-tree background pass is registered but owns no workspace entry, so
/// a forced eviction frees the store lock for the reopen.
#[test]
fn a_whole_tree_background_pass_between_attempts_does_not_keep_the_workspace_entry_alive() {
    store::init_isolated_cache();
    let ws = workspace(1);
    let pool = WorkspacePool::with_config(
        PoolConfig::default()
            .with_hot_cap(4)
            .with_scan_wait(Duration::from_millis(100)),
    );
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let cancel = ScanCancel::new();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);

    std::thread::scope(|scope| {
        let background = scope.spawn(|| pool.rescan_background(ws.path(), None, false, false, false, &cancel));
        wait_until("the pass to sit out a retry without the entry", || {
            entry.preemption.whole_tree_outstanding() && std::sync::Arc::strong_count(&entry) == 2
        });
        cancel.cancel();
        drop(guard);
        background.join().expect("background thread").expect("the pass ended");
    });
}

/// A named pass that escalates to the whole tree is registered as one: a whole-tree client joins it
/// rather than cancelling it.
#[test]
fn an_escalated_named_background_pass_is_registered_as_a_whole_tree_holder() {
    store::init_isolated_cache();
    let ws = workspace(300);
    {
        let pool = WorkspacePool::with_config(PoolConfig::default().with_hot_cap(4));
        pool.rescan(ws.path(), None, false, false, &ScanCancel::new())
            .expect("initial scan");
    }
    let dir = crate::store_layout::group_index_path_in(&crate::store_layout::group_index_dir(ws.path()));
    std::fs::remove_dir_all(dir).expect("wipe the index");
    let pool = WorkspacePool::with_config(PoolConfig::default().with_hot_cap(4));
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    assert!(entry.rebuild_pending(), "the next pass escalates");

    let done = AtomicBool::new(false);
    let (mut saw_whole_tree, mut saw_named) = (false, false);
    std::thread::scope(|scope| {
        let background = scope.spawn(|| {
            let named = Some(vec![ws.path().join("f0.rs")]);
            let outcome = pool.rescan_background(ws.path(), named, false, false, false, &ScanCancel::new());
            done.store(true, Ordering::SeqCst);
            outcome
        });
        while !done.load(Ordering::SeqCst) {
            if let Some(holder) = entry
                .preemption
                .holder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                if holder.whole_tree {
                    saw_whole_tree = true;
                } else {
                    saw_named = true;
                }
            }
            std::thread::sleep(Duration::from_micros(100));
        }
        let (stats, _) = background.join().expect("background thread").expect("the pass ran");
        assert!(stats.escalated_to_full.is_some(), "the named pass escalated");
    });
    assert!(
        saw_whole_tree,
        "the escalated pass was never registered as a whole-tree holder"
    );
    assert!(!saw_named, "the escalated pass was registered as a named holder");
}
