//! Crash consistency of the public engine API: a scan cancelled part-way, then reopened and
//! rescanned, converges to the index an uninterrupted scan builds; and opening a store that cannot
//! be opened (already open, unwritable, deleted) returns a structured error instead of panicking.

use std::fs;
use std::path::Path;

use basemind::config::ConfigV1;
use basemind::scanner::{EmbedMode, FileResult, ScanCancel, ScanObserver, ScanSource, scan, scan_with_observer};
use basemind::store::{Store, StoreError, VIEW_WORKING};
use tempfile::TempDir;

const FILE_COUNT: usize = 12;

/// A git-initialised tree of `FILE_COUNT` small Rust files, each defining one distinct function.
fn seed_repo(root: &Path) {
    let status = basemind::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(root)
        .status()
        .expect("run git init");
    assert!(status.success(), "git init succeeds in {root:?}");
    for i in 0..FILE_COUNT {
        fs::write(
            root.join(format!("f{i:02}.rs")),
            format!("pub fn func_{i:02}() -> u32 {{ {i} }}\n"),
        )
        .unwrap();
    }
}

/// Trips `cancel` once `limit` files have been absorbed.
struct CancelAfter<'a> {
    seen: usize,
    limit: usize,
    cancel: &'a ScanCancel,
}

impl ScanObserver for CancelAfter<'_> {
    fn on_file(&mut self, _result: FileResult) {
        self.seen += 1;
        if self.seen >= self.limit {
            self.cancel.cancel();
        }
    }
}

fn run_scan(root: &Path, store: &mut Store) {
    let report = scan(
        root,
        store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        basemind::retrieval_wiring::backend(),
    )
    .expect("uninterrupted scan");
    assert!(!report.cancelled, "an untripped scan must not report cancellation");
}

fn run_cancelled_scan(root: &Path, store: &mut Store, limit: usize) {
    let cancel = ScanCancel::new();
    if limit == 0 {
        cancel.cancel();
    }
    let mut observer = CancelAfter {
        seen: 0,
        limit,
        cancel: &cancel,
    };
    scan_with_observer(
        root,
        store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        &cancel,
        &mut observer,
        basemind::retrieval_wiring::backend(),
    )
    .expect("a cancelled scan returns a report, not an error");
}

/// What a store answers about its files, independent of the workspace it lives in: the file map
/// rows and, per file, the symbol names the code map holds.
fn snapshot(store: &Store) -> Vec<(String, String, String, u64, Vec<String>)> {
    let mut rows: Vec<_> = store
        .index
        .files
        .iter()
        .map(|(path, entry)| {
            let path = path.to_string();
            let mut symbols: Vec<String> = basemind::query::file_outline(store, &path)
                .expect("indexed file has an outline")
                .symbols
                .iter()
                .map(|s| s.name.clone())
                .collect();
            symbols.sort();
            (
                path,
                entry.hash_hex.clone(),
                entry.language.clone(),
                entry.size_bytes,
                symbols,
            )
        })
        .collect();
    rows.sort();
    rows
}

fn reference_snapshot() -> Vec<(String, String, String, u64, Vec<String>)> {
    let dir = TempDir::new().unwrap();
    seed_repo(dir.path());
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open reference store");
    run_scan(dir.path(), &mut store);
    let rows = snapshot(&store);
    assert_eq!(rows.len(), FILE_COUNT, "the reference scan indexes every file");
    rows
}

#[test]
fn a_scan_cancelled_at_any_point_converges_after_reopen_and_rescan() {
    basemind::store::init_isolated_cache();
    let expected = reference_snapshot();

    for limit in [0, 1, 3, FILE_COUNT / 2, FILE_COUNT - 1] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        seed_repo(root);

        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        run_cancelled_scan(root, &mut store, limit);
        drop(store);

        let mut reopened = Store::open(root, VIEW_WORKING)
            .unwrap_or_else(|e| panic!("reopen after a scan cancelled at {limit} files: {e}"));
        run_scan(root, &mut reopened);
        assert_eq!(
            snapshot(&reopened),
            expected,
            "rescan after a cancel at {limit} files must equal the uninterrupted index"
        );
        drop(reopened);

        let mut again = Store::open(root, VIEW_WORKING).expect("reopen the converged store");
        assert_eq!(
            snapshot(&again),
            expected,
            "the converged index persists across a reopen"
        );
        run_scan(root, &mut again);
        assert_eq!(snapshot(&again), expected, "a further rescan changes nothing");
    }
}

#[test]
fn a_cancelled_scan_never_purges_files_it_did_not_reach() {
    basemind::store::init_isolated_cache();
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_repo(root);
    let mut store = Store::open(root, VIEW_WORKING).expect("open store");
    run_scan(root, &mut store);
    let expected = snapshot(&store);

    run_cancelled_scan(root, &mut store, 0);
    assert_eq!(
        snapshot(&store),
        expected,
        "a pre-cancelled rescan keeps every indexed file"
    );
}

#[test]
fn opening_an_already_open_store_returns_a_lock_error() {
    basemind::store::init_isolated_cache();
    let dir = TempDir::new().unwrap();
    seed_repo(dir.path());
    let first = Store::open(dir.path(), VIEW_WORKING).expect("first open");

    let err = Store::open(dir.path(), VIEW_WORKING)
        .err()
        .expect("a second open of a held store must fail");
    assert!(matches!(err, StoreError::Locked { .. }), "got {err:?}");
    assert!(err.is_lock_contention());
    assert!(!err.to_string().is_empty(), "the error carries a message");

    drop(first);
    Store::open(dir.path(), VIEW_WORKING).expect("open succeeds once the holder drops");
}

#[cfg(unix)]
#[test]
fn opening_a_store_whose_cache_directory_is_read_only_returns_an_error() {
    use std::os::unix::fs::PermissionsExt;

    basemind::store::init_isolated_cache();
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_repo(root);
    let cache = basemind::store::workspace_cache_dir(root);
    drop(Store::open(root, VIEW_WORKING).expect("first open creates the cache"));
    fs::remove_dir_all(cache.join(basemind::store::VIEWS_DIR)).unwrap();

    let original = fs::metadata(&cache).unwrap().permissions();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).unwrap();
    let writable_anyway = fs::write(cache.join("probe"), b"x").is_ok();
    let result = Store::open(root, VIEW_WORKING);
    fs::set_permissions(&cache, original).unwrap();

    if writable_anyway {
        return; // running as a user the permission bits do not bind (root): nothing to assert.
    }
    let err = result.err().expect("a read-only cache directory must fail the open");
    assert!(matches!(err, StoreError::Io { .. }), "got {err:?}");
    assert!(!err.to_string().is_empty());
}

#[test]
fn opening_a_store_on_a_deleted_directory_does_not_panic() {
    basemind::store::init_isolated_cache();
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("gone");
    fs::create_dir(&root).unwrap();
    seed_repo(&root);
    drop(Store::open(&root, VIEW_WORKING).expect("open before deletion"));
    fs::remove_dir_all(&root).unwrap();

    if let Err(err) = Store::open(&root, VIEW_WORKING) {
        assert!(!err.to_string().is_empty(), "the error carries a message");
    }
}

#[test]
fn scanning_a_root_deleted_after_open_returns_without_panicking() {
    basemind::store::init_isolated_cache();
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("gone");
    fs::create_dir(&root).unwrap();
    seed_repo(&root);
    let mut store = Store::open(&root, VIEW_WORKING).expect("open store");
    run_scan(&root, &mut store);
    fs::remove_dir_all(&root).unwrap();

    let outcome = scan(
        &root,
        &mut store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        basemind::retrieval_wiring::backend(),
    );
    if let Err(err) = outcome {
        assert!(!err.to_string().is_empty(), "the error carries a message");
    }
}
