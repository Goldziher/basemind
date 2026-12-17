//! The filesystem cost of a warm rescan (#594). Blob writes without a rename are covered in
//! `store_blob_write_tests` (#596).

use super::tests::{full_scan, one_file_repo};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};
use crate::store_blob_layout::counters;

const FILES: usize = 24;

fn many_file_repo() -> tempfile::TempDir {
    let dir = one_file_repo();
    for n in 0..FILES {
        let source = format!("pub fn warm_rescan_io_{n}() -> u32 {{ {n} }}\n");
        std::fs::write(dir.path().join(format!("f{n}.rs")), source).expect("write");
    }
    dir
}

/// A rescan that changes nothing confirms every file from the file map and the presence cache: no
/// blob is probed on the filesystem, no blob is written, and every blob stays byte-identical.
#[test]
fn a_warm_rescan_probes_no_blob_and_writes_none() {
    init_isolated_cache();
    let dir = many_file_repo();
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    let cold = full_scan(dir.path(), &mut store);
    assert!(cold.stats.updated >= FILES, "the first scan extracted every file");
    let blobs: Vec<_> = (0..FILES)
        .map(|n| {
            let hash = store.lookup(format!("f{n}.rs")).expect("entry").hash_hex.clone();
            let path = store.blob_path_fm_hex(&hash);
            let bytes = std::fs::read(&path).expect("blob");
            let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).expect("mtime");
            (path, bytes, mtime)
        })
        .collect();
    let probes = store.blob_presence.filesystem_probes();
    let _ = counters::take();

    let report = full_scan(dir.path(), &mut store);

    assert_eq!(report.stats.updated, 0, "nothing was extracted");
    assert!(
        report.stats.skipped_unchanged >= FILES,
        "every file was confirmed unchanged"
    );
    let extra = store.blob_presence.filesystem_probes() - probes;
    assert!(
        extra <= 2,
        "probes do not scale with the {FILES} files a rescan confirms, saw {extra} more"
    );
    let (layout_probes, renames) = counters::take();
    assert_eq!(
        layout_probes, 0,
        "no layout probe on the scan thread (the rescan reads no blob)"
    );
    assert!(
        renames <= 8,
        "renames do not scale with the {FILES} unchanged files, saw {renames}"
    );
    for (path, bytes, mtime) in blobs {
        assert_eq!(std::fs::read(&path).expect("blob"), bytes, "blob untouched");
        assert_eq!(
            std::fs::metadata(&path).and_then(|m| m.modified()).expect("mtime"),
            mtime,
            "blob not rewritten"
        );
    }
}

/// A new process (a fresh presence cache) lists each blob bucket once rather than probing each
/// blob: a rescan makes far fewer probes than there are files.
#[test]
fn a_rescan_by_a_fresh_cache_lists_buckets_instead_of_probing_blobs() {
    init_isolated_cache();
    let dir = many_file_repo();
    {
        let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
        full_scan(dir.path(), &mut store);
    }
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("reopen");
    store.blob_presence.invalidate();
    let probes = store.blob_presence.filesystem_probes();

    full_scan(dir.path(), &mut store);

    let extra = store.blob_presence.filesystem_probes() - probes;
    assert!(
        extra <= 2,
        "present blobs are found in a listing, not probed, saw {extra} probes"
    );
    assert!(store.blob_presence.listings_read() >= 1, "buckets were listed");
}
