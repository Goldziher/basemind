use super::*;

#[test]
fn the_first_upkeep_is_always_due() {
    assert!(UpkeepThrottle::default().due(Instant::now()));
}

#[test]
fn an_upkeep_is_not_due_before_its_cost_earned_the_wait() {
    let throttle = UpkeepThrottle::default();
    let finished = Instant::now();
    throttle.record(finished, Duration::from_secs(10));
    assert!(!throttle.due(finished + Duration::from_secs(39)));
    assert!(throttle.due(finished + Duration::from_secs(40)));
}

#[test]
fn a_cheap_upkeep_never_holds_the_next_one_back_for_long() {
    let throttle = UpkeepThrottle::default();
    let finished = Instant::now();
    throttle.record(finished, Duration::from_millis(5));
    assert!(!throttle.due(finished + Duration::from_millis(19)));
    assert!(throttle.due(finished + Duration::from_millis(20)));
}

#[test]
fn clones_share_one_pace() {
    let throttle = UpkeepThrottle::default();
    let clone = throttle.clone();
    let finished = Instant::now();
    clone.record(finished, Duration::from_secs(1));
    assert!(!throttle.due(finished + Duration::from_secs(1)));
}
