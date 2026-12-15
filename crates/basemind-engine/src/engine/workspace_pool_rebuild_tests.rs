//! A workspace whose index was wiped under a populated file map: queued for, and repaired by, a full
//! rebuild.

use super::*;
use crate::index::view::IndexView;

/// Drop the group index of `root`, leaving `index.msgpack` intact: the state a partition revision
/// bump leaves behind (an empty, recreated index over a populated file map).
fn wipe_fjall(root: &std::path::Path) {
    let dir = crate::store_layout::group_index_path_in(&crate::store_layout::group_index_dir(root));
    std::fs::remove_dir_all(dir).expect("remove fjall dir");
}

#[test]
fn a_workspace_opened_over_a_wiped_index_is_marked_and_rebuilt_by_the_next_rescan() {
    store::init_isolated_cache();
    let ws = super::tests::workspace_with_sources();
    {
        let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
        pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
            .expect("initial scan");
    }
    wipe_fjall(ws.path());

    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let entry = pool.get_or_open(ws.path()).expect("open");
    assert!(
        entry.rebuild_pending(),
        "an empty index over a populated file map must be queued for a full rebuild"
    );
    let status = store::read_status_sidecar(&entry.store.lock().expect("store").basemind_dir).expect("sidecar");
    assert!(
        status.is_degraded(),
        "admin status must read degraded while the rebuild is owed"
    );

    // An incremental request still runs full while the rebuild is pending.
    let alpha = vec![PathBuf::from("alpha.rs")];
    let (stats, cancelled) = pool
        .rescan(ws.path(), Some(alpha), false, false, &ScanCancel::default())
        .expect("rescan");
    assert!(!cancelled);
    assert_eq!(stats.updated, 2, "both files are re-extracted into the empty index");
    assert_eq!(
        stats.escalated_to_full,
        Some(store::FullScanReason::RebuildPending),
        "the response says why named paths became a full pass"
    );
    assert!(!entry.rebuild_pending());
    let repopulated = pool
        .with_workspace(ws.path(), |s| {
            !s.index_db.as_ref().expect("index").view().symbols_index_is_empty() && !s.index_rebuild_needed
        })
        .expect("workspace");
    assert!(repopulated, "the fjall index holds symbols again");
}

#[test]
fn a_populated_workspace_with_an_intact_index_is_not_queued_for_rebuild() {
    store::init_isolated_cache();
    let ws = super::tests::workspace_with_sources();
    {
        let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
        pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
            .expect("initial scan");
    }
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    let entry = pool.get_or_open(ws.path()).expect("open");
    assert!(!entry.rebuild_pending());
}

#[test]
fn named_paths_on_a_healthy_index_scan_only_those_paths_and_report_no_escalation() {
    store::init_isolated_cache();
    let ws = super::tests::workspace_with_sources();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("initial scan");

    let (stats, cancelled) = pool
        .rescan(
            ws.path(),
            Some(vec![PathBuf::from("alpha.rs")]),
            false,
            false,
            &ScanCancel::default(),
        )
        .expect("rescan");

    assert!(!cancelled);
    assert_eq!(stats.escalated_to_full, None);
    assert!(
        stats.scanned <= 1,
        "only the named path was looked at: {}",
        stats.scanned
    );
}

/// Blobs owed a verification (a scan that never finished, or one its client's timeout cancelled)
/// do not widen named paths into a whole-tree pass: that pass was cancelled in its turn, the request
/// stayed, and every later named rescan of a large tree ran full again. The named path is scanned
/// alone, and the request waits for the next whole-tree pass, which withdraws it.
#[test]
fn named_paths_over_unverified_blobs_scan_only_those_paths_and_keep_the_request() {
    store::init_isolated_cache();
    let ws = super::tests::workspace_with_sources();
    let pool = WorkspacePool::new(DEFAULT_HOT_CAP);
    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("initial scan");
    let basemind_dir = pool
        .with_workspace(ws.path(), |s| s.basemind_dir.clone())
        .expect("workspace");
    std::fs::write(basemind_dir.join(crate::scan_evidence::VERIFY_BLOBS_FILE), b"").expect("request a verify");

    let (stats, cancelled) = pool
        .rescan(
            ws.path(),
            Some(vec![PathBuf::from("alpha.rs")]),
            false,
            false,
            &ScanCancel::default(),
        )
        .expect("rescan");

    assert!(!cancelled);
    assert_eq!(stats.escalated_to_full, None, "the named path was not widened");
    assert!(
        stats.scanned <= 1,
        "only the named path was looked at: {}",
        stats.scanned
    );
    assert!(
        crate::scan_evidence::blobs_need_verifying(&basemind_dir),
        "a scan of named paths does not withdraw a request only a whole-tree pass answers"
    );

    pool.rescan(ws.path(), None, false, false, &ScanCancel::default())
        .expect("whole-tree rescan");
    assert!(!crate::scan_evidence::blobs_need_verifying(&basemind_dir));
}

#[test]
fn a_scan_waiting_on_another_scan_of_its_workspace_reports_busy_at_the_bound() {
    store::init_isolated_cache();
    let ws = super::tests::workspace_with_sources();
    let pool = WorkspacePool::with_config(PoolConfig::default().with_scan_wait(Duration::from_millis(50)));
    let entry = pool.get_or_open(ws.path()).expect("open");
    let _other_scan = entry.store.lock().expect("store");

    let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::default());

    assert!(
        matches!(&outcome, Err(WorkspacePoolError::Busy { waiting_on, .. }) if waiting_on.contains("another scan")),
        "{outcome:?}"
    );
}

#[test]
fn a_scan_waiting_on_the_blob_sweep_reports_busy_and_stops_when_cancelled() {
    store::init_isolated_cache();
    let ws = super::tests::workspace_with_sources();
    let pool = WorkspacePool::with_config(PoolConfig::default().with_scan_wait(Duration::from_millis(50)));
    let gate = pool.blob_gc_gate();
    let _sweeping = gate.try_sweep(Duration::ZERO).expect("nothing is scanning");

    let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::default());
    assert!(
        matches!(&outcome, Err(WorkspacePoolError::Busy { waiting_on, .. }) if waiting_on.contains("sweep")),
        "{outcome:?}"
    );

    let cancel = ScanCancel::default();
    cancel.cancel();
    let (_, cancelled) = pool
        .rescan(ws.path(), None, false, false, &cancel)
        .expect("a cancelled wait is a cancelled pass, not an error");
    assert!(cancelled);
}
