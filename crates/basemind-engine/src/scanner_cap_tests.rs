//! The scan-time workspace byte cap (issue #562, ADR-0061).

use crate::config::ConfigV1;
use crate::scanner::{EmbedMode, NullObserver, ScanReport, ScanSource, scan_with_observer_capped};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache, read_status_sidecar};
use crate::store_gc_workspace_cap::{WorkspaceCaps, workspace_usage};

const FILES: usize = 40;

/// A workspace of `FILES` small Rust files, indexed by nothing yet.
fn workspace() -> (tempfile::TempDir, Store) {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..FILES {
        std::fs::write(
            dir.path().join(format!("f{i}.rs")),
            format!("pub fn f{i}() -> u32 {{ {i} }}\npub struct S{i} {{ x: u32 }}\n"),
        )
        .expect("write");
    }
    let store = Store::open(dir.path(), VIEW_WORKING).expect("store");
    (dir, store)
}

fn scan_with(root: &std::path::Path, store: &mut Store, caps: WorkspaceCaps) -> ScanReport {
    scan_with_observer_capped(
        root,
        store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        &crate::scanner::ScanCancel::new(),
        &mut NullObserver,
        crate::scan_retrieval::Retrieval::none(),
        caps,
    )
    .expect("scan")
}

fn index_cap(bytes: u64) -> WorkspaceCaps {
    WorkspaceCaps {
        index_bytes: Some(bytes),
        vector_bytes: None,
    }
}

/// A cap a little above what the workspace already holds, so the pass may add a few files before it
/// trips. An empty group index is ~400 KiB on disk before the first row, so a fixed byte count
/// would trip before the first file on some machines.
fn room_for_a_few_files(store: &Store) -> u64 {
    workspace_usage(&store.basemind_dir).expect("usage").index_bytes + 2 * 1024
}

#[test]
fn a_byte_cap_below_the_fixture_ends_the_scan_partial_naming_the_cap() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    let report = scan_with(dir.path(), &mut store, index_cap(cap));

    assert!(report.cap_hit, "{report:?}");
    assert!(!report.cancelled, "a cap stop is not a caller cancel");
    assert!(report.stats.updated > 0, "some files must land before the cap trips");
    assert!(report.stats.updated < FILES, "the fixture must not fit the cap");

    let sidecar = read_status_sidecar(&store.basemind_dir).expect("the scan wrote its status");
    assert!(sidecar.partial);
    let summary = sidecar.degraded_summary().expect("a partial scan is degraded");
    assert!(summary.contains("workspace index cap"), "{summary}");
    assert!(
        summary.contains(&cap.to_string()),
        "the reason names the cap: {summary}"
    );
}

#[test]
fn a_raised_byte_cap_completes_without_re_extracting_the_files_the_cut_kept() {
    let (dir, mut store) = workspace();
    let cut_cap = room_for_a_few_files(&store);
    let cut = scan_with(dir.path(), &mut store, index_cap(cut_cap));
    assert!(cut.cap_hit);
    let indexed_by_the_cut = cut.stats.updated;

    let full = scan_with(dir.path(), &mut store, index_cap(64 * 1024 * 1024));
    assert!(!full.cap_hit, "{full:?}");
    assert_eq!(
        full.stats.skipped_unchanged, indexed_by_the_cut,
        "the files the cut indexed are reused, not re-extracted"
    );
    assert_eq!(
        full.stats.updated,
        FILES - indexed_by_the_cut,
        "only the files the cut left out are extracted"
    );
    assert_eq!(
        store.index.files.len(),
        FILES,
        "the raised-cap pass covers the workspace"
    );
}

#[test]
fn a_workspace_never_grows_past_its_byte_cap_by_more_than_one_flush_batch() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    let report = scan_with(dir.path(), &mut store, index_cap(cap));
    assert!(report.cap_hit);

    let usage = workspace_usage(&store.basemind_dir).expect("usage");
    assert!(usage.index_bytes > 0, "the pass wrote something");
    assert!(
        usage.index_bytes <= cap + crate::scanner_index_batch::INDEX_COMMIT_BATCH_BYTES,
        "index grew to {} bytes for a {cap}-byte cap, beyond one flush batch",
        usage.index_bytes
    );
}

#[test]
fn without_a_byte_cap_the_scan_indexes_everything_and_cache_stats_report_no_caps() {
    let (dir, mut store) = workspace();
    let report = scan_with(dir.path(), &mut store, WorkspaceCaps::NONE);

    assert!(!report.cap_hit);
    assert_eq!(report.stats.updated, FILES);
    assert_eq!(store.index.files.len(), FILES);

    let stats = crate::store_cache_admin::cache_stats(&crate::data_root::DataRoot::current(), &store.basemind_dir)
        .expect("cache stats");
    assert_eq!(stats.workspace_caps, None, "no cap, so the report is unchanged");
    assert!(stats.views_bytes + stats.group_index_bytes > 0);
}

#[test]
fn a_cut_short_index_answers_with_the_partial_byte_cap_notice() {
    let (dir, mut store) = workspace();
    let cap = room_for_a_few_files(&store);
    assert!(scan_with(dir.path(), &mut store, index_cap(cap)).cap_hit);

    let sidecar = read_status_sidecar(&store.basemind_dir).expect("status sidecar");
    let notice = crate::engine::types::LifecycleNotice::for_scan_status(Some(&sidecar))
        .expect("a cut-short index carries the partial notice on every read");
    assert_eq!(notice.state, "index_rebuilding");
    assert!(
        notice.retry,
        "the caller must retry once the index covers the workspace"
    );
}

#[test]
fn a_byte_cap_charges_index_bytes_and_never_trips_without_one() {
    let (dir, mut store) = workspace();
    let base = room_for_a_few_files(&store);
    let cap = crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, index_cap(base)).expect("a cap");
    assert!(!cap.is_hit());
    cap.charge_index(1024);
    assert_eq!(cap.charged_index_bytes(), 1024);
    assert!(!cap.is_hit(), "1024 of the 2048 bytes of room is within the cap");
    cap.charge_index(2048);
    assert!(cap.is_hit(), "the charged bytes pass the room left under the cap");
    assert!(
        cap.reason()
            .is_some_and(|reason| reason.contains("workspace index cap"))
    );

    assert!(
        crate::scanner_cap::ScanCap::with_caps(&store.basemind_dir, WorkspaceCaps::NONE).is_none(),
        "no cap means no ledger, no measurement and no per-file cost"
    );
    let _ = (dir, &mut store);
}
