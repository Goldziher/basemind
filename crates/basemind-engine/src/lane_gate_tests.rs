use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[test]
fn a_lane_hands_out_its_limit_and_no_more() {
    let lane = Lane::new(2);

    let first = lane.try_claim().expect("first slot");
    let _second = lane.try_claim().expect("second slot");

    assert!(lane.try_claim().is_none(), "the lane is full");
    assert_eq!(lane.usage(), LaneUsage { limit: 2, in_use: 2 });

    drop(first);
    assert_eq!(lane.usage(), LaneUsage { limit: 2, in_use: 1 });
    assert!(lane.try_claim().is_some(), "a dropped claim frees its slot");
}

#[test]
fn an_abandoned_claim_frees_its_slot_until_the_overflow_pool_is_full() {
    let lane = Lane::new(1);
    let first = lane.try_claim().expect("first claim");
    first.abandon();
    first.abandon();

    let second = lane.try_claim().expect("the abandoned claim no longer holds the lane");
    second.abandon();

    assert!(
        lane.try_claim().is_none(),
        "the overflow pool is full, so the second claim kept its slot"
    );
    drop(first);
    assert!(
        lane.try_claim().is_none(),
        "a freed overflow slot does not release a slot already kept"
    );
    drop(second);
    assert!(
        lane.try_claim().is_some(),
        "the lane is free once the kept slot is dropped"
    );
}

#[test]
fn the_release_hook_fires_when_an_abandoned_claim_gives_up_its_slot() {
    let released = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&released);
    let lane = Lane::with_release_hook(1, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let claim = lane.try_claim().expect("claim");
    claim.abandon();
    assert_eq!(released.load(Ordering::SeqCst), 1, "the lane slot was freed");

    drop(claim);
    assert_eq!(
        released.load(Ordering::SeqCst),
        1,
        "an overflow slot is not a lane slot"
    );
}
