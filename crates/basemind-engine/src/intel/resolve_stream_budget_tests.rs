use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

#[test]
fn the_queue_refuses_bytes_past_its_cap_and_counts_nothing_for_them() {
    let queued = QueuedBytes::default();

    assert!(queued.try_reserve(60, 100));
    assert!(queued.try_reserve(40, 100), "exactly the cap fits");
    assert!(!queued.try_reserve(1, 100), "one byte past the cap is refused");
    assert_eq!(queued.get(), 100, "a refused reservation counts nothing");

    queued.release(60);
    assert!(queued.try_reserve(50, 100), "released bytes can be reserved again");
    assert_eq!(queued.get(), 90);
}

#[test]
fn a_file_larger_than_the_whole_queue_is_never_reserved() {
    let queued = QueuedBytes::default();
    assert!(!queued.try_reserve(101, 100));
    assert_eq!(queued.get(), 0);
}

#[test]
fn concurrent_reservations_never_pass_the_cap() {
    const CAP: u64 = 1000;
    let queued = QueuedBytes::default();
    let accepted = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..500 {
                    if queued.try_reserve(7, CAP) {
                        accepted.fetch_add(7, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    assert_eq!(queued.get(), accepted.load(Ordering::Relaxed));
    assert!(queued.get() <= CAP, "queued {} past the cap {CAP}", queued.get());
}

#[test]
fn resolving_bytes_in_flight_never_pass_the_capacity() {
    const WEIGHT: u64 = 4;
    const CAPACITY: u64 = 8;
    let budget = InFlightBudget::new(CAPACITY);
    let held = AtomicU64::new(0);
    let peak = AtomicU64::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..50 {
                    let _slot = budget.acquire(WEIGHT);
                    let now = held.fetch_add(WEIGHT, Ordering::SeqCst) + WEIGHT;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::yield_now();
                    held.fetch_sub(WEIGHT, Ordering::SeqCst);
                }
            });
        }
    });
    assert!(peak.load(Ordering::SeqCst) <= CAPACITY);
    assert_eq!(*budget.lock(), 0, "every slot was returned");
}

#[test]
fn a_weight_over_the_capacity_runs_alone_instead_of_waiting_forever() {
    let budget = InFlightBudget::new(8);
    let slot = budget.acquire(1_000);
    assert_eq!(slot.weight, 8);
    drop(slot);
    assert_eq!(*budget.lock(), 0);
}

#[test]
fn the_default_limits_leave_a_large_file_to_the_pass() {
    let limits = WarmLimits::DEFAULT;
    assert!(limits.max_file_bytes < limits.queue_bytes);
    assert!(limits.in_flight_bytes < limits.queue_bytes);
}

#[test]
fn the_default_warms_files_up_to_128_kib_with_64_kib_resolving_at_once() {
    let limits = WarmLimits::DEFAULT;
    assert_eq!(limits.max_file_bytes, 128 * 1024);
    assert_eq!(limits.in_flight_bytes, 64 * 1024);
    assert_eq!(limits.queue_bytes, 16 * 1024 * 1024);
    assert_eq!(limits.ceiling_bytes(), 16 * 1024 * 1024 + 64 * 1024);
}

#[test]
fn a_file_at_the_size_cap_runs_alone_against_the_in_flight_bound() {
    let limits = WarmLimits::DEFAULT;
    let budget = InFlightBudget::new(limits.in_flight_bytes);

    let slot = budget.acquire(limits.max_file_bytes);

    assert_eq!(
        slot.weight, limits.in_flight_bytes,
        "the weight is clamped to the capacity"
    );
    assert!(
        budget.used.try_lock().is_ok_and(|used| *used == limits.in_flight_bytes),
        "nothing else fits beside it"
    );
}

#[test]
fn the_release_meter_fires_once_per_threshold_and_restarts() {
    let meter = ReleaseMeter::default();

    assert!(!meter.note(40, 100));
    assert!(!meter.note(40, 100));
    assert!(meter.note(40, 100), "120 bytes passed 100");
    assert!(!meter.note(99, 100), "the count restarted at zero");
    assert!(meter.note(1, 100), "exactly the threshold fires");
}

#[test]
fn concurrent_notes_fire_once_per_threshold_crossed() {
    const EVERY: u64 = 1000;
    let meter = ReleaseMeter::default();
    let fired = AtomicU64::new(0);

    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..1000 {
                    if meter.note(1, EVERY) {
                        fired.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });

    assert_eq!(fired.load(Ordering::Relaxed), 8, "8000 bytes cross 1000 eight times");
}
