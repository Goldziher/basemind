//! Where the footprint gate reads its memory numbers (ADR-0050 decision 6).
//!
//! The default is [`crate::sysres`]: the cgroup limit, else the process's resident set. A host that
//! owns the memory budget supplies a [`MemoryProbe`] through
//! [`EngineBuilder::memory_probe`](crate::engine::EngineBuilder::memory_probe) and builds its gates
//! with [`footprint_gate`].

use std::sync::Arc;

use crate::backpressure::FootprintGate;
use crate::config::resources::MaxFootprint;
use crate::sysres::{self, MemoryReading};

/// A source of memory readings for the footprint gate.
pub trait MemoryProbe: Send + Sync {
    /// The process's current usage and the limit it is measured against, or `None` when neither can
    /// be read (the gate then admits without throttling).
    fn reading(&self) -> Option<MemoryReading>;
}

/// The default probe: what [`crate::sysres::memory_reading`] reports for this process.
#[derive(Debug, Clone, Copy, Default)]
pub struct SysresProbe;

impl MemoryProbe for SysresProbe {
    fn reading(&self) -> Option<MemoryReading> {
        sysres::memory_reading()
    }
}

/// A footprint gate for the `[resources] max_footprint_mb` setting that reads `probe`. An explicit
/// ceiling is used as stated; an automatic one is derived from the limit the probe reports.
pub fn footprint_gate(
    setting: MaxFootprint,
    probe: Arc<dyn MemoryProbe>,
) -> FootprintGate<impl Fn() -> Option<u64>> {
    let ceiling_mb = setting.resolve_mb_from(|| probe.reading());
    FootprintGate::with_sampler(ceiling_mb, move || probe.reading().map(|reading| reading.used_bytes))
}

#[cfg(test)]
#[path = "memory_probe_tests.rs"]
mod tests;
