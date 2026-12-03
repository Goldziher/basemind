use super::*;

#[test]
fn the_defaults_are_the_daemons_bounds() {
    let config = PoolConfig::default();

    assert_eq!(config.hot_cap, 4);
    assert_eq!(config.warm_read_stack_cap, 3);
    assert_eq!(config.read_stack_idle_ttl, Duration::from_secs(600));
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
