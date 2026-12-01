//! The parallel candidate walk and the unchanged-rescan shortcut it feeds.

use std::path::Path;
use std::time::Duration;

use super::*;
use crate::config::ConfigV1;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

fn filters_for(config: &Config) -> Filters {
    Filters::build(config, Vec::new(), crate::scan_retrieval::Retrieval::inert()).expect("filters")
}

fn init_repo(dir: &Path) {
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(dir)
        .status()
        .expect("run git init");
    assert!(status.success());
}

/// More files than one flush batch, spread over nested directories, so several lanes each flush
/// more than once: every file must arrive exactly once.
#[test]
fn parallel_walk_yields_every_candidate_exactly_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let mut expected = Vec::new();
    for d in 0..40 {
        let sub = dir.path().join(format!("pkg{d}/src"));
        std::fs::create_dir_all(&sub).expect("mkdir");
        for f in 0..(WALK_FLUSH_BATCH / 10 + 5) {
            std::fs::write(sub.join(format!("f{f}.rs")), "fn f() {}\n").expect("write");
            expected.push(format!("pkg{d}/src/f{f}.rs"));
        }
    }
    expected.sort();
    assert!(expected.len() > WALK_FLUSH_BATCH);

    let config = ConfigV1::with_defaults();
    let walked = walk_candidates(dir.path(), &config, &filters_for(&config), &ScanCancel::new()).expect("walk");
    let mut keys = walked.keys;
    keys.sort();
    assert_eq!(keys, expected);
}

/// The ceiling still fails the walk when the files arrive from several lanes at once.
#[test]
fn parallel_walk_enforces_the_candidate_ceiling() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    for d in 0..8 {
        let sub = dir.path().join(format!("pkg{d}"));
        std::fs::create_dir_all(&sub).expect("mkdir");
        for f in 0..50 {
            std::fs::write(sub.join(format!("f{f}.rs")), "fn f() {}\n").expect("write");
        }
    }
    let mut config = ConfigV1::with_defaults();
    config.scan.max_candidates = 100;
    let err = walk_candidates(dir.path(), &config, &filters_for(&config), &ScanCancel::new())
        .err()
        .expect("400 files exceed a ceiling of 100");
    assert!(matches!(err, ScanError::TooManyCandidates { cap: 100, .. }), "{err}");
}

#[test]
fn a_cancelled_walk_returns_without_a_breach() {
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").expect("write");
    let cancel = ScanCancel::new();
    cancel.cancel();
    let config = ConfigV1::with_defaults();
    let walked = walk_candidates(dir.path(), &config, &filters_for(&config), &cancel).expect("walk");
    assert!(walked.listed.is_empty());
}

fn rescan(root: &Path, store: &mut Store) -> crate::scanner::ScanReport {
    scan(
        root,
        store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::inert(),
    )
    .expect("scan")
}

/// An untouched tree is reported unchanged on the second pass without re-extracting anything.
#[test]
fn an_unchanged_tree_is_skipped_on_rescan() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    std::fs::write(dir.path().join("a.rs"), "pub fn a() -> u32 { 1 }\n").expect("write");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    rescan(dir.path(), &mut store);
    // Let the stamp settle: a file written this instant is re-read once by design.
    std::thread::sleep(Duration::from_millis(50));
    rescan(dir.path(), &mut store);
    let report = rescan(dir.path(), &mut store);
    assert_eq!(report.stats.updated, 0);
    assert_eq!(report.stats.skipped_unchanged, 1);
}

/// A same-size rewrite whose mtime is put back to the indexed one cannot be seen by a stat, but a
/// file written within the clock's racy window is stamped "unknown" and re-read, so the edit is
/// still picked up.
#[test]
fn same_size_edit_with_restored_mtime_is_reindexed() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let file = dir.path().join("a.rs");
    std::fs::write(&file, "pub fn a() -> u32 { 1 }\n").expect("write");
    let stamped = std::fs::metadata(&file).expect("stat").modified().expect("mtime");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    rescan(dir.path(), &mut store);
    let before = store.lookup("a.rs").expect("indexed").hash_hex.clone();

    std::fs::write(&file, "pub fn a() -> u32 { 2 }\n").expect("rewrite");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|f| f.set_modified(stamped))
        .expect("restore mtime");
    let report = rescan(dir.path(), &mut store);
    assert_eq!(report.stats.updated, 1, "the edit is not hidden by an equal mtime and size");
    assert_ne!(store.lookup("a.rs").expect("indexed").hash_hex, before);
}
