use std::cell::Cell;
use std::io;
use std::path::Path;

use super::*;

fn probe_counting<'a>(calls: &'a Cell<u32>, answer: u32) -> impl FnOnce() -> io::Result<u32> + 'a {
    move || {
        calls.set(calls.get() + 1);
        Ok(answer)
    }
}

#[test]
fn a_second_probe_of_a_path_is_served_without_a_file_system_call() {
    let memo: Memo<u32> = Memo::new(true);
    let calls = Cell::new(0);
    let path = Path::new("/repo/util/index.ts");

    let first = memo.get_or_probe(path, probe_counting(&calls, 7)).expect("first");
    let second = memo
        .get_or_probe(path, || panic!("the second probe must not reach the file system"))
        .expect("second");

    assert_eq!((first, second), (7, 7));
    assert_eq!(calls.get(), 1);
    assert_eq!(memo.misses.load(Ordering::Relaxed), 1);
}

#[test]
fn a_missing_path_is_remembered_as_missing() {
    let memo: Memo<u32> = Memo::new(true);
    let path = Path::new("/repo/absent.ts");

    let first = memo.get_or_probe(path, || Err(io::ErrorKind::NotFound.into()));
    let second = memo.get_or_probe(path, || panic!("a known absence must not be probed again"));

    assert_eq!(first.expect_err("absent").kind(), io::ErrorKind::NotFound);
    assert_eq!(second.expect_err("still absent").kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_path_beneath_a_regular_file_is_remembered_as_missing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("m0.ts"), "").expect("write");
    let beneath_file = tmp.path().join("m0.ts").join("tsconfig.json");
    let memo: Memo<bool> = Memo::new(true);
    let probe = || std::fs::metadata(&beneath_file).map(|meta| meta.is_file());

    let first = memo.get_or_probe(&beneath_file, probe).expect_err("beneath a file");
    let second = memo
        .get_or_probe(&beneath_file, probe)
        .expect_err("still beneath a file");

    // Unix reports a non-directory component; Windows reports the path as not found.
    assert!(
        matches!(first.kind(), io::ErrorKind::NotADirectory | io::ErrorKind::NotFound),
        "unexpected error kind {:?}",
        first.kind()
    );
    assert_eq!(second.kind(), io::ErrorKind::NotFound);
    assert_eq!(memo.misses.load(Ordering::Relaxed), 1, "asked the file system once");
}

#[test]
fn a_not_a_directory_probe_is_remembered_as_missing_on_every_platform() {
    let memo: Memo<u32> = Memo::new(true);
    let path = Path::new("/repo/m0.ts/tsconfig.json");

    let first = memo.get_or_probe(path, || Err(io::ErrorKind::NotADirectory.into()));
    let second = memo.get_or_probe(path, || panic!("a known absence must not be probed again"));

    assert_eq!(first.expect_err("beneath a file").kind(), io::ErrorKind::NotADirectory);
    assert_eq!(
        second.expect_err("still beneath a file").kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn an_error_other_than_not_found_is_not_remembered() {
    let memo: Memo<u32> = Memo::new(true);
    let calls = Cell::new(0);
    let path = Path::new("/repo/locked.ts");

    let denied = memo.get_or_probe(path, || {
        calls.set(calls.get() + 1);
        Err(io::ErrorKind::PermissionDenied.into())
    });
    let retried = memo.get_or_probe(path, probe_counting(&calls, 3));

    assert!(denied.is_err());
    assert_eq!(retried.expect("retried"), 3);
    assert_eq!(calls.get(), 2, "a transient fault must be asked again");
}

#[test]
fn a_disabled_memo_asks_every_time() {
    let memo: Memo<u32> = Memo::new(false);
    let calls = Cell::new(0);
    let path = Path::new("/repo/a.ts");

    for _ in 0..3 {
        memo.get_or_probe(path, probe_counting(&calls, 1)).expect("probe");
    }

    assert_eq!(calls.get(), 3);
}

#[test]
fn a_full_memo_still_answers_but_keeps_nothing_more() {
    let memo: Memo<u32> = Memo::with_cap(true, 2);
    let calls = Cell::new(0);
    for name in ["/a", "/b", "/c"] {
        memo.get_or_probe(Path::new(name), probe_counting(&calls, 1))
            .expect("probe");
    }
    assert_eq!(memo.entries.load(Ordering::Relaxed), 2);

    memo.get_or_probe(Path::new("/a"), || panic!("kept entry"))
        .expect("kept");
    memo.get_or_probe(Path::new("/c"), probe_counting(&calls, 1))
        .expect("not kept");
    assert_eq!(calls.get(), 4, "the third path was never kept, so it is probed again");
}

#[test]
fn concurrent_workers_agree_and_probe_a_path_at_most_once_each() {
    const WORKERS: usize = 8;
    let memo: Memo<u32> = Memo::new(true);
    let path = Path::new("/repo/shared.ts");
    let answers: Vec<u32> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..WORKERS)
            .map(|_| scope.spawn(|| memo.get_or_probe(path, || Ok(42)).expect("probe")))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker"))
            .collect()
    });

    assert!(answers.iter().all(|answer| *answer == 42));
    assert!(memo.misses.load(Ordering::Relaxed) <= WORKERS as u64);
    assert_eq!(memo.entries.load(Ordering::Relaxed), 1);
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn is_file_matches_path_is_file_and_is_probed_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.py"), "").expect("write");
    let cache = FsProbeCache::default();

    for _ in 0..3 {
        assert!(cache.is_file(&tmp.path().join("a.py")));
        assert!(!cache.is_file(&tmp.path().join("missing.py")));
        assert!(!cache.is_file(tmp.path()));
    }

    assert_eq!(cache.fs_calls(), 3, "one probe per distinct path");
}

#[test]
fn a_memo_stops_keeping_values_once_its_byte_budget_is_spent() {
    let memo: Memo<Vec<u8>> = Memo::with_caps(true, MAX_ENTRIES, 1000, |value| value.len());
    for index in 0..50 {
        let path = std::path::PathBuf::from(format!("/repo/file{index}.json"));
        memo.get_or_probe(&path, || Ok(vec![0u8; 100])).expect("probe");
    }

    let kept = memo.bytes.load(Ordering::Relaxed);
    assert!(kept <= 1000, "kept {kept} bytes over a 1000-byte budget");
    assert!(
        memo.entries.load(Ordering::Relaxed) < 50,
        "later files are answered, not kept"
    );
}

#[test]
fn a_value_larger_than_the_whole_budget_is_answered_but_never_kept() {
    let memo: Memo<Vec<u8>> = Memo::with_caps(true, MAX_ENTRIES, 1000, |value| value.len());
    let path = Path::new("/repo/huge.json");

    let answer = memo.get_or_probe(path, || Ok(vec![1u8; 5000])).expect("probe");

    assert_eq!(answer.len(), 5000);
    assert_eq!(memo.entries.load(Ordering::Relaxed), 0);
    assert_eq!(memo.bytes.load(Ordering::Relaxed), 0);
}

#[cfg(feature = "code-intel-stack")]
fn fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("lib/sub")).expect("dirs");
    std::fs::write(root.join("lib/index.ts"), "").expect("write");
    std::fs::write(root.join("lib/Mixed.ts"), "").expect("write");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("index.ts", root.join("lib/alias.ts")).expect("symlink");
        std::os::unix::fs::symlink("missing.ts", root.join("lib/dangling.ts")).expect("symlink");
        std::os::unix::fs::symlink("sub", root.join("lib/subdir")).expect("symlink");
    }
    tmp
}

#[cfg(feature = "code-intel-stack")]
const FIXTURE_CANDIDATES: [&str; 14] = [
    "lib/index.ts",
    "lib/index.tsx",
    "lib/sub",
    "lib/sub/",
    "lib/Mixed.ts",
    "lib/mixed.ts",
    "lib/MIXED.ts",
    "lib/alias.ts",
    "lib/dangling.ts",
    "lib/subdir",
    "lib/\u{e9}.ts",
    "lib/index.ts/inner.ts",
    "absent/index.ts",
    "lib",
];

#[cfg(feature = "code-intel-stack")]
#[test]
fn is_file_answers_match_a_cache_that_remembers_nothing() {
    let tmp = fixture();
    let cached = FsProbeCache::default();
    let reference = FsProbeCache::disabled();

    for candidate in FIXTURE_CANDIDATES {
        let path = tmp.path().join(candidate);
        assert_eq!(
            cached.is_file(&path),
            reference.is_file(&path),
            "{candidate}: the listing must answer as a stat does"
        );
    }
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn many_names_in_one_directory_cost_one_listing() {
    let tmp = fixture();
    let cache = FsProbeCache::default();

    for name in ["index.ts", "index.tsx", "index.js", "index.jsx", "index.mjs", "main.ts"] {
        cache.is_file(&tmp.path().join("lib").join(name));
    }

    assert_eq!(cache.listing_reads(), 1);
}

#[cfg(feature = "code-intel-stack")]
#[test]
fn a_cache_that_remembers_nothing_lists_nothing() {
    let tmp = fixture();
    let cache = FsProbeCache::disabled();

    cache.is_file(&tmp.path().join("lib/index.ts"));
    cache.is_file(&tmp.path().join("lib/index.tsx"));

    assert_eq!(cache.listing_reads(), 0);
}

#[cfg(feature = "code-intel-js")]
#[test]
fn a_name_the_listing_lacks_is_not_stated() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.ts"), "").expect("write");
    let cache = FsProbeCache::default();

    let absent = cache.metadata(&tmp.path().join("b.ts"), || panic!("an absent name needs no stat"));
    let absent_link = cache.symlink_metadata(&tmp.path().join("c.ts"), || panic!("an absent name needs no stat"));
    let under_missing_dir = cache.metadata(&tmp.path().join("nope/x.ts"), || panic!("no directory, no stat"));

    for result in [absent, absent_link, under_missing_dir] {
        assert_eq!(result.expect_err("absent").kind(), io::ErrorKind::NotFound);
    }
}

#[cfg(feature = "code-intel-js")]
#[test]
fn a_listed_name_is_still_stated() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.ts"), "").expect("write");
    let cache = FsProbeCache::default();
    let calls = Cell::new(0);

    let meta = cache
        .metadata(&tmp.path().join("a.ts"), || {
            calls.set(calls.get() + 1);
            std::fs::metadata(tmp.path().join("a.ts")).map(|_| oxc_resolver::FileMetadata::new(true, false, false))
        })
        .expect("present");

    assert!(meta.is_file());
    assert_eq!(calls.get(), 1);
}

#[cfg(feature = "code-intel-js")]
#[test]
fn a_manifest_is_parsed_once_and_a_bad_one_is_none() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("package.json"), r#"{"name":"x"}"#).expect("write");
    std::fs::write(tmp.path().join("bad.json"), "{").expect("write");
    let cache = FsProbeCache::default();

    let first = cache.manifest(&tmp.path().join("package.json")).expect("parsed");
    let second = cache.manifest(&tmp.path().join("package.json")).expect("memoised");

    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(first["name"], "x");
    assert!(cache.manifest(&tmp.path().join("bad.json")).is_none());
    assert!(cache.manifest(&tmp.path().join("missing.json")).is_none());
}

#[cfg(feature = "code-intel-js")]
#[test]
fn the_workspace_walk_is_shared_per_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let other = tempfile::tempdir().expect("tempdir");
    let cache = FsProbeCache::default();

    let first = cache.workspace(tmp.path());
    let second = cache.workspace(tmp.path());
    let elsewhere = cache.workspace(other.path());

    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert!(!std::sync::Arc::ptr_eq(&first, &elsewhere));
    let reference = FsProbeCache::disabled();
    assert!(!std::sync::Arc::ptr_eq(
        &reference.workspace(tmp.path()),
        &reference.workspace(tmp.path())
    ));
}

#[test]
fn memos_sharing_a_pool_stop_keeping_once_their_sum_passes_it() {
    // Each entry weighs ENTRY_OVERHEAD + the path's length (2) = 66 bytes; the pool holds three.
    let pool = SharedBytes::new(200);
    let first: Memo<u32> = Memo::new(true).pooled(&pool);
    let second: Memo<u32> = Memo::new(true).pooled(&pool);
    let calls = Cell::new(0);

    for (memo, path) in [(&first, "/a"), (&second, "/b"), (&first, "/c"), (&second, "/d")] {
        memo.get_or_probe(Path::new(path), probe_counting(&calls, 1))
            .expect("probe");
    }
    assert_eq!(pool.used(), 3 * 66, "the fourth entry would pass the pool");

    // The three kept answers are served from memory, the refused one asks again.
    let before = calls.get();
    for (memo, path) in [(&first, "/a"), (&second, "/b"), (&first, "/c")] {
        memo.get_or_probe(Path::new(path), probe_counting(&calls, 1))
            .expect("kept");
    }
    assert_eq!(calls.get(), before, "kept entries must not probe again");
    second
        .get_or_probe(Path::new("/d"), probe_counting(&calls, 1))
        .expect("refused entry still answers");
    assert_eq!(calls.get(), before + 1, "a refused entry is probed every time");
}

#[test]
fn a_cache_bounds_the_sum_of_its_memos_not_only_each_memo() {
    const {
        assert!(
            MAX_TOTAL_BYTES < 8 * MAX_BYTES,
            "the pool must be tighter than the memos added up"
        );
    }
    let pool = SharedBytes::new(100);
    assert!(pool.try_take(60));
    assert!(!pool.try_take(41), "a refused take must take nothing");
    assert_eq!(pool.used(), 60);
    pool.give_back(60);
    assert!(pool.try_take(100));
}

#[test]
fn concurrent_misses_never_keep_more_than_the_byte_budget() {
    let memo: Memo<Vec<u8>> = Memo::with_caps(true, MAX_ENTRIES, 1000, |value| value.len());
    std::thread::scope(|scope| {
        for worker in 0..8 {
            let memo = &memo;
            scope.spawn(move || {
                for index in 0..50 {
                    let path = std::path::PathBuf::from(format!("/repo/w{worker}/file{index}.json"));
                    memo.get_or_probe(&path, || Ok(vec![0u8; 100])).expect("probe");
                }
            });
        }
    });

    let kept = memo.bytes.load(Ordering::Relaxed);
    assert!(kept <= 1000, "kept {kept} bytes over a 1000-byte budget");
}

#[test]
fn a_listing_is_weighed_by_its_names() {
    let memo: Memo<Arc<DirListing>> = Memo::weighted(true, |listing| listing.heap_bytes());
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.ts"), "").expect("write");

    memo.get_or_probe(tmp.path(), || DirListing::read(tmp.path()).map(Arc::new))
        .expect("probe");

    let path_only = ENTRY_OVERHEAD + tmp.path().as_os_str().len();
    assert!(memo.bytes.load(Ordering::Relaxed) > path_only);
}
