//! Helper memory as part of the engine-neutral admission footprint (#797 rule 4, #848).
//!
//! The scan's footprint gate reads one [`MemoryProbe`] and compares it against
//! `[resources] max_footprint_mb`. A helper's resident set lives in another process, so the process
//! reading alone would let a scan with two resident components stay under the ceiling while the
//! machine is far over it. [`HelperMemoryProbe`] adds every live helper's resident set to a
//! per-process reading. A cgroup reading already charges the children, so it is left as it is: adding
//! them twice would throttle the scan for memory it is not holding.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use basemind_engine::memory_probe::{MemoryProbe, ProbeSetting};
use basemind_engine::sysres::{self, MemoryReading, MemorySource};

use super::Supervisor;

/// One MiB in bytes.
const MIB: u64 = 1024 * 1024;

/// The scan's memory probe with every helper's resident set added on top.
pub struct HelperMemoryProbe {
    supervisor: Weak<Supervisor>,
    /// The helper total the last reading added, for the scan's memory line.
    helper_bytes: AtomicU64,
}

impl HelperMemoryProbe {
    /// A probe over `supervisor`. The probe holds it weakly, so a probe outliving the supervisor
    /// reports the process reading alone rather than keeping helpers alive.
    #[must_use]
    pub fn new(supervisor: &Arc<Supervisor>) -> Arc<Self> {
        Arc::new(Self {
            supervisor: Arc::downgrade(supervisor),
            helper_bytes: AtomicU64::new(0),
        })
    }

    /// The helper bytes the last reading added.
    #[must_use]
    pub fn last_helper_bytes(&self) -> u64 {
        self.helper_bytes.load(Ordering::Relaxed)
    }
}

impl MemoryProbe for HelperMemoryProbe {
    fn reading(&self) -> Option<MemoryReading> {
        let mut reading = sysres::memory_reading()?;
        let helper_mb = match &reading.source {
            // The cgroup already charges the children; adding them would double-count.
            MemorySource::CgroupV2 | MemorySource::CgroupV1 => None,
            MemorySource::ProcSelf | MemorySource::MachTaskInfo | MemorySource::WindowsProcess => {
                self.supervisor.upgrade().and_then(|supervisor| supervisor.helper_mb())
            }
        };
        let bytes = helper_mb.unwrap_or(0).saturating_mul(MIB);
        self.helper_bytes.store(bytes, Ordering::Relaxed);
        reading.used_bytes = reading.used_bytes.saturating_add(bytes);
        Some(reading)
    }
}

/// The probe setting an engine builder installs so one scan's footprint gate counts its helpers.
#[must_use]
pub fn probe_setting(supervisor: &Arc<Supervisor>) -> ProbeSetting {
    ProbeSetting::new(HelperMemoryProbe::new(supervisor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_whose_supervisor_is_gone_adds_no_helper_bytes() {
        let probe = HelperMemoryProbe {
            supervisor: Weak::new(),
            helper_bytes: AtomicU64::new(0),
        };
        let _ = probe.reading();
        assert_eq!(probe.last_helper_bytes(), 0);
    }
}
