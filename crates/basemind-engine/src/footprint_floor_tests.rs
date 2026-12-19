use super::effective_ceiling;

const MB: u64 = 1024 * 1024;

#[test]
fn a_baseline_under_the_limit_leaves_the_limit() {
    assert_eq!(effective_ceiling(3072 * MB, 2000 * MB), 3072 * MB);
    assert_eq!(effective_ceiling(3072 * MB, 0), 3072 * MB);
}

#[test]
fn a_baseline_over_the_limit_allows_a_quarter_of_the_limit_of_growth() {
    assert_eq!(effective_ceiling(3072 * MB, 4000 * MB), 4000 * MB + 768 * MB);
}

#[test]
fn a_disabled_gate_stays_disabled() {
    assert_eq!(effective_ceiling(0, 4000 * MB), 0);
}
