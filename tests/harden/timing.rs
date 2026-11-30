//! Timing and resource readings the harness records beside each scan: per-phase wall time and peak
//! footprint, process CPU seconds, and the process's peak resident set.

use std::time::Duration;

use basemind::scan_phase_peaks::PhasePeak;

/// Wall time and peak footprint of one scan phase, as it appears in the NDJSON record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PhaseRecord {
    pub phase: String,
    pub millis: u64,
    pub peak_bytes: u64,
}

/// The phases of one scan report, in the order they ran.
pub fn phase_records(peaks: &[PhasePeak]) -> Vec<PhaseRecord> {
    peaks
        .iter()
        .map(|peak| PhaseRecord {
            phase: peak.phase.to_owned(),
            millis: peak.millis,
            peak_bytes: peak.peak_bytes,
        })
        .collect()
}

/// User and system CPU seconds the process spent over an interval.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct CpuSecs {
    pub user: f64,
    pub sys: f64,
}

/// Cumulative CPU time of this process, or `None` where the platform offers no reading.
#[derive(Debug, Clone, Copy)]
pub struct CpuClock {
    user: Duration,
    sys: Duration,
}

impl CpuClock {
    /// Read the process's cumulative user and system CPU time.
    #[cfg(unix)]
    pub fn now() -> Option<Self> {
        // SAFETY: `getrusage` fills the zeroed `rusage` it is given; only the time fields are read.
        let usage = unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
                return None;
            }
            usage
        };
        Some(Self {
            user: timeval(usage.ru_utime),
            sys: timeval(usage.ru_stime),
        })
    }

    /// No CPU reading is taken outside Unix.
    #[cfg(not(unix))]
    pub fn now() -> Option<Self> {
        None
    }

    /// CPU seconds spent between `earlier` and this reading.
    pub fn since(self, earlier: Self) -> CpuSecs {
        CpuSecs {
            user: self.user.saturating_sub(earlier.user).as_secs_f64(),
            sys: self.sys.saturating_sub(earlier.sys).as_secs_f64(),
        }
    }
}

#[cfg(unix)]
fn timeval(tv: libc::timeval) -> Duration {
    Duration::new(tv.tv_sec.max(0) as u64, (tv.tv_usec.max(0) as u32).saturating_mul(1000))
}

/// The process's peak resident set so far, in bytes.
pub fn peak_rss_bytes() -> Option<u64> {
    basemind::sysres::sample().peak_bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_records_keep_order_and_values() {
        let peaks = [
            PhasePeak {
                phase: "candidates",
                peak_bytes: 10,
                millis: 3,
            },
            PhasePeak {
                phase: "extract",
                peak_bytes: 20,
                millis: 7,
            },
        ];
        let records = phase_records(&peaks);
        assert_eq!(
            records,
            vec![
                PhaseRecord {
                    phase: "candidates".into(),
                    millis: 3,
                    peak_bytes: 10
                },
                PhaseRecord {
                    phase: "extract".into(),
                    millis: 7,
                    peak_bytes: 20
                },
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn cpu_clock_does_not_run_backwards() {
        let first = CpuClock::now().expect("getrusage");
        let spin = (0..2_000_000u64).fold(0u64, |acc, n| acc.wrapping_add(n * n));
        assert_ne!(spin, 1);
        let delta = CpuClock::now().expect("getrusage").since(first);
        assert!(delta.user >= 0.0 && delta.sys >= 0.0);
    }
}
