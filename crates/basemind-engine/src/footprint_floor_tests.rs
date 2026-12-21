use std::sync::Arc;

use super::{FloorGuard, PassScope, ceiling_for, effective_ceiling};
use crate::engine::pools::{self, EnginePools};

const MB: u64 = 1024 * 1024;

#[test]
fn a_baseline_far_under_the_limit_leaves_the_limit() {
    assert_eq!(effective_ceiling(3072 * MB, 2000 * MB), 3072 * MB);
    assert_eq!(effective_ceiling(3072 * MB, 0), 3072 * MB);
}

#[test]
fn a_baseline_just_under_the_limit_still_allows_a_quarter_of_the_limit_of_growth() {
    assert_eq!(effective_ceiling(3072 * MB, 2955 * MB), 2955 * MB + 768 * MB);
    assert_eq!(effective_ceiling(3072 * MB, 3072 * MB), 3072 * MB + 768 * MB);
}

#[test]
fn the_ceiling_never_falls_as_the_baseline_rises() {
    let ceilings: Vec<u64> = (0..=5000)
        .step_by(250)
        .map(|mb| effective_ceiling(3072 * MB, mb * MB))
        .collect();
    assert!(ceilings.windows(2).all(|pair| pair[0] <= pair[1]), "{ceilings:?}");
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

#[test]
fn a_pass_scope_raises_the_ceiling_a_gate_outside_any_engine_reads() {
    let pools = Arc::new(EnginePools::default());
    assert_eq!(ceiling_for(3072 * MB), 3072 * MB, "no engine in scope before the pass");
    let scope = PassScope::begin_at(&pools, 4000 * MB);
    assert_eq!(ceiling_for(3072 * MB), 4000 * MB + 768 * MB);
    drop(scope);
    assert_eq!(ceiling_for(3072 * MB), 3072 * MB);
    assert_eq!(pools.footprint_baseline(), 0);
}

#[test]
fn a_pass_scope_keeps_the_baseline_an_outer_pass_declared() {
    let pools = Arc::new(EnginePools::default());
    let _outer = FloorGuard::at(&pools, 4000 * MB);
    let inner = PassScope::begin_at(&pools, 6000 * MB);
    assert_eq!(pools.footprint_baseline(), 4000 * MB);
    drop(inner);
    assert_eq!(pools.footprint_baseline(), 4000 * MB);
}

#[test]
fn a_pass_that_starts_just_under_the_ceiling_is_admitted_while_it_grows_a_little() {
    use crate::backpressure::{AdmitOutcome, FootprintGate};

    let pools = Arc::new(EnginePools::default());
    let _scope = PassScope::begin_at(&pools, 2955 * MB);
    let grown = || Some(3100 * MB);
    let gate = FootprintGate::with_sampler(3072, grown).floor_aware().with_timing(
        std::time::Duration::from_millis(1),
        std::time::Duration::from_millis(50),
    );

    assert_eq!(gate.admit(), AdmitOutcome::Clear);

    let unbounded = || Some((2955 + 768 + 1) * MB);
    let gate = FootprintGate::with_sampler(3072, unbounded).floor_aware().with_timing(
        std::time::Duration::from_millis(1),
        std::time::Duration::from_millis(50),
    );
    assert_eq!(
        gate.admit(),
        AdmitOutcome::WaitedOut,
        "growth past the allowance still waits"
    );
}
