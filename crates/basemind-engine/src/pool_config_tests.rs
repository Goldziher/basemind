use super::*;

#[test]
fn the_defaults_are_the_daemons_bounds() {
    let config = PoolConfig::default();

    assert_eq!(config.hot_cap, 4);
    assert_eq!(config.warm_read_stack_cap, 3);
    assert_eq!(config.read_stack_idle_ttl, Duration::from_secs(600));
    assert_eq!(config.scan_slots, 4);
    assert_eq!(config.build_slots, default_build_slots());
    assert_eq!(config.scan_wait, Duration::from_secs(60));
}

#[test]
fn a_scan_wait_override_is_whole_seconds_or_the_default() {
    assert_eq!(scan_wait_from(Some(" 7 ")), Duration::from_secs(7));
    for fallback in [None, Some("0"), Some("x"), Some("")] {
        assert_eq!(scan_wait_from(fallback), DEFAULT_SCAN_WAIT);
    }
    assert_eq!(
        PoolConfig::default()
            .with_scan_wait(Duration::from_millis(50))
            .scan_wait,
        Duration::from_millis(50)
    );
}

#[test]
fn build_slots_grow_with_the_cores_within_their_bounds() {
    assert_eq!(
        [1, 2, 4, 7, 8, 12, 16, 64].map(build_slots_for),
        [1, 1, 1, 1, 2, 3, 3, 3]
    );
}

#[test]
fn the_gates_hold_the_configured_slots() {
    let config = PoolConfig::default().with_scan_slots(2).with_build_slots(0);

    assert_eq!(config.scan_gate().limit(), 2);
    assert_eq!(config.build_gate().limit(), 1, "zero build slots is raised to one");
}

#[test]
fn a_zero_cap_is_raised_to_one() {
    let config = PoolConfig::default().with_hot_cap(0).with_warm_read_stack_cap(0);

    assert_eq!(config.hot_cap, 1);
    assert_eq!(config.warm_read_stack_cap, 1);
}

#[test]
fn the_builders_set_each_bound_and_leave_the_others() {
    let config = PoolConfig::default()
        .with_hot_cap(9)
        .with_read_stack_idle_ttl(Duration::from_secs(5));

    assert_eq!(config.hot_cap, 9);
    assert_eq!(config.warm_read_stack_cap, DEFAULT_WARM_READ_STACK_CAP);
    assert_eq!(config.read_stack_idle_ttl, Duration::from_secs(5));
}

#[test]
fn an_override_is_a_positive_number_and_anything_else_is_the_default() {
    assert_eq!(warm_read_stack_cap_from(Some("7")), 7);
    assert_eq!(warm_read_stack_cap_from(Some(" 2 ")), 2);
    assert_eq!(warm_read_stack_cap_from(Some("0")), DEFAULT_WARM_READ_STACK_CAP);
    assert_eq!(warm_read_stack_cap_from(Some("many")), DEFAULT_WARM_READ_STACK_CAP);
    assert_eq!(warm_read_stack_cap_from(None), DEFAULT_WARM_READ_STACK_CAP);
}
