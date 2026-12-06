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

/// The size every offer here claims: far under every default bound.
const SIZE: u64 = 1024;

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
    ResolveWarmer::start(
        &fx.root,
        &fx.store,
        true,
        NO_CEILING,
        3,
        cancel,
        &crate::events::Sink::process_default(),
    )
    .expect("a warmer")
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
        warmer.offer(rel, hash_hex, "python", SIZE);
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

    warmer.offer("a.py", &hash_hex, "python", SIZE);
    let first = warmer.finish();
    let again = start_warmer(&fx, &ScanCancel::new());
    again.offer("a.py", &hash_hex, "python", SIZE);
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

    warmer.offer("edited.py", &stale_hash, "python", SIZE);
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

    warmer.offer("cancelled.py", &hash_hex, "python", SIZE);
    let report = warmer.finish();

    assert_eq!((report.offered, report.warmed), (1, 0));
    assert_eq!(fx.store.read_resolved_by_hex(&hash_hex).expect("readable"), None);
}

#[test]
fn a_file_with_no_resolution_engine_is_not_queued() {
    let fx = fixture();
    let warmer = start_warmer(&fx, &ScanCancel::new());

    warmer.offer("notes.zzz", &hash_of("x"), "no-such-language", SIZE);
    let report = warmer.finish();

    assert_eq!(report, WarmReport::default());
}

#[test]
fn a_missing_file_is_skipped_without_stopping_the_queue() {
    let fx = fixture();
    let (hash_hex, _) = write(&fx, "kept.py", SMALL, "stream-missing-kept");
    let gone = hash_of("never written");
    let warmer = start_warmer(&fx, &ScanCancel::new());

    warmer.offer("gone.py", &gone, "python", SIZE);
    warmer.offer("kept.py", &hash_hex, "python", SIZE);
    let report = warmer.finish();

    assert_eq!((report.warmed, report.skipped), (1, 1));
}

#[test]
fn the_warm_up_thread_count_follows_the_scan_pool() {
    assert_eq!(warm_threads(1), 1);
    assert_eq!(warm_threads(2), 1);
    assert_eq!(warm_threads(18), 6);
}

fn start_limited(fx: &Fixture, limits: WarmLimits) -> ResolveWarmer {
    ResolveWarmer::start_with(
        &fx.root,
        &fx.store,
        true,
        NO_CEILING,
        3,
        &ScanCancel::new(),
        &crate::events::Sink::process_default(),
        limits,
    )
    .expect("a warmer")
}

#[test]
fn a_file_over_the_size_cap_is_left_to_the_pass() {
    let fx = fixture();
    let (hash_hex, source) = write(&fx, "big.py", BIG, "stream-over-cap");
    let size = source.len() as u64;
    let warmer = start_limited(
        &fx,
        WarmLimits {
            max_file_bytes: size - 1,
            ..WarmLimits::DEFAULT
        },
    );

    warmer.offer("big.py", &hash_hex, "python", size);
    let report = warmer.finish();

    assert_eq!(
        (report.offered, report.skipped, report.warmed, report.dropped),
        (1, 1, 0, 0)
    );
    assert_eq!(fx.store.read_resolved_by_hex(&hash_hex).expect("readable"), None);
}

#[test]
fn a_file_at_the_size_cap_is_warmed() {
    let fx = fixture();
    let (hash_hex, source) = write(&fx, "edge.py", SMALL, "stream-at-cap");
    let size = source.len() as u64;
    let warmer = start_limited(
        &fx,
        WarmLimits {
            max_file_bytes: size,
            ..WarmLimits::DEFAULT
        },
    );

    warmer.offer("edge.py", &hash_hex, "python", size);

    assert_eq!(warmer.finish().warmed, 1);
}

#[test]
fn a_queue_with_no_byte_room_drops_every_offer_and_holds_no_bytes() {
    let fx = fixture();
    let (hash_hex, source) = write(&fx, "full.py", SMALL, "stream-queue-full");
    let warmer = start_limited(
        &fx,
        WarmLimits {
            queue_bytes: 0,
            ..WarmLimits::DEFAULT
        },
    );

    for _ in 0..3 {
        warmer.offer("full.py", &hash_hex, "python", source.len() as u64);
    }
    assert_eq!(warmer.shared.queued.get(), 0, "a dropped offer counts no queued bytes");
    let report = warmer.finish();

    assert_eq!((report.offered, report.dropped, report.warmed), (3, 3, 0));
    assert_eq!(fx.store.read_resolved_by_hex(&hash_hex).expect("readable"), None);
}

#[test]
fn queued_bytes_return_to_zero_once_the_queue_is_drained() {
    let fx = fixture();
    let (hash_hex, source) = write(&fx, "drain.py", SMALL, "stream-drained");
    let warmer = start_warmer(&fx, &ScanCancel::new());
    let shared = warmer.shared.clone();

    warmer.offer("drain.py", &hash_hex, "python", source.len() as u64);
    warmer.finish();

    assert_eq!(shared.queued.get(), 0);
}

#[test]
fn a_wait_that_outlasts_the_ceiling_abandons_the_rest_of_the_queue() {
    let abandon = AtomicBool::new(false);
    let under = FootprintGate::with_sampler(100, || Some(0));
    let over = FootprintGate::with_sampler(100, || Some(u64::MAX))
        .with_timing(std::time::Duration::from_millis(1), std::time::Duration::from_millis(5));

    assert!(admitted(&under, &abandon));
    assert!(!abandon.load(Ordering::Relaxed), "an admitted file abandons nothing");
    assert!(!admitted(&over, &abandon));
    assert!(
        abandon.load(Ordering::Relaxed),
        "the first timed-out wait stops the warm-up"
    );
}

use std::cell::Cell;
use std::time::Duration;

/// A clock the test advances: sleeping moves it, and the resident set follows a script of
/// `(from_ms, bytes)` steps.
struct FakeEnv {
    now: Cell<u64>,
    steps: Vec<(u64, Option<u64>)>,
    sleeps: Cell<u32>,
    releases: Cell<u32>,
}

impl FakeEnv {
    fn new(steps: Vec<(u64, Option<u64>)>) -> Self {
        Self {
            now: Cell::new(0),
            steps,
            sleeps: Cell::new(0),
            releases: Cell::new(0),
        }
    }
}

impl HeadroomEnv for FakeEnv {
    fn rss(&self) -> Option<u64> {
        let now = self.now.get();
        self.steps
            .iter()
            .rev()
            .find(|(from, _)| *from <= now)
            .and_then(|(_, bytes)| *bytes)
    }

    fn now_ms(&self) -> u64 {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.set(self.sleeps.get() + 1);
        self.now
            .set(self.now.get() + u64::try_from(duration.as_millis()).unwrap());
    }

    fn release_memory(&self) {
        self.releases.set(self.releases.get() + 1);
    }
}

const CEILING: u64 = 1000;

#[test]
fn the_warm_ceiling_is_three_eighths_of_the_footprint_within_its_bounds() {
    assert_eq!(warm_rss_ceiling_bytes(0), WARM_RSS_CEILING_BYTES);
    assert_eq!(warm_rss_ceiling_bytes(8192), 3 << 30);
    assert_eq!(warm_rss_ceiling_bytes(4096), 1536 << 20);
    assert_eq!(warm_rss_ceiling_bytes(1), MIN_WARM_RSS_CEILING_BYTES);
    assert_eq!(warm_rss_ceiling_bytes(1 << 20), WARM_RSS_CEILING_BYTES);
    assert_eq!(warm_rss_ceiling_bytes(u64::MAX), WARM_RSS_CEILING_BYTES);
}

#[test]
fn a_job_under_the_ceiling_or_with_an_unreadable_resident_set_does_not_wait() {
    for steps in [vec![(0, Some(CEILING))], vec![(0, None)]] {
        let env = FakeEnv::new(steps);
        let (abandon, hold) = (AtomicBool::new(false), AtomicU64::new(0));
        assert!(wait_for_headroom(&env, CEILING, &abandon, &hold));
        assert_eq!(env.sleeps.get(), 0);
    }
}

#[test]
fn a_job_waits_until_the_resident_set_falls_under_the_ceiling() {
    let env = FakeEnv::new(vec![(0, Some(5000)), (50, Some(10))]);
    let (abandon, hold) = (AtomicBool::new(false), AtomicU64::new(0));
    assert!(wait_for_headroom(&env, CEILING, &abandon, &hold));
    assert_eq!(env.now.get(), 50, "five polls of ten milliseconds");
    assert_eq!(env.sleeps.get(), 5);
    assert_eq!(env.releases.get(), 5, "every poll hands freed pages back");
    assert_eq!(
        hold.load(Ordering::Relaxed),
        0,
        "a wait that succeeded holds nobody back"
    );
}

#[test]
fn a_wait_that_outlasts_the_limit_gives_up_and_holds_the_other_jobs() {
    let env = FakeEnv::new(vec![(0, Some(5000))]);
    let (abandon, hold) = (AtomicBool::new(false), AtomicU64::new(0));
    assert!(!wait_for_headroom(&env, CEILING, &abandon, &hold));
    assert_eq!(env.now.get(), 250, "the wait is the headroom limit, no longer");
    assert_eq!(hold.load(Ordering::Relaxed), 250 + WARM_HOLD_MS);

    let sleeps = env.sleeps.get();
    assert!(
        !wait_for_headroom(&env, CEILING, &abandon, &hold),
        "a held job is left to the pass"
    );
    assert_eq!(env.sleeps.get(), sleeps, "and does not wait");

    env.now.set(250 + WARM_HOLD_MS);
    assert!(
        !wait_for_headroom(&env, CEILING, &abandon, &hold),
        "the hold ends and the next job waits again"
    );
    assert!(env.sleeps.get() > sleeps);
}

#[test]
fn an_abandoned_warm_up_stops_waiting_at_once() {
    let env = FakeEnv::new(vec![(0, Some(5000))]);
    let (abandon, hold) = (AtomicBool::new(true), AtomicU64::new(0));
    assert!(!wait_for_headroom(&env, CEILING, &abandon, &hold));
    assert_eq!(env.sleeps.get(), 0);
}

#[test]
fn a_resident_set_reading_is_shared_until_it_is_old() {
    let cache = RssCache::new();
    let reads = Cell::new(0);
    let read = |bytes: Option<u64>| {
        reads.set(reads.get() + 1);
        bytes
    };
    assert_eq!(cache.get(100, || read(Some(7))), Some(7));
    assert_eq!(
        cache.get(100 + RSS_SHARE_MS - 1, || read(Some(8))),
        Some(7),
        "a young reading is reused"
    );
    assert_eq!(reads.get(), 1);
    assert_eq!(
        cache.get(100 + RSS_SHARE_MS, || read(Some(8))),
        Some(8),
        "an old one is read again"
    );
    assert_eq!(cache.get(200, || read(None)), None);
    assert_eq!(
        cache.get(201, || read(Some(9))),
        None,
        "an unreadable set is shared too"
    );
    assert_eq!(reads.get(), 3);
}

#[test]
fn at_time_zero_the_first_reading_is_taken_not_assumed() {
    let cache = RssCache::new();
    assert_eq!(cache.get(0, || Some(3)), Some(3));
    assert_eq!(cache.get(1, || Some(4)), Some(3));
}
