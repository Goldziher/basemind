//! The parallel candidate walk and the unchanged-rescan shortcut it feeds.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::*;
use crate::config::ConfigV1;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};
use crate::testing::git_fixture::{commit, empty_repo};

type AfterList = fn(&[crate::source_tree::SourceEntry], &ScanCancel);

thread_local! {
    pub(super) static AFTER_LIST: std::cell::Cell<Option<AfterList>> = const { std::cell::Cell::new(None) };
}

#[test]
fn a_revision_candidate_walk_can_stop_after_inventory_completes() {
    let fixture = empty_repo();
    let root = fixture.path();
    commit(root, &[("lib.rs", b"fn fixture() {}\n")], "revision");
    let repo = std::sync::Arc::new(crate::git::Repo::discover(root).unwrap());
    let sha = repo.resolve_rev("HEAD").unwrap();
    let config = Config::with_defaults();
    let filters = filters_for(&config);
    let cancel = ScanCancel::new();
    AFTER_LIST.set(Some(|entries, cancel| {
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path.as_str(), Some("lib.rs"));
        cancel.cancel();
    }));
    let candidates = candidates_for_source(root, &config, &filters, &ScanSource::Rev { repo, sha }, &cancel)
        .expect("walk revision candidates");
    assert!(cancel.is_cancelled(), "the inventory hook must trip the token");
    assert!(candidates.is_none(), "projected the inventory after cancellation");
}

fn filters_for(config: &Config) -> Filters {
    Filters::build(config, Vec::new(), crate::scan_retrieval::Retrieval::none()).expect("filters")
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
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan")
}

/// A fixed instant far outside the racy window of any real clock, so a file stamped with it is
/// always recorded with its real mtime and no test depends on how fast the scan runs.
fn settled_stamp() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
}

/// Write `contents` to `file` and stamp it with `stamp`, whatever the clock says.
fn write_stamped(file: &Path, contents: &str, stamp: SystemTime) {
    std::fs::write(file, contents).expect("write");
    std::fs::File::options()
        .write(true)
        .open(file)
        .and_then(|f| f.set_modified(stamp))
        .expect("stamp mtime");
}

/// The files `read_working_tree` was asked to open under `root`, relative to it. `OPENED` is
/// process-wide, so callers compare snapshots taken for their own temporary root.
fn opened_under(root: &Path) -> Vec<String> {
    crate::scanner_file::OPENED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|path| path.strip_prefix(root).ok())
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// An untouched tree is reported unchanged on the second pass without re-extracting anything.
#[test]
fn an_unchanged_tree_is_skipped_on_rescan() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    write_stamped(&dir.path().join("a.rs"), "pub fn a() -> u32 { 1 }\n", settled_stamp());
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    rescan(dir.path(), &mut store);
    let opened_before = opened_under(dir.path());
    let report = rescan(dir.path(), &mut store);
    assert_eq!(report.stats.updated, 0);
    assert_eq!(report.stats.skipped_unchanged, 1);
    assert_eq!(
        opened_under(dir.path()),
        opened_before,
        "the unchanged rescan must not open a.rs"
    );
}

/// The rescan shortcut is a stat comparison: a same-size rewrite whose mtime is put back to the
/// indexed one is trusted as unchanged, because the stamp it was indexed under was settled. Only a
/// stamp inside the racy window is distrusted (see `a_stamp_inside_the_racy_window_is_recorded_unknown`).
#[test]
fn same_size_edit_with_restored_mtime_is_trusted_once_settled() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let file = dir.path().join("a.rs");
    write_stamped(&file, "pub fn a() -> u32 { 1 }\n", settled_stamp());
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    rescan(dir.path(), &mut store);
    let indexed = store.lookup("a.rs").expect("indexed");
    assert_ne!(indexed.mtime, 0, "a stamp far from the clock is recorded as read");
    let before = indexed.hash_hex.clone();

    write_stamped(&file, "pub fn a() -> u32 { 2 }\n", settled_stamp());
    let report = rescan(dir.path(), &mut store);
    assert_eq!(report.stats.updated, 0, "an equal mtime and size is trusted");
    assert_eq!(store.lookup("a.rs").expect("indexed").hash_hex, before);
}

/// A rewrite that changes the mtime is re-indexed even when the size is unchanged.
#[test]
fn same_size_edit_with_new_mtime_is_reindexed() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    let file = dir.path().join("a.rs");
    write_stamped(&file, "pub fn a() -> u32 { 1 }\n", settled_stamp());
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    rescan(dir.path(), &mut store);
    let before = store.lookup("a.rs").expect("indexed").hash_hex.clone();

    write_stamped(
        &file,
        "pub fn a() -> u32 { 2 }\n",
        settled_stamp() + Duration::from_secs(60),
    );
    let report = rescan(dir.path(), &mut store);
    assert_eq!(report.stats.updated, 1);
    assert_ne!(store.lookup("a.rs").expect("indexed").hash_hex, before);
}

/// A stamp taken within the racy window of the read is recorded as unknown (0), which the rescan
/// shortcut never trusts, so a same-tick edit cannot hide behind an equal mtime and size. Pure over
/// an injected clock, so it cannot flake on scan speed.
#[test]
fn a_stamp_inside_the_racy_window_is_recorded_unknown() {
    let now = 5_000_000_000_000_000_000_i64;
    let window = i64::try_from(crate::scanner_file::RACY_WINDOW_NANOS).expect("window fits");
    assert_eq!(crate::scanner_file::settled_mtime(now, now), 0);
    assert_eq!(crate::scanner_file::settled_mtime(now - window + 1, now), 0);
    assert_eq!(crate::scanner_file::settled_mtime(now + window - 1, now), 0);
    assert_eq!(crate::scanner_file::settled_mtime(now - window, now), now - window);
    assert_eq!(crate::scanner_file::settled_mtime(now + window, now), now + window);
}

/// A file whose name is not valid UTF-8 cannot be an index key; the walk leaves it out and counts it,
/// so the scan can say how many files it passed over instead of dropping them silently.
#[cfg(target_os = "linux")]
#[test]
fn the_walk_counts_files_whose_names_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().expect("tempdir");
    init_repo(dir.path());
    std::fs::write(dir.path().join("ok.rs"), "fn ok() {}\n").expect("write");
    let odd = std::ffi::OsStr::from_bytes(b"bad-\xff-name.rs");
    std::fs::write(dir.path().join(odd), "fn bad() {}\n").expect("write");

    let config = ConfigV1::with_defaults();
    let walked = walk_candidates(dir.path(), &config, &filters_for(&config), &ScanCancel::new()).expect("walk");
    assert_eq!(walked.keys, vec!["ok.rs".to_string()]);
    assert_eq!(walked.skipped_non_utf8, 1);
}
