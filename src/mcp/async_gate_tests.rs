use std::time::Duration;

use super::*;

#[tokio::test]
async fn a_waiter_gets_the_slot_when_it_is_freed() {
    let gate = AsyncGate::new(1);
    let held = gate.acquire().await;
    assert_eq!(gate.available(), 0);

    let waiter = {
        let gate = gate.clone();
        tokio::spawn(async move { gate.acquire_timeout(Duration::from_secs(5)).await.is_some() })
    };
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!waiter.is_finished(), "the waiter waits while the slot is taken");

    drop(held);
    assert!(waiter.await.expect("join"), "the freed slot reaches the waiter");
}

#[tokio::test]
async fn a_timed_acquire_gives_up_when_no_slot_frees() {
    let gate = AsyncGate::new(1);
    let _held = gate.acquire().await;

    assert!(gate.acquire_timeout(Duration::from_millis(30)).await.is_none());
    assert_eq!(gate.available(), 0);
}

#[tokio::test]
async fn a_dropped_waiter_leaves_the_slots_intact() {
    let gate = AsyncGate::new(1);
    let held = gate.acquire().await;

    let waiter = {
        let gate = gate.clone();
        tokio::spawn(async move { gate.acquire().await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    waiter.abort();
    let _ = waiter.await;

    drop(held);
    assert_eq!(gate.available(), 1, "an aborted waiter holds nothing");
}
