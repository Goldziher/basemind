use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[test]
fn a_gate_hands_out_its_limit_and_no_more() {
    let gate = PermitGate::new(2);

    let first = gate.try_acquire().expect("first slot");
    let _second = gate.try_acquire().expect("second slot");

    assert!(gate.try_acquire().is_none(), "the gate is full");
    assert_eq!(gate.in_use(), 2);

    drop(first);
    assert_eq!(gate.in_use(), 1);
    assert!(gate.try_acquire().is_some(), "a dropped permit frees its slot");
}

#[test]
fn a_zero_limit_is_raised_to_one() {
    let gate = PermitGate::new(0);

    assert_eq!(gate.limit(), 1);
    assert!(gate.try_acquire().is_some());
}

#[test]
fn a_timed_acquire_gives_up_when_no_slot_frees() {
    let gate = PermitGate::new(1);
    let _held = gate.acquire();

    assert!(gate.acquire_timeout(Duration::from_millis(30)).is_none());
    assert!(gate.acquire_timeout(Duration::ZERO).is_none());
}

#[test]
fn a_timed_acquire_takes_a_slot_freed_in_time() {
    let gate = PermitGate::new(1);
    let held = gate.acquire();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        drop(held);
    });

    assert!(gate.acquire_timeout(Duration::from_secs(10)).is_some());
    releaser.join().expect("releaser");
}

#[test]
fn a_timed_acquire_of_an_unrepresentable_wait_waits_for_the_slot_instead_of_overflowing() {
    let gate = PermitGate::new(1);
    let held = gate.acquire();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        drop(held);
    });

    assert!(gate.acquire_timeout(Duration::MAX).is_some());
    releaser.join().expect("releaser");
}

#[test]
fn a_blocked_acquire_resumes_when_a_permit_drops() {
    let gate = PermitGate::new(1);
    let held = gate.acquire();
    let (taken_tx, taken_rx) = std::sync::mpsc::channel();
    let waiter = {
        let gate = gate.clone();
        std::thread::spawn(move || {
            let _permit = gate.acquire();
            let _ = taken_tx.send(());
        })
    };

    assert!(
        taken_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "the waiter passed a full gate"
    );
    drop(held);
    taken_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the waiter takes the freed slot");
    waiter.join().expect("waiter");
}

#[test]
fn no_more_than_the_limit_run_at_once() {
    const LIMIT: usize = 3;
    let gate = PermitGate::new(LIMIT);
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let workers: Vec<_> = (0..12)
        .map(|_| {
            let (gate, running, peak) = (gate.clone(), Arc::clone(&running), Arc::clone(&peak));
            std::thread::spawn(move || {
                let _permit = gate.acquire();
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(20));
                running.fetch_sub(1, Ordering::SeqCst);
            })
        })
        .collect();
    for worker in workers {
        worker.join().expect("worker");
    }

    assert_eq!(
        peak.load(Ordering::SeqCst),
        LIMIT,
        "the gate filled and never overflowed"
    );
    assert_eq!(gate.in_use(), 0);
}

#[test]
fn a_release_hook_runs_once_per_freed_slot() {
    let released = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&released);
    let gate = PermitGate::with_release_hook(2, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let first = gate.try_acquire().expect("first slot");
    let second = gate.try_acquire().expect("second slot");
    assert_eq!(released.load(Ordering::SeqCst), 0, "taking a slot runs no hook");

    drop(first);
    assert_eq!(released.load(Ordering::SeqCst), 1);
    drop(second);
    assert_eq!(released.load(Ordering::SeqCst), 2);
}
