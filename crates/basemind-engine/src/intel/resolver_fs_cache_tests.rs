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
    let second = memo.get_or_probe(&beneath_file, probe).expect_err("still beneath a file");

    assert_eq!(first.kind(), io::ErrorKind::NotADirectory);
    assert_eq!(second.kind(), io::ErrorKind::NotFound);
    assert_eq!(memo.misses.load(Ordering::Relaxed), 1, "asked the file system once");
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
    assert!(memo.entries.load(Ordering::Relaxed) < 50, "later files are answered, not kept");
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
