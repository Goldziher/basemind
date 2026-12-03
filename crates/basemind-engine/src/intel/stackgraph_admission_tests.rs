use super::*;
use std::sync::atomic::{AtomicU64, AtomicUsize};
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
    assert_eq!(weight_for(10), 10 * BYTES_PER_SOURCE_BYTE);
    assert_eq!(weight_for(usize::MAX), usize::MAX);
}

#[test]
fn a_large_footprint_cannot_raise_the_budget_past_the_cap() {
    assert_eq!(budget_for_footprint_mb(16 * 1024), MAX_BUDGET_BYTES);
    assert_eq!(budget_for_footprint_mb(1 << 20), MAX_BUDGET_BYTES);
    assert_eq!(budget_for_footprint_mb(u64::MAX), MAX_BUDGET_BYTES);
    assert!(budget_for_footprint_mb(8192) < MAX_BUDGET_BYTES);
}

const CEILING: u64 = 1000;

/// An admission whose sampler reads `reading`, with the measured gate armed at [`CEILING`]; `0`
/// stands for a platform that gives no reading.
fn gated(reading: &AtomicU64) -> Admission<impl Fn() -> Option<u64> + '_> {
    let admission = Admission::with_sampler(100, move || match reading.load(Relaxed) {
        0 => None,
        bytes => Some(bytes),
    });
    admission.set_ceiling(CEILING);
    admission
}

#[test]
fn a_build_parks_while_the_footprint_is_over_the_ceiling() {
    let reading = AtomicU64::new(CEILING + 1);
    let admission = gated(&reading);
    let _held = admission.acquire(10);
    assert!(
        admission.try_acquire(10).is_none(),
        "the weight fits but the footprint is over the ceiling"
    );
    reading.store(CEILING, Relaxed);
    assert!(admission.try_acquire(10).is_none(), "at the ceiling is still over it");
}

#[test]
fn a_parked_build_is_admitted_once_the_footprint_falls() {
    let reading = AtomicU64::new(CEILING + 1);
    let admission = gated(&reading);
    let _held = admission.acquire(10);
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            started_tx.send(()).expect("send");
            let _permit = admission.acquire(10);
            done_tx.send(()).expect("send");
        });
        started_rx.recv_timeout(GUARD).expect("waiter started");
        assert!(
            done_rx.recv_timeout(RECHECK_INTERVAL * 4).is_err(),
            "the waiter stays parked while the footprint is over the ceiling"
        );
        reading.store(CEILING - 1, Relaxed);
        done_rx
            .recv_timeout(GUARD)
            .expect("the waiter re-samples on its own and is admitted once the footprint falls");
    });
}

#[test]
fn a_build_is_admitted_over_the_ceiling_when_nothing_is_held() {
    let reading = AtomicU64::new(u64::MAX);
    let admission = gated(&reading);
    let first = admission.acquire(10);
    assert_eq!(first.weight(), 10, "admitted whatever the reading");
    assert!(admission.try_acquire(10).is_none());
    drop(first);
    assert!(admission.try_acquire(10).is_some(), "admitted again once nothing is held");
}

#[test]
fn without_a_footprint_reading_admission_is_weight_only() {
    let reading = AtomicU64::new(0);
    let admission = gated(&reading);
    let _first = admission.acquire(60);
    let second = admission.try_acquire(40);
    assert!(second.is_some(), "an unavailable sampler does not gate");
    assert!(admission.try_acquire(1).is_none(), "the weight budget still binds");
}

#[test]
fn a_disabled_ceiling_never_samples() {
    let polled = AtomicUsize::new(0);
    let admission = Admission::with_sampler(100, || {
        polled.fetch_add(1, Relaxed);
        Some(u64::MAX)
    });
    let _first = admission.acquire(10);
    assert!(admission.try_acquire(10).is_some());
    assert_eq!(polled.load(Relaxed), 0);
}

#[test]
fn the_ceiling_is_two_thirds_of_the_footprint_limit() {
    assert_eq!(ceiling_for_footprint_mb(0), 0);
    assert_eq!(ceiling_for_footprint_mb(12 * 1024), 8 << 30);
    assert_eq!(ceiling_for_footprint_mb(u64::MAX), u64::MAX / 3 * 2);
}
