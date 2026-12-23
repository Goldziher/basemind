//! The record of an open rows pass after a pass that ended gracefully: only a pass killed between
//! committing rows and writing the file map that lists them may leave it, since that record makes
//! the next pass enumerate every path of the index.

use crate::config::ConfigV1;
use crate::scanner::{EmbedMode, FileResult, ScanCancel, ScanObserver, ScanSource, scan_with_observer};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

/// Trips its token once the first file's result arrives: the pass then ends cancelled with that
/// file's rows committed.
struct CancelAfterFirstFile(ScanCancel);

impl ScanObserver for CancelAfterFirstFile {
    fn on_file(&mut self, _result: FileResult) {
        self.0.cancel();
    }
}

fn rows_may_be_unlisted(store: &Store) -> bool {
    store
        .index_db
        .as_ref()
        .expect("an index handle")
        .rows_may_be_unlisted()
        .expect("rows marker")
}

fn scanned_store(root: &std::path::Path) -> Store {
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    crate::scanner::scan(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a full scan");
    store
}

fn named_scan(root: &std::path::Path, store: &mut Store, cancel: &ScanCancel, observer: &mut dyn ScanObserver) {
    crate::scanner::scan_named_paths_with_observer(
        root,
        store,
        &ConfigV1::with_defaults(),
        &[root.join("alpha.rs")],
        EmbedMode::Deferred,
        cancel,
        observer,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a named scan");
}

#[test]
fn a_cancelled_named_pass_that_wrote_rows_does_not_leave_the_rows_pass_open() {
    init_isolated_cache();
    let dir = super::tests::one_file_repo();
    let root = dir.path();
    let mut store = scanned_store(root);
    assert!(!rows_may_be_unlisted(&store), "a finished full pass ends its record");

    std::fs::write(root.join("alpha.rs"), b"pub fn alpha() -> u32 { 2 }\n").expect("edit");
    let cancel = ScanCancel::new();
    let mut observer = CancelAfterFirstFile(cancel.clone());
    let report = crate::scanner::scan_named_paths_with_observer(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        &[root.join("alpha.rs")],
        EmbedMode::Deferred,
        &cancel,
        &mut observer,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a cancelled named scan");

    assert!(report.cancelled, "the pass was cancelled");
    assert_eq!(report.stats.updated, 1, "the pass wrote rows: {:?}", report.stats);
    assert!(
        !rows_may_be_unlisted(&store),
        "its flushed file map lists every row it committed, so the next named pass need not enumerate the index"
    );
}

#[test]
fn a_named_pass_after_a_cancelled_one_does_not_purge_the_index() {
    init_isolated_cache();
    let dir = super::tests::one_file_repo();
    let root = dir.path();
    let mut store = scanned_store(root);
    std::fs::write(root.join("alpha.rs"), super::tests::GHOST).expect("edit");
    let cancel = ScanCancel::new();
    named_scan(root, &mut store, &cancel.clone(), &mut CancelAfterFirstFile(cancel));

    // A row of a path no file map lists survives the next named pass iff that pass skipped the
    // purge: the record the cancelled pass left decides.
    let db = store.index_db.clone().expect("index");
    store.remove("alpha.rs");
    assert!(
        super::tests::holds_path_rows(&db, "alpha.rs"),
        "the unlisted path still has rows"
    );
    std::fs::write(root.join("beta.rs"), b"pub fn beta() -> u32 { 3 }\n").expect("write");
    crate::scanner::scan_named_paths_with_observer(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        &[root.join("beta.rs")],
        EmbedMode::Deferred,
        &ScanCancel::new(),
        &mut crate::scanner::NullObserver,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("the next named scan");
    assert!(
        super::tests::holds_path_rows(&db, "alpha.rs"),
        "no enumeration ran, so the unlisted rows were not looked for"
    );
}

#[test]
fn a_cancelled_full_pass_ends_its_record_unless_it_owed_the_purge() {
    init_isolated_cache();
    let dir = super::tests::one_file_repo();
    let root = dir.path();
    let mut store = scanned_store(root);

    let cancelled_full = |store: &mut Store| {
        let cancel = ScanCancel::new();
        cancel.cancel();
        scan_with_observer(
            root,
            store,
            &ConfigV1::with_defaults(),
            ScanSource::WorkingTree,
            EmbedMode::Deferred,
            &cancel,
            &mut crate::scanner::NullObserver,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("a cancelled full scan")
    };

    cancelled_full(&mut store);
    assert!(
        !rows_may_be_unlisted(&store),
        "a cancelled full pass that owed no purge leaves the record ended"
    );

    store
        .index_db
        .as_ref()
        .expect("index")
        .open_rows_pass()
        .expect("a killed pass");
    cancelled_full(&mut store);
    assert!(
        rows_may_be_unlisted(&store),
        "a cancelled full pass skips the purge it owed, so the record stays for the next pass"
    );
}

/// The record of a pass ends only after the file map that lists its rows is written: a flush whose
/// map write fails leaves the record open, so the next pass looks for the rows no map lists.
#[test]
fn a_flush_whose_file_map_write_fails_leaves_the_rows_pass_open() {
    init_isolated_cache();
    let dir = super::tests::one_file_repo();
    let root = dir.path();
    let mut store = scanned_store(root);
    assert!(!rows_may_be_unlisted(&store), "the scan ended its record");

    store
        .index_db
        .as_ref()
        .expect("index")
        .open_rows_pass()
        .expect("an open pass");
    let map = store.view_dir.join(crate::store::INDEX_FILE);
    std::fs::remove_file(&map).expect("remove the file map");
    std::fs::create_dir(&map).expect("a directory where the file map goes, so its write fails");

    store
        .flush_ending_rows_pass()
        .expect_err("the file map cannot be written");
    assert!(
        rows_may_be_unlisted(&store),
        "the record must stay open when the map that lists the rows is not durable"
    );
}
