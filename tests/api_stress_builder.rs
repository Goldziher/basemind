//! Stress of the public sizing and timing arguments (thread widths, slot counts, durations): zero,
//! one and the largest representable value must produce an error or a working object, never a panic
//! or an overflow. Kept apart from the other `api_stress_*` binaries because a rejected pool size
//! may abort the process instead of unwinding.

mod api_stress_common;

use std::time::{Duration, Instant};

use api_stress_common::*;
use basemind::api::{EngineConfig, PoolConfig};
use basemind::blob_gc_gate::BlobGcGate;
use basemind::engine::call_control::CallControl;
use basemind::permit_gate::PermitGate;

#[test]
fn pool_config_clamps_every_zero_and_accepts_every_maximum() {
    let config = PoolConfig::default()
        .with_hot_cap(0)
        .with_warm_read_stack_cap(0)
        .with_scan_slots(0)
        .with_build_slots(0);
    assert_eq!((config.hot_cap, config.warm_read_stack_cap), (1, 1));
    assert_eq!((config.scan_slots, config.build_slots), (1, 1));

    let config = PoolConfig::default()
        .with_hot_cap(usize::MAX)
        .with_warm_read_stack_cap(usize::MAX)
        .with_scan_slots(usize::MAX)
        .with_build_slots(usize::MAX)
        .with_read_stack_idle_ttl(Duration::MAX);
    let gate = no_panic("a gate of usize::MAX slots", || config.scan_gate());
    assert_eq!(gate.limit(), usize::MAX);
    let permit = gate.try_acquire().expect("a free slot");
    assert_eq!(gate.in_use(), 1);
    drop(permit);
    assert!(gate.acquire_timeout(Duration::MAX).is_some(), "a free gate never waits");
}

#[test]
fn a_permit_gate_given_the_longest_wait_still_refuses_nothing_that_is_free() {
    let gate = PermitGate::new(1);
    let held = gate.acquire();
    assert!(gate.try_acquire().is_none());
    assert!(gate.acquire_timeout(Duration::ZERO).is_none());
    drop(held);
    assert!(no_panic("acquire_timeout(MAX)", || gate.acquire_timeout(Duration::MAX)).is_some());
}

#[test]
fn a_call_control_with_an_unrepresentable_timeout_or_a_past_deadline_is_well_defined() {
    let never = CallControl::new().with_timeout(Duration::MAX);
    assert!(!never.is_stopped(), "a timeout too large to represent sets no deadline");
    let past = CallControl::new().with_deadline(Instant::now());
    assert!(past.is_stopped());
    let zero = CallControl::new().with_timeout(Duration::ZERO);
    assert!(zero.is_stopped());
}

#[test]
fn a_sweep_cycle_with_the_longest_lock_timeout_runs_on_an_empty_data_home() {
    let home = tempfile::tempdir().unwrap();
    let data = basemind::api::DataRoot::new(home.path());
    let gate = BlobGcGate::default();

    let outcome = no_panic("run_cycle(MAX)", || {
        basemind::gc_scheduler::run_cycle(&data, &gate, Duration::MAX)
    });
    if let Ok(report) = outcome {
        assert_eq!(report.removed, 0, "nothing to remove in an empty home");
    }
    let _scanning = gate.scanning();
    assert!(
        no_panic("try_sweep(ZERO)", || gate.try_sweep(Duration::ZERO)).is_none(),
        "a running scan keeps the sweep out"
    );
}

#[test]
fn an_engine_builder_accepts_every_width_and_builds_a_working_engine_for_the_small_ones() {
    init();
    let config = || EngineConfig::clone(&basemind::config::engine::current());
    for width in [0usize, 1, 2] {
        let engine = basemind::engine::Engine::builder()
            .config(config())
            .scan_threads(width)
            .embed_threads(width)
            .extract_threads(width)
            .store_blocking_threads(width)
            .build()
            .unwrap_or_else(|error| panic!("width {width}: {error}"));
        let dir = tempfile::tempdir().unwrap();
        git_init(dir.path());
        write_corpus(dir.path(), 3);
        let workspace =
            open_workspace(&engine, dir.path(), true).unwrap_or_else(|error| panic!("width {width}: {error}"));
        let found = call_json(
            &workspace,
            &serde_json::json!({"op": "code_symbols", "params": {"name": "f1"}}),
        )
        .unwrap()
        .unwrap_or_else(|error| panic!("width {width}: {error}"));
        assert!(
            serde_json::to_string(&found).unwrap().contains("m1.rs"),
            "width {width}"
        );
    }

    for width in [usize::MAX, usize::MAX / 2, u32::MAX as usize] {
        no_panic(&format!("building an engine of width {width}"), || {
            basemind::engine::Engine::builder()
                .config(config())
                .scan_threads(width)
                .embed_threads(width)
                .extract_threads(width)
                .store_blocking_threads(width)
                .build()
                .map(drop)
        })
        .ok();
    }
}
