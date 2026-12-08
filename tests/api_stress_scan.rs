//! Stress of the public scan and store API with no CLI and no MCP: odd roots, concurrent openers
//! and scanners, scans cancelled at a seeded point, and damaged cache files. Every test is
//! deterministic (fixed seeds, no wall-clock assertions) and small.

mod api_stress_common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use api_stress_common::*;
use basemind::api::{EmbedMode, ErrorKind, ScanCancel, Store, VIEW_WORKING};

const RETRY_BUDGET: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------------------------
// (a) open, scan, query and drop on odd roots
// ---------------------------------------------------------------------------------------------

#[test]
fn an_empty_directory_scans_to_an_empty_index_and_then_indexes_what_appears() {
    init();
    let dir = tempfile::tempdir().unwrap();

    if let Ok(report) = no_panic("scan of an empty directory", || scan_once(dir.path())) {
        assert_eq!(report.stats.updated, 0, "an empty directory has nothing to index");
        assert!(!report.cancelled);
    }
    let store = no_panic("open of an empty directory", || Store::open(dir.path(), VIEW_WORKING)).unwrap();
    assert!(store.lookup("m0.rs").is_none());
    drop(store);

    write_corpus(dir.path(), 2);
    assert_eq!(files_seen(&scan_ok(dir.path())), 2);
}

#[cfg(unix)]
#[test]
fn a_read_only_directory_is_scanned_without_writing_into_it() {
    use std::os::unix::fs::PermissionsExt;

    init();
    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), 3);
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let writable_anyway = std::fs::write(dir.path().join("probe"), b"").is_ok();

    let outcome = caught(|| scan_once(dir.path()));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    if writable_anyway {
        std::fs::remove_file(dir.path().join("probe")).unwrap();
        return;
    }

    let outcome = outcome.expect("a scan of a read-only directory must not panic");
    match outcome {
        Ok(report) => assert_eq!(files_seen(&report), 3),
        Err(error) => assert!(!error.to_string().is_empty(), "a refusal names its reason"),
    }
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        3,
        "nothing is written into the scanned directory"
    );
}

#[test]
fn a_directory_deleted_during_a_scan_never_panics_and_the_next_scan_prunes_it() {
    init();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    write_corpus(&root, 200);

    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(2));
            let _ = std::fs::remove_dir_all(&root);
        });
        no_panic("a scan racing the deletion of its root", || scan_once(&root)).ok();
    });
    no_panic("a scan of a vanished root", || scan_once(&root)).ok();

    std::fs::create_dir_all(&root).unwrap();
    write_corpus(&root, 5);
    assert_eq!(files_seen(&scan_ok(&root)), 5);
    let store = Store::open(&root, VIEW_WORKING).unwrap();
    for index in 5..200 {
        assert!(
            store.lookup(format!("m{index}.rs")).is_none(),
            "m{index}.rs is gone and is pruned from the index"
        );
    }
}

#[test]
fn a_path_that_is_a_file_is_refused_or_scanned_but_never_panics() {
    init();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lone.rs");
    std::fs::write(&file, corpus_text(0, false)).unwrap();

    no_panic("scan of a file path", || scan_once(&file)).ok();
    no_panic("store open of a file path", || Store::open(&file, VIEW_WORKING)).ok();
    let engine = process_engine();
    no_panic("workspace open of a file path", || open_workspace(&engine, &file, true)).ok();
}

#[test]
fn trailing_slashes_and_parent_components_in_the_root_do_not_panic() {
    init();
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    write_corpus(&sub, 3);

    let spellings = [
        PathBuf::from(format!("{}/", sub.display())),
        PathBuf::from(format!("{}//", sub.display())),
        sub.join("..").join("sub"),
        sub.join("."),
    ];
    for spelling in &spellings {
        if let Ok(report) = no_panic(&format!("scan of {}", spelling.display()), || scan_once(spelling)) {
            assert_eq!(
                files_seen(&report),
                3,
                "{} lists the same three files",
                spelling.display()
            );
        }
    }
}

/// Index keys are UTF-8 strings, so a file whose name is not valid UTF-8 is left out (`rel_str` in
/// `scanner_candidates.rs`). The scan must still finish and index its neighbours.
#[cfg(unix)]
#[test]
fn a_non_utf8_file_name_is_left_out_and_does_not_fail_the_scan() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    init();
    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), 2);
    let odd = dir.path().join(OsStr::from_bytes(b"caf\xe9.rs"));
    if std::fs::write(&odd, corpus_text(7, false)).is_err() {
        return;
    }

    let report = scan_ok(dir.path());
    assert_eq!(files_seen(&report), 2, "the two files with valid names");
    let store = Store::open(dir.path(), VIEW_WORKING).unwrap();
    assert!(store.lookup(&b"caf\xe9.rs"[..]).is_none());
    assert!(store.lookup(&b"m0.rs"[..]).is_some());
}

#[cfg(unix)]
#[test]
fn a_symlink_loop_is_not_followed_and_does_not_hang_the_scan() {
    use std::os::unix::fs::symlink;

    init();
    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), 3);
    symlink(dir.path().join("loop_b"), dir.path().join("loop_a")).unwrap();
    symlink(dir.path().join("loop_a"), dir.path().join("loop_b")).unwrap();
    symlink(".", dir.path().join("self")).unwrap();

    let report = no_panic("scan over a symlink loop", || scan_ok(dir.path()));
    assert_eq!(files_seen(&report), 3);
    assert_eq!(report.stats.extract_failed, 0);
}

// ---------------------------------------------------------------------------------------------
// (c) concurrency
// ---------------------------------------------------------------------------------------------

#[test]
fn a_second_store_open_while_the_first_lives_is_lock_contention_and_then_succeeds() {
    init();
    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), 2);
    scan_ok(dir.path());

    let (opened_tx, opened_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let first_root = dir.path().to_path_buf();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let store = Store::open(&first_root, VIEW_WORKING).expect("the first open");
            opened_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(store);
        });
        opened_rx.recv().unwrap();
        match no_panic("the second open", || Store::open(dir.path(), VIEW_WORKING)) {
            Err(error) => assert!(error.is_lock_contention(), "contention, not damage: {error}"),
            Ok(_) => panic!("two writers hold one store"),
        }
        release_tx.send(()).unwrap();
    });
    Store::open(dir.path(), VIEW_WORKING).expect("the lock is released with the first store");
}

#[test]
fn two_threads_opening_one_workspace_never_panic_and_the_loser_is_a_clean_error() {
    init();
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    write_corpus(dir.path(), 3);
    let engine = process_engine();

    let barrier = std::sync::Barrier::new(2);
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    let opened = no_panic("a concurrent workspace open", || {
                        open_workspace(&engine, dir.path(), true)
                    });
                    std::thread::sleep(Duration::from_millis(50));
                    opened.map(drop)
                })
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).collect()
    });
    assert!(outcomes.iter().any(Result::is_ok), "one of the two opens wins");
    for outcome in outcomes.iter().filter_map(|outcome| outcome.as_ref().err()) {
        assert!(
            matches!(outcome.kind(), ErrorKind::Busy | ErrorKind::Unavailable),
            "the loser reports contention, not an internal failure: {outcome}"
        );
    }
    open_workspace(&engine, dir.path(), false).expect("the workspace opens again once both dropped");
}

#[test]
fn eight_concurrent_scans_converge_on_the_index_of_a_clean_scan() {
    init();
    let clean = tempfile::tempdir().unwrap();
    write_corpus(clean.path(), CORPUS_FILES);
    scan_ok(clean.path());
    let expected = fingerprint(clean.path(), CORPUS_FILES);

    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), CORPUS_FILES);
    let completed = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let started = Instant::now();
                loop {
                    match no_panic("a concurrent scan", || scan_once(dir.path())) {
                        Ok(report) => {
                            assert!(!report.cancelled);
                            assert_eq!(report.stats.extract_failed, 0);
                            completed.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        Err(error) if is_contention(&error) && started.elapsed() < RETRY_BUDGET => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => panic!("a concurrent scan failed for a reason other than contention: {error}"),
                    }
                }
            });
        }
    });
    assert_eq!(completed.load(Ordering::Relaxed), 8);

    let last = scan_ok(dir.path());
    assert_eq!(last.stats.updated, 0, "the index was already complete");
    assert_eq!(files_seen(&last), CORPUS_FILES);
    assert_eq!(fingerprint(dir.path(), CORPUS_FILES), expected);
}

#[test]
fn queries_run_while_the_workspace_rescans_and_none_panics() {
    init();
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    write_corpus(dir.path(), CORPUS_FILES);
    let engine = process_engine();
    let workspace = open_workspace(&engine, dir.path(), true).expect("open and index");

    let queries = [
        serde_json::json!({"op": "code_symbols", "params": {"name": "f1"}}),
        serde_json::json!({"op": "code_outline", "params": {"path": "m0.rs"}}),
        serde_json::json!({"op": "code_grep", "params": {"pattern": "g1"}}),
        serde_json::json!({"op": "find_files", "params": {"query": "m1"}}),
        serde_json::json!({"op": "index_status", "params": {}}),
        serde_json::json!({"op": "code_refs", "params": {"name": "g2"}}),
    ];
    let done = AtomicBool::new(false);
    let answered = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    for query in &queries {
                        let outcome = caught(|| call_json(&workspace, query));
                        let outcome = outcome.unwrap_or_else(|message| panic!("{query} panicked: {message}"));
                        assert!(outcome.is_ok(), "the query parses: {query}");
                        answered.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
        scope.spawn(|| {
            for round in 0..3 {
                std::fs::write(dir.path().join("m0.rs"), corpus_text(0, round % 2 == 0)).unwrap();
                no_panic("a rescan under query load", || {
                    workspace.rescan(None, EmbedMode::Inline, false).expect("rescan");
                });
            }
            done.store(true, Ordering::Release);
        });
    });
    assert!(
        answered.load(Ordering::Relaxed) > 0,
        "the readers ran during the rescans"
    );

    let found = call_json(
        &workspace,
        &serde_json::json!({"op": "code_symbols", "params": {"name": "extra_v2_0"}}),
    )
    .unwrap()
    .expect("code_symbols after the rescans");
    assert!(
        serde_json::to_string(&found).unwrap().contains("m0.rs"),
        "the last rescan (round 2 writes the second version) is visible to queries"
    );
}

#[test]
fn a_scan_cancelled_at_a_seeded_point_then_rescanned_equals_a_clean_scan() {
    init();
    const FILES: usize = 80;
    let clean = tempfile::tempdir().unwrap();
    write_corpus(clean.path(), FILES);
    let clean_report = scan_ok(clean.path());
    assert_eq!(files_seen(&clean_report), FILES);
    let expected = fingerprint(clean.path(), FILES);

    let mut seed = Seeded(0x9E37_79B9_7F4A_7C15);
    for round in 0..5 {
        let delay = Duration::from_micros(100 + seed.next() % 20_000);
        let dir = tempfile::tempdir().unwrap();
        write_corpus(dir.path(), FILES);

        let cancel = ScanCancel::new();
        let partial = std::thread::scope(|scope| {
            let trip = cancel.clone();
            scope.spawn(move || {
                std::thread::sleep(delay);
                trip.cancel();
            });
            no_panic("a scan cancelled mid-flight", || scan_with(dir.path(), &cancel))
        });
        let partial = partial.unwrap_or_else(|error| panic!("round {round}: a cancelled scan is Ok: {error}"));
        assert_eq!(partial.stats.removed, 0, "round {round}: a partial pass prunes nothing");

        let finished = scan_ok(dir.path());
        assert!(!finished.cancelled, "round {round}");
        assert_eq!(
            files_seen(&finished),
            FILES,
            "round {round}: the rescan sees every file"
        );
        assert_eq!(finished.stats.removed, 0, "round {round}");
        assert_eq!(finished.stats.extract_failed, 0, "round {round}");
        assert_eq!(finished.stats.skipped_no_lang, clean_report.stats.skipped_no_lang);
        assert_eq!(
            fingerprint(dir.path(), FILES),
            expected,
            "round {round}: same answers as a clean scan"
        );

        let settled = scan_ok(dir.path());
        assert_eq!(settled.stats.updated, 0, "round {round}: nothing left to do");
    }
}

#[test]
fn a_scan_whose_token_is_already_cancelled_reports_cancelled_and_indexes_nothing_wrong() {
    init();
    let dir = tempfile::tempdir().unwrap();
    write_corpus(dir.path(), 10);
    let cancel = ScanCancel::new();
    cancel.cancel();

    let report = scan_with(dir.path(), &cancel).expect("a cancelled scan is not an error");
    assert!(report.cancelled);
    assert_eq!(report.stats.removed, 0);

    assert_eq!(files_seen(&scan_ok(dir.path())), 10);
}

#[test]
fn cancelling_a_child_token_leaves_its_parent_running() {
    let parent = ScanCancel::new();
    let child = parent.child();
    child.cancel();
    assert!(child.is_cancelled());
    assert!(!parent.is_cancelled());
    let other = parent.child();
    parent.cancel();
    assert!(other.is_cancelled(), "a parent's cancel reaches every child");
}

// ---------------------------------------------------------------------------------------------
// (d) torn-write recovery
// ---------------------------------------------------------------------------------------------

fn files_below(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !name.contains("fjall") {
                files_below(&path, out);
            }
        } else if !name.contains("lock") {
            out.push(path);
        }
    }
}

/// Every file a damage test may tear: the blobs of the corpus files and the per-workspace state.
fn damageable(root: &Path, files: usize) -> Vec<PathBuf> {
    let store = Store::open(root, VIEW_WORKING).unwrap();
    let mut found = Vec::new();
    files_below(store.basemind_dir(), &mut found);
    for index in 0..files {
        if let Some(entry) = store.lookup(format!("m{index}.rs")) {
            let blob = store.blob_path_fm_hex(&entry.hash_hex);
            if blob.is_file() {
                found.push(blob);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn tear(path: &Path, mode: usize) {
    let length = std::fs::metadata(path).unwrap().len();
    match mode {
        0 => std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(length / 2)
            .unwrap(),
        1 => std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(0)
            .unwrap(),
        2 => std::fs::write(path, vec![0u8; length as usize]).unwrap(),
        _ => std::fs::write(path, vec![0xFFu8; length as usize]).unwrap(),
    }
}

const TORN_FILES: usize = 6;

#[test]
fn a_torn_cache_file_is_repaired_by_a_named_rescan() {
    init();
    let clean = tempfile::tempdir().unwrap();
    write_corpus(clean.path(), TORN_FILES);
    write_second_version(clean.path());
    scan_ok(clean.path());
    let expected = fingerprint(clean.path(), TORN_FILES);

    let mut seed = Seeded(0xDEAD_BEEF_CAFE_F00D);
    for mode in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        write_corpus(dir.path(), TORN_FILES);
        salt_corpus(dir.path(), TORN_FILES, &format!("torn-a-{mode}"));
        scan_ok(dir.path());
        let candidates = damageable(dir.path(), TORN_FILES);
        assert!(!candidates.is_empty(), "a scan leaves cache files to tear");
        let victim = &candidates[(seed.next() % candidates.len() as u64) as usize];
        tear(victim, mode);

        write_second_version(dir.path());
        let repaired = no_panic(
            &format!("scan after tearing {} (mode {mode})", victim.display()),
            || scan_once(dir.path()),
        )
        .unwrap_or_else(|error| panic!("scan after tearing {} (mode {mode}): {error}", victim.display()));
        assert!(!repaired.cancelled);

        // A full scan trusts the cache entry of a file that did not change; a named rescan reads it.
        rescan_named(dir.path(), TORN_FILES)
            .unwrap_or_else(|error| panic!("rescan after tearing {} (mode {mode}): {error}", victim.display()));
        let settled = scan_ok(dir.path());
        assert_eq!(settled.stats.updated, 0, "mode {mode}: {} settles", victim.display());
        assert_eq!(
            fingerprint(dir.path(), TORN_FILES),
            expected,
            "mode {mode}: the index answers as a clean scan does after tearing {}",
            victim.display()
        );
    }
}

#[test]
fn a_torn_cache_file_never_panics_a_scan_or_a_query_even_when_no_source_changed() {
    init();
    let mut seed = Seeded(0x0123_4567_89AB_CDEF);
    for mode in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        write_corpus(dir.path(), TORN_FILES);
        salt_corpus(dir.path(), TORN_FILES, &format!("torn-b-{mode}"));
        scan_ok(dir.path());
        let candidates = damageable(dir.path(), TORN_FILES);
        let victim = &candidates[(seed.next() % candidates.len() as u64) as usize];
        tear(victim, mode);

        for pass in 0..2 {
            let label = format!("pass {pass} after tearing {} (mode {mode})", victim.display());
            let report = no_panic(&label, || scan_once(dir.path()))
                .unwrap_or_else(|error| panic!("{label}: the scan must repair or set the file aside: {error}"));
            assert!(!report.cancelled, "{label}");
        }
        let store = Store::open(dir.path(), VIEW_WORKING).unwrap();
        for index in 0..TORN_FILES {
            let name = format!("m{index}.rs");
            no_panic(&format!("outline of {name} after tearing {}", victim.display()), || {
                basemind::query::file_outline(&store, name.as_str()).ok()
            });
            assert!(store.lookup(name.as_str()).is_some(), "{name} stays indexed");
        }
    }
}
