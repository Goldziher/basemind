//! Per-phase peak memory of one scan.
//!
//! The `memory` log lines show the footprint over time but leave the phase attribution to whoever
//! reads them next to the breadcrumb. [`PhasePeaks`] folds the same samples into the phase the scan
//! was in when each was taken, so the scan report can state "extract peaked at 500 MB, resolve at
//! 5.5 GB" without a log trawl. The phases are the `PHASE_*` vocabulary of [`crate::scan_evidence`].
//!
//! Peaks are the highest *footprint* ([`crate::sysres::MemoryReading::used_bytes`], the same figure
//! the `memory` line prints as `rss_mb`) seen by the sampler thread plus one sample at each phase
//! boundary, so a transient shorter than the sampling interval can still be missed.
//!
//! The footprint is not the process's resident set: under a cgroup limit it is the working set with
//! reclaimable page cache subtracted, so mapped blobs and index files the scan touched are counted
//! in the kernel's peak RSS but not in any footprint sample. The kernel's own high-water mark closes
//! that gap: [`PhasePeaks::observe_process_peak`] charges each new high to the phase the scan was in
//! when the sampler first saw it. A phase's `peak_bytes` is therefore the larger of its sampled
//! footprints and the process highs first observed during it; a phase that stays below an earlier
//! phase's process high reports its sampled footprint only, so the figure is not a phase-local RSS
//! bound.
//!
//! Each phase also carries the wall time spent in it, so a slow scan names its slow phase the same
//! way a large one names its large phase. A phase gets a row from its time alone, so a platform with
//! no memory reading still reports where the scan spent its time (with a peak of 0).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

/// Peak footprint observed while the scan was in `phase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhasePeak {
    /// One of the `PHASE_*` names in [`crate::scan_evidence`].
    pub phase: &'static str,
    /// Highest footprint sampled during the phase, or the process high first observed during it,
    /// in bytes; 0 when no reading was available.
    pub peak_bytes: u64,
    /// Wall time spent in the phase so far, in milliseconds.
    pub millis: u64,
}

#[derive(Debug)]
struct Inner {
    current: &'static str,
    entered: Instant,
    peaks: Vec<PhasePeak>,
    /// Highest kernel-reported process peak seen so far; only a rise is charged to a phase.
    process_high: u64,
}

impl Inner {
    fn peak_mut(&mut self, phase: &'static str) -> &mut PhasePeak {
        match self.peaks.iter().position(|p| p.phase == phase) {
            Some(at) => &mut self.peaks[at],
            None => {
                self.peaks.push(PhasePeak {
                    phase,
                    peak_bytes: 0,
                    millis: 0,
                });
                let last = self.peaks.len() - 1;
                &mut self.peaks[last]
            }
        }
    }

    /// Charge the time since the current phase was entered to it and restart the clock.
    fn charge_elapsed(&mut self) {
        let now = Instant::now();
        let spent = u64::try_from(now.duration_since(self.entered).as_millis()).unwrap_or(u64::MAX);
        self.entered = now;
        let phase = self.current;
        let peak = self.peak_mut(phase);
        peak.millis = peak.millis.saturating_add(spent);
    }
}

/// Shared handle: the scan advances the phase, the sampler thread feeds readings. Cloning shares
/// the same tally.
#[derive(Debug, Clone)]
pub struct PhasePeaks {
    inner: Arc<Mutex<Inner>>,
}

impl Default for PhasePeaks {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                current: crate::scan_evidence::PHASE_STARTING,
                entered: Instant::now(),
                peaks: Vec::new(),
                process_high: 0,
            })),
        }
    }
}

impl PhasePeaks {
    /// Switch to `phase` and take a boundary sample so a phase shorter than the sampling interval
    /// still records a value.
    pub fn enter(&self, phase: &'static str) {
        let mut inner = self.lock();
        inner.charge_elapsed();
        inner.current = phase;
        drop(inner);
        self.sample_now();
    }

    /// Fold one footprint reading into the current phase.
    pub fn observe(&self, bytes: u64) {
        let mut inner = self.lock();
        let phase = inner.current;
        let peak = inner.peak_mut(phase);
        peak.peak_bytes = peak.peak_bytes.max(bytes);
    }

    /// Fold the kernel's process peak RSS into the current phase when it is a new high. The kernel
    /// figure never falls, so an unchanged value belongs to an earlier phase and is ignored.
    pub fn observe_process_peak(&self, peak_bytes: u64) {
        let mut inner = self.lock();
        if peak_bytes <= inner.process_high {
            return;
        }
        inner.process_high = peak_bytes;
        let phase = inner.current;
        let peak = inner.peak_mut(phase);
        peak.peak_bytes = peak.peak_bytes.max(peak_bytes);
    }

    /// Read the footprint and the process peak now and fold both in. A platform with no reading
    /// contributes nothing.
    pub fn sample_now(&self) {
        if let Some(reading) = crate::sysres::memory_reading() {
            self.observe(reading.used_bytes);
        }
        if let Some(peak) = crate::sysres::sample().peak_bytes {
            self.observe_process_peak(peak);
        }
    }

    /// The peaks so far, in the order the phases were first observed, with the current phase
    /// charged up to now.
    pub fn snapshot(&self) -> Vec<PhasePeak> {
        let mut inner = self.lock();
        inner.charge_elapsed();
        inner.peaks.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `enter` also takes a real boundary sample, so injected values are chosen far from any real
    /// footprint: `u64::MAX` marks the phase that received it.
    #[test]
    fn readings_fold_into_the_phase_that_was_current() {
        let peaks = PhasePeaks::default();
        peaks.enter("extract");
        peaks.observe(u64::MAX);
        peaks.observe(1);
        peaks.enter("resolve");
        peaks.observe(1);

        let snap = peaks.snapshot();
        let of = |phase: &str| snap.iter().find(|p| p.phase == phase).map(|p| p.peak_bytes);
        assert_eq!(of("extract"), Some(u64::MAX), "extract keeps its own maximum");
        assert!(
            of("resolve") < Some(u64::MAX),
            "extract readings do not leak into resolve"
        );
    }

    #[test]
    fn a_new_process_peak_is_charged_to_the_phase_that_reached_it() {
        let peaks = PhasePeaks::default();
        peaks.enter("extract");
        peaks.observe_process_peak(u64::MAX - 1);
        peaks.enter("resolve");
        peaks.observe_process_peak(u64::MAX - 1);

        let snap = peaks.snapshot();
        let of = |phase: &str| snap.iter().find(|p| p.phase == phase).map(|p| p.peak_bytes);
        assert_eq!(of("extract"), Some(u64::MAX - 1), "the phase that set the high owns it");
        assert!(
            of("resolve") < Some(u64::MAX - 1),
            "an unchanged process peak is not re-charged to a later phase"
        );
    }

    #[test]
    fn a_higher_process_peak_in_a_later_phase_is_charged_there() {
        let peaks = PhasePeaks::default();
        peaks.enter("extract");
        peaks.observe_process_peak(u64::MAX - 2);
        peaks.enter("resolve");
        peaks.observe_process_peak(u64::MAX - 1);

        let snap = peaks.snapshot();
        let of = |phase: &str| snap.iter().find(|p| p.phase == phase).map(|p| p.peak_bytes);
        assert_eq!(of("extract"), Some(u64::MAX - 2));
        assert_eq!(of("resolve"), Some(u64::MAX - 1));
    }

    #[test]
    fn a_process_peak_never_lowers_a_phase_footprint_peak() {
        let peaks = PhasePeaks::default();
        peaks.enter("extract");
        peaks.observe(u64::MAX);
        peaks.observe_process_peak(u64::MAX - 1);
        let snap = peaks.snapshot();
        assert_eq!(
            snap.iter().find(|p| p.phase == "extract").map(|p| p.peak_bytes),
            Some(u64::MAX)
        );
    }

    #[test]
    fn a_clone_shares_the_tally_with_the_sampler() {
        let peaks = PhasePeaks::default();
        let sampler = peaks.clone();
        peaks.enter("flush");
        sampler.observe(u64::MAX);
        let snap = peaks.snapshot();
        assert_eq!(
            snap.iter().find(|p| p.phase == "flush").map(|p| p.peak_bytes),
            Some(u64::MAX)
        );
    }

    #[test]
    fn a_phase_with_no_memory_reading_still_gets_a_timing_row() {
        let peaks = PhasePeaks::default();
        {
            let mut inner = peaks.lock();
            inner.current = "extract";
            inner.entered = Instant::now() - std::time::Duration::from_millis(50);
        }
        let snap = peaks.snapshot();
        let row = snap.iter().find(|p| p.phase == "extract").expect("a timing row");
        assert_eq!(row.peak_bytes, 0);
        assert!(row.millis >= 50, "got {}", row.millis);
    }

    #[test]
    fn time_is_charged_to_the_phase_it_was_spent_in() {
        let peaks = PhasePeaks::default();
        peaks.enter("extract");
        std::thread::sleep(std::time::Duration::from_millis(30));
        peaks.enter("flush");
        let snap = peaks.snapshot();
        let millis = |phase: &str| snap.iter().find(|p| p.phase == phase).map(|p| p.millis);
        assert!(millis("extract") >= Some(30), "extract got {:?}", millis("extract"));
        assert!(millis("flush") < Some(30), "flush got {:?}", millis("flush"));
    }
}
