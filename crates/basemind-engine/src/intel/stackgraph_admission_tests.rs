use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::Duration;

/// Upper bound a test waits for a concurrency condition; reached only when admission is broken.
const GUARD: Duration = Duration::from_secs(20);

#[test]
fn weighted_admission_lets_small_files_run_together() {
    const WORKERS: usize = 8;
    let admission = Admission::new(WORKERS * 10);
    let inside = AtomicUsize::new(0);
    let all_in = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..WORKERS)
            .map(|_| {
                scope.spawn(|| {
                    let _permit = admission.acquire(10);
                    inside.fetch_add(1, Relaxed);
                    let start = Instant::now();
                    while inside.load(Relaxed) < WORKERS && start.elapsed() < GUARD {
                        std::thread::yield_now();
                    }
                    inside.load(Relaxed) == WORKERS
                })
            })
            .collect();
        handles.into_iter().all(|h| h.join().expect("worker"))
    });
    assert!(all_in, "every worker must hold a permit at the same moment");
}

#[test]
fn files_beyond_the_budget_queue_instead_of_overlapping() {
    let admission = Admission::new(100);
    let first = admission.acquire(60);
    assert!(admission.try_acquire(60).is_none(), "60 + 60 exceeds the budget of 100");
    let second = admission.try_acquire(40).expect("60 + 40 fits exactly");
    drop(first);
    drop(second);
    assert!(admission.try_acquire(100).is_some(), "everything released");
}

#[test]
fn oversized_file_is_admitted_alone_and_never_deadlocks() {
    let admission = Admission::new(100);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let permit = admission.acquire(10_000_000);
            tx.send(permit.weight()).expect("send");
        });
        let weight = rx.recv_timeout(GUARD).expect("an oversized permit must be admitted");
        assert_eq!(weight, 100, "an oversized weight is clamped to the whole budget");
    });
    let big = admission.acquire(10_000_000);
    assert!(admission.try_acquire(1).is_none(), "an oversized file runs alone");
    drop(big);
    assert!(admission.try_acquire(1).is_some());
}

#[test]
fn a_queued_large_file_is_not_starved_by_later_small_ones() {
    let admission = Admission::new(100);
    let held = admission.acquire(50);
    let (queued_tx, queued_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            queued_tx.send(()).expect("send");
            let _large = admission.acquire(80);
            done_tx.send(()).expect("send");
        });
        queued_rx.recv_timeout(GUARD).expect("large waiter started");
        // Wait until the large file has taken its ticket and is parked behind `held`.
        let start = Instant::now();
        while admission.lock().next_ticket < 2 && start.elapsed() < GUARD {
            std::thread::yield_now();
        }
        assert!(
            admission.try_acquire(10).is_none(),
            "a small file must not pass a queued large one"
        );
        drop(held);
        done_rx
            .recv_timeout(GUARD)
            .expect("the large file is admitted once the budget frees");
    });
}

#[test]
fn waiting_is_accounted() {
    let admission = Admission::new(10);
    let held = admission.acquire(10);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            tx.send(()).expect("send");
            drop(admission.acquire(10));
        });
        rx.recv_timeout(GUARD).expect("started");
        let start = Instant::now();
        while admission.lock().next_ticket < 2 && start.elapsed() < GUARD {
            std::thread::yield_now();
        }
        drop(held);
    });
    assert!(admission.waited() > Duration::ZERO, "a parked acquire records its wait");
}

#[test]
fn budget_derives_from_the_footprint_with_a_floor() {
    assert_eq!(budget_for_footprint_mb(0), DEFAULT_BUDGET_BYTES);
    assert_eq!(budget_for_footprint_mb(8192), 2 << 30);
    assert_eq!(budget_for_footprint_mb(1), MIN_BUDGET_BYTES);
    assert_eq!(weight_for(MIN_WEIGHT_BYTES), MIN_WEIGHT_BYTES * BYTES_PER_SOURCE_BYTE);
}

#[test]
fn a_large_footprint_cannot_raise_the_budget_past_the_cap() {
    assert_eq!(budget_for_footprint_mb(16 * 1024), MAX_BUDGET_BYTES);
    assert_eq!(budget_for_footprint_mb(32 * 1024), MAX_BUDGET_BYTES);
    assert!(budget_for_footprint_mb(8192) < MAX_BUDGET_BYTES);
}

#[test]
fn the_cap_grows_with_a_footprint_past_thirty_two_gib() {
    assert_eq!(max_budget_bytes(0), MAX_BUDGET_BYTES);
    assert_eq!(max_budget_bytes(32 * 1024), MAX_BUDGET_BYTES);
    assert_eq!(max_budget_bytes(64 * 1024), 8 << 30);
    assert_eq!(budget_for_footprint_mb(64 * 1024), 8 << 30);
    assert!(
        budget_for_footprint_mb(u64::MAX) >= MAX_BUDGET_BYTES,
        "an absurd footprint saturates, never wraps"
    );
}

#[test]
fn tiny_files_weigh_the_floor() {
    assert_eq!(weight_for(0), MIN_WEIGHT_BYTES);
    assert_eq!(weight_for(10), MIN_WEIGHT_BYTES);
    assert_eq!(weight_for(usize::MAX), usize::MAX);
}

#[test]
fn the_floor_caps_concurrency_at_budget_over_floor() {
    let admission = Admission::new(3 * MIN_WEIGHT_BYTES);
    let _a = admission.acquire(weight_for(1));
    let _b = admission.acquire(weight_for(100));
    let _c = admission.acquire(weight_for(1));
    assert!(
        admission.try_acquire(weight_for(1)).is_none(),
        "a fourth tiny file exceeds the budget"
    );
}

#[test]
fn a_file_heavier_than_the_floor_still_binds_the_budget() {
    let admission = Admission::new(2 * MIN_WEIGHT_BYTES);
    let _big = admission.acquire(weight_for(MIN_WEIGHT_BYTES / BYTES_PER_SOURCE_BYTE * 3 / 2));
    assert!(admission.try_acquire(weight_for(1)).is_none());
}

#[test]
fn a_budget_below_the_floor_admits_one_build_at_a_time_without_deadlock() {
    let admission = Admission::new(MIN_WEIGHT_BYTES / 4);
    let first = admission.acquire(weight_for(1));
    assert_eq!(
        first.weight(),
        MIN_WEIGHT_BYTES / 4,
        "the floor is clamped to the budget"
    );
    assert!(admission.try_acquire(weight_for(1)).is_none());
    drop(first);
    assert!(admission.try_acquire(weight_for(1)).is_some());
}

const MB: u64 = 1 << 20;

/// The reading the one test that moves it drives; the others use fixed readers, so parallel tests
/// never share a value.
static FALLING_FOOTPRINT: AtomicU64 = AtomicU64::new(0);

fn falling_footprint() -> Option<u64> {
    Some(FALLING_FOOTPRINT.load(Relaxed))
}

fn huge_footprint() -> Option<u64> {
    Some(100 * MB)
}

fn gated(budget: usize, ceiling: u64, reader: fn() -> Option<u64>) -> Admission {
    let admission = Admission::with_footprint_reader(budget, reader);
    admission.set_footprint_ceiling(ceiling);
    admission
}

#[test]
fn ceiling_derives_two_thirds_of_the_footprint_and_zero_means_no_gate() {
    assert_eq!(admit_ceiling_for_footprint_mb(0), 0);
    assert_eq!(admit_ceiling_for_footprint_mb(12 * 1024), 8 * 1024 * MB);
    assert_eq!(admit_ceiling_for_footprint_mb(u64::MAX), u64::MAX / 3);
}

#[test]
fn a_build_waits_while_the_footprint_is_over_the_ceiling_and_runs_once_it_falls() {
    let admission = gated(100, 8 * MB, falling_footprint);
    FALLING_FOOTPRINT.store(9 * MB, Relaxed);
    let held = admission.acquire(10);
    assert!(
        admission.try_acquire(10).is_none(),
        "over the ceiling, a second build waits"
    );
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            drop(admission.acquire(10));
            tx.send(()).expect("send");
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "the waiter stays parked while the reading is high"
        );
        FALLING_FOOTPRINT.store(MB, Relaxed);
        rx.recv_timeout(GUARD)
            .expect("the waiter re-reads the footprint and is admitted without a permit dropping");
    });
    drop(held);
}

#[test]
fn a_build_is_admitted_over_the_ceiling_when_nothing_is_held() {
    let admission = gated(100, MB, huge_footprint);
    let permit = admission.try_acquire(10);
    assert!(permit.is_some(), "an idle admission never stalls on the footprint");
}

#[test]
fn no_ceiling_ignores_the_footprint() {
    let admission = gated(100, 0, huge_footprint);
    let _first = admission.acquire(10);
    assert!(admission.try_acquire(10).is_some());
}

#[test]
fn in_use_reports_the_weight_held() {
    let admission = Admission::new(100);
    assert_eq!(admission.in_use(), 0);
    let permit = admission.acquire(40);
    assert_eq!(admission.in_use(), 40);
    drop(permit);
    assert_eq!(admission.in_use(), 0);
}
