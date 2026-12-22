//! Serving the file map a pass wrote: one publisher at a time, and a rescan that changed nothing of
//! its own still serves what an earlier pass flushed. Included from `workspace_pool_tests.rs`,
//! whose fixtures `super` resolves to.

use super::catchup::symbols;
use super::*;

/// A pass (a watcher batch) removes a file and has not published yet. The rescan that comes next
/// finds nothing left to remove, so its own counts say nothing changed; serving the pool's map must
/// still drop the file from what the stack answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rescan_that_changed_nothing_still_serves_a_removal_an_earlier_pass_flushed() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(workspace.path(), None, false, false, &ScanCancel::default())
        .expect("scan workspace");
    let shared = hosted_stack(&pool, workspace.path()).await;
    let before = symbols(&shared, "alpha").await;
    assert_eq!(
        before["results"],
        serde_json::json!(["alpha.rs:1: pub fn alpha() -> u32"])
    );

    // The scanner strips the canonical root from named paths; a temp dir may sit behind a symlink.
    let alpha = workspace
        .path()
        .canonicalize()
        .expect("canonical root")
        .join("alpha.rs");
    std::fs::remove_file(&alpha).expect("delete alpha");
    let (flushed, _) = pool
        .hosted_rescan_until(
            workspace.path(),
            Some(vec![alpha.clone()]),
            false,
            false,
            false,
            &ScanCancel::default(),
        )
        .expect("the earlier pass removes alpha");
    assert_eq!(flushed.removed, 1, "{flushed:?}");
    let (nothing, _) = pool
        .hosted_rescan(workspace.path(), Some(vec![alpha]), false, false, true)
        .expect("the rescan finds it gone already");
    assert_eq!(nothing.removed, 0, "{nothing:?}");

    pool.serve_written(&shared.workspace, workspace.path(), false)
        .expect("serve the pool's map");
    let after = symbols(&shared, "alpha").await;
    assert_eq!(after["results"], serde_json::json!([]), "{after}");
}

/// A publisher that arrives while another holds the turn waits for it: its read of the file map
/// happens after the holder's swap, so the older read cannot be swapped in last.
#[test]
fn a_publisher_waits_for_the_publish_in_flight() {
    store::init_isolated_cache();
    let pool = std::sync::Arc::new(WorkspacePool::new(DEFAULT_HOT_CAP));
    let workspace = workspace_with_sources();
    pool.rescan(workspace.path(), None, false, false, &ScanCancel::default())
        .expect("scan workspace");
    let entry = pool.get_or_open(workspace.path()).expect("open entry");
    let turn = entry.publish_turn();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let waiter = {
        let (pool, root) = (std::sync::Arc::clone(&pool), workspace.path().to_path_buf());
        std::thread::spawn(move || {
            let entry = pool.get_or_open(&root).expect("open entry");
            let _turn = entry.publish_turn();
            let _ = done_tx.send(());
        })
    };
    assert!(
        done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "a second publisher took the turn while the first held it"
    );
    drop(turn);
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the waiting publisher gets the turn once it is released");
    waiter.join().expect("waiter thread");
}
