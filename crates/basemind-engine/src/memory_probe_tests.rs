use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::backpressure::AdmitOutcome;
use crate::sysres::MemorySource;

const MB: u64 = 1024 * 1024;

struct Fixed(Option<MemoryReading>);

impl MemoryProbe for Fixed {
    fn reading(&self) -> Option<MemoryReading> {
        self.0
    }
}

fn reading(used_mb: u64, limit_mb: u64) -> MemoryReading {
    MemoryReading {
        used_bytes: used_mb * MB,
        limit_bytes: Some(limit_mb * MB),
        limit_is_enforced: true,
        source: MemorySource::CgroupV2,
    }
}

fn outcome(setting: MaxFootprint, probe: Fixed) -> AdmitOutcome {
    footprint_gate(setting, Arc::new(probe))
        .with_timing(Duration::from_millis(1), Duration::from_millis(5))
        .admit()
}

#[test]
fn a_probe_at_ninety_percent_makes_an_automatic_gate_shed() {
    let probe = Fixed(Some(reading(7373, 8192)));
    assert_eq!(outcome(MaxFootprint::default(), probe), AdmitOutcome::WaitedOut);
}

#[test]
fn a_probe_under_the_automatic_ceiling_admits_at_once() {
    let probe = Fixed(Some(reading(4096, 8192)));
    assert_eq!(outcome(MaxFootprint::default(), probe), AdmitOutcome::Clear);
}

#[test]
fn an_explicit_ceiling_is_measured_against_the_probe_usage() {
    let setting = MaxFootprint::Mebibytes(100);
    assert_eq!(
        outcome(setting, Fixed(Some(reading(150, 8192)))),
        AdmitOutcome::WaitedOut
    );
    assert_eq!(outcome(setting, Fixed(Some(reading(50, 8192)))), AdmitOutcome::Clear);
}

#[test]
fn a_probe_with_no_reading_admits_without_throttling() {
    assert_eq!(
        outcome(MaxFootprint::Mebibytes(100), Fixed(None)),
        AdmitOutcome::Unavailable
    );
    assert_eq!(outcome(MaxFootprint::default(), Fixed(None)), AdmitOutcome::Disabled);
}

#[test]
fn a_built_engine_hands_back_the_probe_it_was_given() {
    let tmp = tempfile::tempdir().expect("data home");
    let config = crate::config::engine::EngineConfig::new(crate::data_root::DataRoot::new(tmp.path()));
    let plain = crate::engine::Engine::builder()
        .config(config.clone())
        .build()
        .expect("engine");
    assert!(plain.memory_probe().is_none());
    let probe: Arc<dyn MemoryProbe> = Arc::new(Fixed(Some(reading(1, 2))));
    let engine = crate::engine::Engine::builder()
        .config(config)
        .memory_probe(Arc::clone(&probe))
        .build()
        .expect("engine with a probe");
    assert_eq!(engine.memory_probe().and_then(|p| p.reading()), probe.reading());
}
