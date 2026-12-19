use std::sync::Arc;

use super::{FloorGuard, ceiling_for, effective_ceiling};
use crate::engine::pools::{self, EnginePools};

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

#[test]
fn a_finished_pass_leaves_the_baseline_of_a_pass_still_running() {
    let (first, second) = (Arc::new(EnginePools::default()), Arc::new(EnginePools::default()));
    let first_guard = FloorGuard::at(&first, 4000 * MB);
    let second_guard = FloorGuard::at(&second, 5000 * MB);
    drop(first_guard);
    assert_eq!(first.footprint_baseline(), 0);
    assert_eq!(second.footprint_baseline(), 5000 * MB);
    let _entered = pools::enter(&second);
    assert_eq!(ceiling_for(3072 * MB), 5000 * MB + 768 * MB);
    drop(second_guard);
    assert_eq!(ceiling_for(3072 * MB), 3072 * MB);
}

#[test]
fn a_nested_guard_restores_the_baseline_it_replaced() {
    let pools = Arc::new(EnginePools::default());
    let outer = FloorGuard::at(&pools, 4000 * MB);
    drop(FloorGuard::at(&pools, 6000 * MB));
    assert_eq!(pools.footprint_baseline(), 4000 * MB);
    drop(outer);
    assert_eq!(pools.footprint_baseline(), 0);
}

#[test]
fn no_engine_in_scope_leaves_the_limit() {
    assert_eq!(ceiling_for(3072 * MB), 3072 * MB);
}
