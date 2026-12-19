//! Where the footprint gate reads its memory numbers (ADR-0050 decision 6).
//!
//! The default is [`crate::sysres`]: the cgroup limit, else the process's resident set. A host that
//! owns the memory budget supplies a [`MemoryProbe`] through
//! [`EngineBuilder::memory_probe`](crate::engine::EngineBuilder::memory_probe); the engine carries it
//! on [`crate::config::engine::EngineConfig`], and every scan admission point reads it through
//! `scan_gate`. The default probe is [`SysresProbe`], so the process default is unchanged.

use std::fmt;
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

/// The probe an engine's footprint gates read, carried on
/// [`EngineConfig`](crate::config::engine::EngineConfig). `None` is the process reading
/// ([`SysresProbe`]); a host's probe replaces it for that engine's scans.
///
/// Two settings compare equal whatever probe they hold: a probe is a reading source, not a
/// configuration value, so engines sharing a data home need not agree on one.
#[derive(Clone, Default)]
pub struct ProbeSetting(Option<Arc<dyn MemoryProbe>>);

impl ProbeSetting {
    /// Read the footprint from `probe` rather than the process.
    pub fn new(probe: Arc<dyn MemoryProbe>) -> Self {
        Self(Some(probe))
    }

    /// The host's probe, or `None` when this is the process reading.
    pub(crate) fn custom(&self) -> Option<&Arc<dyn MemoryProbe>> {
        self.0.as_ref()
    }

    /// The probe itself, defaulting to [`SysresProbe`].
    pub(crate) fn probe(&self) -> Arc<dyn MemoryProbe> {
        self.0.clone().unwrap_or_else(|| Arc::new(SysresProbe))
    }
}

impl fmt::Debug for ProbeSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() {
            "ProbeSetting(host)"
        } else {
            "ProbeSetting(sysres)"
        })
    }
}

impl PartialEq for ProbeSetting {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// A footprint gate for the `[resources] max_footprint_mb` setting that reads `probe`. An explicit
/// ceiling is used as stated; an automatic one is derived from the limit the probe reports.
pub fn footprint_gate(setting: MaxFootprint, probe: Arc<dyn MemoryProbe>) -> FootprintGate<impl Fn() -> Option<u64>> {
    let ceiling_mb = setting.resolve_mb_from(|| probe.reading());
    FootprintGate::with_sampler(ceiling_mb, move || probe.reading().map(|reading| reading.used_bytes))
}

/// The probe the scan in scope reads, [`SysresProbe`] outside an engine.
pub(crate) fn current_probe() -> Arc<dyn MemoryProbe> {
    crate::engine::pools::current().map_or_else(|| Arc::new(SysresProbe) as Arc<dyn MemoryProbe>, |pools| pools.probe())
}

/// The gate a scan admission point builds: the installed engine's probe when the scan runs under
/// one, [`SysresProbe`] otherwise. Cheap enough to construct per admit point, like
/// [`FootprintGate::new`].
pub(crate) fn scan_gate(setting: MaxFootprint) -> FootprintGate<impl Fn() -> Option<u64>> {
    footprint_gate(setting, current_probe()).floor_aware()
}

#[cfg(test)]
#[path = "memory_probe_tests.rs"]
mod tests;
