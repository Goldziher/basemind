//! The engine's pool scope (ADR-0050 decision 7): a configured engine sizes its own pool, two
//! engines scan side by side, an engine's store runtime outlives another engine, and the probe an
//! engine carries is the one its admission points read.

use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use super::*;
use crate::backpressure::AdmitOutcome;
use crate::config::resources::MaxFootprint;
use crate::engine::Engine;
use crate::engine::Workspace;
use crate::engine::workspace::WorkspaceSpec;
use crate::scanner::EmbedMode;
use crate::sysres::{MemoryReading, MemorySource};

const MB: u64 = 1024 * 1024;

fn thread_names(pool: &rayon::ThreadPool) -> Vec<String> {
    let names = Mutex::new(Vec::new());
    pool.broadcast(|_| {
        if let Some(name) = std::thread::current().name() {
            names.lock().expect("names").push(name.to_string());
        }
    });
    let mut names = names.into_inner().expect("names");
    names.sort();
    names
}

#[test]
fn each_engine_sizes_its_scan_pool_as_configured() {
    let two = Engine::builder().scan_threads(2).build().expect("engine");
    let five = Engine::builder().scan_threads(5).build().expect("engine");
    let two_pool = two.pools().scan_pool(0).expect("two-worker pool");
    let five_pool = five.pools().scan_pool(0).expect("five-worker pool");

    let two_names = thread_names(&two_pool);
    let five_names = thread_names(&five_pool);
    assert_eq!(two_names.len(), 2, "{two_names:?}");
    assert_eq!(five_names.len(), 5, "{five_names:?}");
    for name in two_names.iter().chain(&five_names) {
        assert!(name.starts_with("bm-scan-"), "{name}");
    }
    assert_eq!(two_pool.current_num_threads(), 2);
    assert_eq!(five_pool.current_num_threads(), 5);
}

#[test]
fn two_engines_scan_concurrently_with_their_own_pools() {
    let one = tempfile::tempdir().expect("tempdir");
    let other = tempfile::tempdir().expect("tempdir");
    std::fs::write(one.path().join("one.rs"), "fn one() {}\n").expect("fixture");
    std::fs::write(other.path().join("other.rs"), "fn other() {}\n").expect("fixture");
    for root in [one.path(), other.path()] {
        std::fs::write(root.join("basemind.toml"), "\"$schema\" = \"v1\"\n").expect("config");
    }

    let engine_one = Engine::builder().scan_threads(1).build().expect("engine");
    let engine_other = Engine::builder().scan_threads(2).build().expect("engine");
    let workspace_one = Workspace::open(&engine_one, WorkspaceSpec::path(one.path())).expect("workspace");
    let workspace_other = Workspace::open(&engine_other, WorkspaceSpec::path(other.path())).expect("workspace");

    let start = Arc::new(Barrier::new(2));
    let (report_one, report_other) = std::thread::scope(|scope| {
        let one = scope.spawn(|| {
            start.wait();
            workspace_one.rescan(None, EmbedMode::Deferred, false)
        });
        let other = scope.spawn(|| {
            start.wait();
            workspace_other.rescan(None, EmbedMode::Deferred, false)
        });
        (one.join().expect("scan"), other.join().expect("scan"))
    });
    assert!(report_one.expect("scan one").stats.scanned > 0);
    assert!(report_other.expect("scan other").stats.scanned > 0);
}

#[cfg(feature = "intelligence")]
#[test]
fn dropping_an_engine_leaves_another_engines_store_runtime_open() {
    let first = Engine::builder().store_blocking_threads(2).build().expect("engine");
    let second = Engine::builder().store_blocking_threads(8).build().expect("engine");
    let first_runtime = {
        let _scope = enter(first.pools());
        crate::lance::runtime::store().expect("runtime")
    };
    let second_runtime = {
        let _scope = enter(second.pools());
        crate::lance::runtime::store().expect("runtime")
    };

    drop(second);
    assert_eq!(
        first_runtime.block_on(async { 1 + 1 }),
        2,
        "the first store's runtime still runs"
    );

    drop(second_runtime);
    assert_eq!(
        first_runtime.block_on(async { 3 + 1 }),
        4,
        "a dropped store leaves the other open"
    );
}

struct Fixed(Option<MemoryReading>);

impl crate::memory_probe::MemoryProbe for Fixed {
    fn reading(&self) -> Option<MemoryReading> {
        self.0
    }
}

fn at_ninety_percent() -> MemoryReading {
    MemoryReading {
        used_bytes: 7373 * MB,
        limit_bytes: Some(8192 * MB),
        limit_is_enforced: true,
        source: MemorySource::CgroupV2,
    }
}

#[test]
fn a_scan_admission_point_reads_the_engines_probe() {
    let probe = Arc::new(Fixed(Some(at_ninety_percent())));
    let pools = Arc::new(EnginePools::new(
        None,
        None,
        None,
        None,
        crate::memory_probe::ProbeSetting::new(probe),
    ));
    let _scope = enter(&pools);
    let outcome = crate::memory_probe::scan_gate(MaxFootprint::default())
        .with_timing(Duration::from_millis(1), Duration::from_millis(5))
        .admit();
    drop(_scope);
    assert_eq!(
        outcome,
        AdmitOutcome::WaitedOut,
        "the host probe's reading made the scan shed"
    );

    let quiet = Arc::new(EnginePools::default());
    let _scope = enter(&quiet);
    let outcome = crate::memory_probe::scan_gate(MaxFootprint::Mebibytes(0))
        .with_timing(Duration::from_millis(1), Duration::from_millis(5))
        .admit();
    drop(_scope);
    assert_ne!(outcome, AdmitOutcome::WaitedOut, "the process default still admits");
}

#[test]
fn the_builder_carries_the_probe_on_the_engine() {
    let probe = Arc::new(Fixed(Some(at_ninety_percent())));
    let engine = Engine::builder().memory_probe(probe).build().expect("engine");
    assert!(engine.memory_probe().is_some(), "the engine reports the host probe");
    assert!(engine.config().memory_probe.custom().is_some());
}
