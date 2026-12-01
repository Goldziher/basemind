#![cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]

use super::*;
use crate::config::FootprintKeyword;
use crate::intel::model::FileResolvedRefs;
use crate::intel::resolve::resolve_file;
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

const BIG: &str = "import os\n\ndef big(a, b):\n    total = a + b\n    for i in range(total):\n        total += len(os.sep) + i\n    return total\n";
const SMALL: &str = "def small(x):\n    y = x\n    return y\n";

/// No ceiling to wait out: the footprint of the test process must not decide what is warmed.
const NO_CEILING: MaxFootprint = MaxFootprint::Keyword(FootprintKeyword::Off);

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Store,
}

fn fixture() -> Fixture {
    init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    let store = Store::open(&root, VIEW_WORKING).expect("open store");
    Fixture { _tmp: tmp, root, store }
}

/// The content hash the extractor would have recorded for `source`.
fn hash_of(source: &str) -> String {
    crate::hashing::hex(&crate::hashing::hash_bytes(source.as_bytes()))
}

/// Write `source` as `rel` and return its hash. The blob cache is content-addressed and shared by
/// every test in the process, so each source carries a `marker` no sibling test uses.
fn write(fx: &Fixture, rel: &str, source: &str, marker: &str) -> (String, String) {
    let source = format!("{source}# {marker}\n");
    std::fs::write(fx.root.join(rel), &source).expect("write source");
    (hash_of(&source), source)
}

fn start_warmer(fx: &Fixture, cancel: &ScanCancel) -> ResolveWarmer {
    ResolveWarmer::start(&fx.root, &fx.store, true, NO_CEILING, 3, cancel).expect("a warmer")
}

/// What resolving `source` as `rel` yields once stamped with the key the pass uses.
fn expected(root: &Path, rel: &str, hash_hex: &str, source: &str) -> FileResolvedRefs {
    let abs = root.join(rel);
    let mut refs = resolve_file("python", &abs, source.as_bytes(), true);
    CacheKey::new(hash_hex, "python", true, abs.extension().and_then(|ext| ext.to_str())).stamp(&mut refs);
    refs
}

#[test]
fn warmed_facts_are_exactly_what_the_pass_would_have_stored() {
    let fx = fixture();
    let files = [
        ("big.py", write(&fx, "big.py", BIG, "stream-equal-big")),
        ("small.py", write(&fx, "small.py", SMALL, "stream-equal-small")),
    ];
    let warmer = start_warmer(&fx, &ScanCancel::new());

    for (rel, (hash_hex, _)) in &files {
        warmer.offer(rel, hash_hex, "python");
    }
    let report = warmer.finish();

    assert_eq!(
        (report.offered, report.warmed, report.skipped, report.dropped),
        (2, 2, 0, 0)
    );
    for (rel, (hash_hex, source)) in &files {
        let stored = fx.store.read_resolved_by_hex(hash_hex).expect("readable blob");
        assert_eq!(stored, Some(expected(&fx.root, rel, hash_hex, source)), "{rel}");
    }
}

#[test]
fn a_file_offered_twice_resolves_once_and_the_second_is_a_cache_hit() {
    let fx = fixture();
    let (hash_hex, _) = write(&fx, "a.py", BIG, "stream-twice");
    let warmer = start_warmer(&fx, &ScanCancel::new());

    warmer.offer("a.py", &hash_hex, "python");
    let first = warmer.finish();
    let again = start_warmer(&fx, &ScanCancel::new());
    again.offer("a.py", &hash_hex, "python");
    let second = again.finish();

    assert_eq!((first.warmed, first.cached), (1, 0));
    assert_eq!((second.warmed, second.cached), (0, 1));
}

#[test]
fn a_file_edited_after_extraction_is_left_to_the_pass() {
    let fx = fixture();
    let (stale_hash, _) = write(&fx, "edited.py", SMALL, "stream-edited-before");
    write(&fx, "edited.py", BIG, "stream-edited-after");
    let warmer = start_warmer(&fx, &ScanCancel::new());

    warmer.offer("edited.py", &stale_hash, "python");
    let report = warmer.finish();

    assert_eq!((report.warmed, report.skipped), (0, 1));
    assert_eq!(
        fx.store.read_resolved_by_hex(&stale_hash).expect("readable"),
        None,
        "facts of the new bytes must not be stored under the old hash"
    );
}

#[test]
fn a_cancelled_scan_does_no_warm_up_work() {
    let fx = fixture();
    let (hash_hex, _) = write(&fx, "cancelled.py", BIG, "stream-cancelled");
    let cancel = ScanCancel::new();
    cancel.cancel();
    let warmer = start_warmer(&fx, &cancel);

    warmer.offer("cancelled.py", &hash_hex, "python");
    let report = warmer.finish();

    assert_eq!((report.offered, report.warmed), (1, 0));
    assert_eq!(fx.store.read_resolved_by_hex(&hash_hex).expect("readable"), None);
}

#[test]
fn a_file_with_no_resolution_engine_is_not_queued() {
    let fx = fixture();
    let warmer = start_warmer(&fx, &ScanCancel::new());

    warmer.offer("notes.zzz", &hash_of("x"), "no-such-language");
    let report = warmer.finish();

    assert_eq!(report, WarmReport::default());
}

#[test]
fn a_missing_file_is_skipped_without_stopping_the_queue() {
    let fx = fixture();
    let (hash_hex, _) = write(&fx, "kept.py", SMALL, "stream-missing-kept");
    let gone = hash_of("never written");
    let warmer = start_warmer(&fx, &ScanCancel::new());

    warmer.offer("gone.py", &gone, "python");
    warmer.offer("kept.py", &hash_hex, "python");
    let report = warmer.finish();

    assert_eq!((report.warmed, report.skipped), (1, 1));
}

#[test]
fn the_warm_up_thread_count_follows_the_scan_pool() {
    assert_eq!(warm_threads(1), 1);
    assert_eq!(warm_threads(2), 1);
    assert_eq!(warm_threads(18), 6);
}
