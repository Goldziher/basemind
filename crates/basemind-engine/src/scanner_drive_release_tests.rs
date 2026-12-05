//! The allocator release at an extract epoch boundary: once per epoch that applied ops, never for
//! an epoch that queued nothing.

use std::cell::Cell;

use super::{StoreOp, finish_epoch, release_epoch_memory};
use crate::store::{FileEntry, Store, VIEW_WORKING, init_isolated_cache};

fn upsert(path: &str) -> StoreOp {
    StoreOp::Upsert(
        path.to_string(),
        FileEntry {
            hash_hex: "h".to_string(),
            language: "rust".to_string(),
            size_bytes: 1,
            mtime: 1,
            extract_epoch: 1,
            content_key: None,
            lines: 1,
            git_oid: None,
            chunk_stamp: None,
        },
    )
}

#[test]
fn the_release_runs_once_per_epoch_that_applied_ops_and_after_they_applied() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    let releases = Cell::new(0_usize);

    for epoch in 0..3 {
        let path = format!("e{epoch}.rs");
        finish_epoch(&mut store, vec![upsert(&path), upsert(&format!("x{epoch}.rs"))], || {
            releases.set(releases.get() + 1);
        });
        assert_eq!(releases.get(), epoch + 1, "one release per epoch, not per op");
        assert!(store.lookup(&path).is_some(), "the ops were applied before the release");
    }
}

#[test]
fn an_epoch_that_applied_nothing_releases_nothing() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    let releases = Cell::new(0_usize);

    finish_epoch(&mut store, Vec::new(), || releases.set(releases.get() + 1));

    assert_eq!(releases.get(), 0);
}

#[test]
fn the_epoch_release_returns_with_every_pool_worker_idle_or_busy() {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().expect("a pool");
    let workers = std::sync::atomic::AtomicUsize::new(0);

    release_epoch_memory(&pool);
    pool.broadcast(|_| workers.fetch_add(1, std::sync::atomic::Ordering::Relaxed));

    assert_eq!(
        workers.load(std::sync::atomic::Ordering::Relaxed),
        4,
        "the pool is still usable"
    );
}
