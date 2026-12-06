//! The store changes the absorb pass queues: what they weigh, when the queue is full, and that a
//! drive which applies them every chunk ends exactly where one that applies them once does.

use std::collections::BTreeMap;

use super::{
    CollectObserver, DriveCtx, DriveGovernor, DriveOutcome, MAX_QUEUED_OP_BYTES, ScanDrive, StoreOp, apply_store_ops,
    drive_scan_governed, overlapped_items,
};
use crate::backpressure::FootprintGate;
use crate::chunk_drive::OVERLAP_DEPTH;
use crate::config::{Config, ConfigV1};
use crate::scanner::{EmbedMode, ScanCancel, ScanSource, ScanStats};
use crate::scanner_file::scanner_pool;
use crate::scanner_filter::Filters;
use crate::store::{FileEntry, Store, VIEW_WORKING, init_isolated_cache};

const MB: u64 = 1024 * 1024;
const FILES: usize = 300;
/// The governor's chunk: several chunks (and so several epochs at a tiny bound) over `FILES`.
const CHUNK_ITEMS: usize = 20;

fn config() -> Config {
    let mut config = ConfigV1::with_defaults();
    config.documents.exclude = Vec::new();
    config.documents.embed = false;
    config.code_search.embed = false;
    config
}

fn entry(hash: &str) -> FileEntry {
    FileEntry {
        hash_hex: hash.to_string(),
        language: "rust".to_string(),
        size_bytes: 10,
        mtime: 1,
        extract_epoch: 1,
        content_key: None,
        lines: 1,
        git_oid: None,
        chunk_stamp: None,
    }
}

#[test]
fn an_upsert_weighs_its_own_size_and_the_strings_it_owns() {
    let op = StoreOp::Upsert("src/a.rs".to_string(), entry("abcd"));
    assert_eq!(
        op.weight(),
        std::mem::size_of::<StoreOp>() + "src/a.rs".len() + "abcd".len() + "rust".len()
    );
}

#[test]
fn the_queue_is_full_exactly_when_its_weight_reaches_the_bound() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    let mut stats = ScanStats::default();
    let mut observer = CollectObserver::new();
    let mut ctx = DriveCtx {
        store: &store,
        stats: &mut stats,
        observer: &mut observer,
        out: DriveOutcome::default(),
        ops: Vec::new(),
        op_bytes: 0,
        warmer: None,
    };
    let weight = StoreOp::Upsert("f0.rs".to_string(), entry("h")).weight();
    let bound = weight * 3;

    for index in 0..2 {
        ctx.queue(StoreOp::Upsert(format!("f{index}.rs"), entry("h")));
        assert!(!ctx.queue_is_full(bound), "{} ops are under the bound", index + 1);
    }
    ctx.queue(StoreOp::Upsert("f2.rs".to_string(), entry("h")));

    assert!(ctx.queue_is_full(bound));
    assert_eq!(ctx.ops.len(), 3);
    assert_eq!(ctx.op_bytes, bound);
    assert!(!ctx.queue_is_full(bound + 1));
}

#[test]
fn queued_ops_apply_in_the_order_they_were_queued() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");

    apply_store_ops(
        &mut store,
        vec![
            StoreOp::Upsert("a.rs".to_string(), entry("first")),
            StoreOp::Upsert("b.rs".to_string(), entry("other")),
            StoreOp::Upsert("a.rs".to_string(), entry("second")),
        ],
    );

    assert_eq!(store.lookup("a.rs").map(|e| e.hash_hex.as_str()), Some("second"));
    assert_eq!(store.lookup("b.rs").map(|e| e.hash_hex.as_str()), Some("other"));
}

#[test]
fn an_overlapped_chunk_is_a_share_of_the_governors_chunk_and_never_empty() {
    assert_eq!(overlapped_items(1152), 1152 / OVERLAP_DEPTH);
    assert_eq!(overlapped_items(1), 1);
    assert_eq!(overlapped_items(0), 1);
}

/// The file map a drive of `FILES` files left, with the queue bound at `max_queued_op_bytes`.
fn driven_file_map(max_queued_op_bytes: usize) -> (BTreeMap<String, (String, u64)>, usize, usize) {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let candidates: Vec<String> = (0..FILES)
        .map(|index| format!("dir{}/f{index}.rs", index % 7))
        .collect();
    for (index, rel) in candidates.iter().enumerate() {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, format!("pub fn f{index}() -> usize {{ {index} }}\n")).expect("write");
    }
    let config = config();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    let filters = Filters::build(&config, Vec::new(), crate::scan_retrieval::Retrieval::none()).expect("filters");
    let source = ScanSource::WorkingTree;
    let scope = crate::scanner_flush::derive_scope(root, &source);
    let cancel = ScanCancel::new();
    let drive = ScanDrive {
        root,
        filters: &filters,
        source: &source,
        config: &config,
        scope: &scope,
        embed: EmbedMode::Deferred,
        cancel: &cancel,
        events: Default::default(),
        warmer: None,
    };
    let pool = scanner_pool(config.resources.scan_threads).expect("pool");
    let sampler: fn() -> Option<u64> = || Some(MB);
    let governor = DriveGovernor::with_gate(
        FootprintGate::with_sampler(4096, sampler),
        CHUNK_ITEMS,
        pool.current_num_threads(),
    );
    let mut stats = ScanStats::default();
    let mut observer = CollectObserver::new();
    let outcome = drive_scan_governed(
        &drive,
        &candidates,
        &mut store,
        &mut stats,
        &mut observer,
        governor,
        &pool,
        max_queued_op_bytes,
    )
    .expect("drive");
    let files = candidates
        .iter()
        .map(|rel| {
            let entry = store.lookup(rel).unwrap_or_else(|| panic!("{rel} is in the file map"));
            (rel.clone(), (entry.hash_hex.clone(), entry.size_bytes))
        })
        .collect();
    (files, stats.scanned, outcome.seen.len())
}

#[test]
fn applying_the_queue_every_chunk_ends_where_applying_it_once_does() {
    let once = driven_file_map(usize::MAX);
    let every_chunk = driven_file_map(1);
    let default_bound = driven_file_map(MAX_QUEUED_OP_BYTES);

    assert_eq!(once.0.len(), FILES);
    assert_eq!((once.1, once.2), (FILES, FILES));
    assert_eq!(every_chunk, once);
    assert_eq!(default_bound, once);
}
