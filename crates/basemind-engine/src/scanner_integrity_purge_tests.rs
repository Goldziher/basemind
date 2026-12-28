use super::*;

/// A deleted file leaves the file map only once its index rows are gone: dropped over rows that
/// stayed, no later scan would revisit it.
#[test]
fn a_deleted_file_stays_in_the_file_map_when_its_index_rows_could_not_be_removed() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    full_scan(root, &mut store);
    std::fs::remove_file(root.join("alpha.rs")).expect("delete");
    store.index_db.as_ref().expect("index").fault.inject_commit_failures(1);

    let failed = scan(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    );

    assert!(failed.is_err(), "the failed purge commit must fail the scan");
    assert!(store.lookup("alpha.rs").is_some(), "the entry stays while its rows do");

    let report = full_scan(root, &mut store);
    assert_eq!(report.stats.removed, 1, "the next scan purges it");
    assert!(store.lookup("alpha.rs").is_none());
    assert!(store.index_view().expect("index").symbols_index_is_empty());
}

fn stale_entries_on_disk(store: &Store) -> Vec<String> {
    let map = crate::store::read_index(&store.view_dir)
        .expect("read")
        .expect("file map");
    let mut stale: Vec<String> = ["alpha.rs", "beta.rs"]
        .into_iter()
        .filter(|rel| map.files.contains_key(bstr::BStr::new(rel.as_bytes())))
        .map(str::to_string)
        .collect();
    stale.sort();
    stale
}

/// One file whose purge fails must not stop the pass before the others are purged and the file map
/// is written: the map on disk then lists the failed file and not the purged one, and the scan
/// still fails.
#[test]
fn a_failed_purge_does_not_keep_the_other_removals_out_of_the_file_map() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    std::fs::write(root.join("beta.rs"), b"pub fn beta() -> u32 { 2 }\n").expect("write");
    std::fs::write(root.join("kept.rs"), b"pub fn kept() -> u32 { 3 }\n").expect("write");
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    full_scan(root, &mut store);
    assert_eq!(stale_entries_on_disk(&store).len(), 2);
    std::fs::remove_file(root.join("alpha.rs")).expect("delete");
    std::fs::remove_file(root.join("beta.rs")).expect("delete");
    store.index_db.as_ref().expect("index").fault.inject_commit_failures(1);

    let failed = scan(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    );

    assert!(failed.is_err(), "the failed purge still fails the scan");
    assert_eq!(
        stale_entries_on_disk(&store).len(),
        1,
        "the file map was written with the purged file gone and the failed one kept"
    );

    assert_eq!(
        full_scan(root, &mut store).stats.removed,
        1,
        "the next scan purges the other"
    );
    assert!(stale_entries_on_disk(&store).is_empty());
}

/// The same for an incremental scan of the deleted paths.
#[test]
fn a_failed_purge_in_an_incremental_scan_still_writes_the_file_map() {
    init_isolated_cache();
    let dir = one_file_repo();
    let root = dir.path();
    std::fs::write(root.join("beta.rs"), b"pub fn beta() -> u32 { 2 }\n").expect("write");
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    full_scan(root, &mut store);
    let gone = [root.join("alpha.rs"), root.join("beta.rs")];
    for path in &gone {
        std::fs::remove_file(path).expect("delete");
    }
    store.index_db.as_ref().expect("index").fault.inject_commit_failures(1);

    let failed = crate::scanner::scan_paths(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        &gone,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    );

    assert!(failed.is_err(), "the failed purge still fails the scan");
    assert_eq!(stale_entries_on_disk(&store).len(), 1);
}
