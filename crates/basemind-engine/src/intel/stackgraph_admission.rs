//! Memory-weighted admission for stack-graph builds, and the counters the resolve pass reports.
//!
//! A stack-graph build plus its partial-path stitching holds memory in proportion to the file, and
//! a few large files stitching at once grew the process from ~2 GB to >11 GB. A fixed slot count
//! bounded that by serialising every file, small ones included, so on a many-core machine most
//! workers idled on the slot. Here each build holds a *permit weighted by its estimated cost*
//! against a byte budget: small files pass in parallel up to the budget, and only large ones queue.
//!
//! Rules that keep it correct:
//!
//! - A permit larger than the whole budget is clamped to the budget, and a permit is always
//!   admitted when nothing else is held, so an oversized file runs alone and never deadlocks.
//! - Waiters are admitted in arrival order, so a large file cannot be starved by a stream of small
//!   ones slipping past it.
//! - The weight is an estimate, and a small pathological file can cost far more than it weighs while
//!   freed pages linger in each worker's heap. So every build weighs at least [`MIN_WEIGHT_BYTES`],
//!   which caps concurrency at about the budget divided by that floor however small the files are.
//! - The weight still cannot see what a build really costs (a pathological small file up to its
//!   step and phase caps, plus pages freed into a worker's heap that have not been collected). So
//!   once a footprint ceiling is set, a build is also held back while the process's measured
//!   footprint is at or over it, and re-checks as memory falls. A build is still always admitted
//!   when nothing else is held, so the gate cannot stall the scan.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Budget used until the scan configures one from the footprint setting: the memory the previous
/// two-slot rule allowed for stitching (about 1 GB each).
pub(super) const DEFAULT_BUDGET_BYTES: usize = 2 << 30;

/// Smallest budget a configured footprint may yield, so a tiny footprint setting still lets
/// ordinary files through side by side.
const MIN_BUDGET_BYTES: usize = 256 << 20;

/// Largest budget when no footprint ceiling is known, and the floor of the cap a ceiling may
/// raise (see [`max_budget_bytes`]). Admitted builds are live at once, so the budget is the
/// stitching phase's memory ceiling whatever the machine has: a quarter of a large footprint would
/// otherwise let the pass grow by that much. Ordinary files weigh tens of megabytes each, so the
/// cap still admits more builds than the pool has workers.
pub(super) const MAX_BUDGET_BYTES: usize = 4 << 30;

/// Divisor of the footprint ceiling that raises the cap above [`MAX_BUDGET_BYTES`]: past 32 GiB
/// the cap grows with the ceiling at an eighth of it.
const CAP_FOOTPRINT_SHARE: u64 = 8;

/// The cap for a footprint ceiling of `limit_mb` MiB: [`MAX_BUDGET_BYTES`], or an eighth of the
/// ceiling when that is more.
pub(super) fn max_budget_bytes(limit_mb: u64) -> usize {
    let eighth = usize::try_from(limit_mb.saturating_mul(1 << 20) / CAP_FOOTPRINT_SHARE).unwrap_or(usize::MAX);
    eighth.max(MAX_BUDGET_BYTES)
}

/// Divisor applied to the footprint ceiling: stitching may hold a quarter of the process budget,
/// leaving the rest to extraction, parsing and the index.
const FOOTPRINT_SHARE: u64 = 4;

/// Least weight any build holds, so a swarm of tiny files cannot all be admitted at once: tiny
/// files can still cost hundreds of megabytes of transient memory each. Clamped to the budget, so
/// an oversized or floor-weight file is still admitted alone and never deadlocks.
pub(super) const MIN_WEIGHT_BYTES: usize = 256 << 20;

/// Estimated transient bytes held per source byte while a file is built and stitched. Measured
/// large files (100-200 KB) hold 1-2 GB, about 10 KB per byte; the estimate is deliberately a little
/// under that because the step, path and phase caps bound the pathological tail.
pub(super) const BYTES_PER_SOURCE_BYTE: usize = 8 * 1024;

/// Numerator and denominator of the share of the footprint ceiling above which new builds wait:
/// two thirds leaves the rest as headroom for the builds already running and for the stages that
/// follow, whose peak the gate does not see.
const CEILING_SHARE: (u64, u64) = (2, 3);

/// How often a waiter re-reads the footprint while it is the only thing holding a build back:
/// freed pages lower the reading without releasing a permit, so nothing would wake it otherwise.
const RECHECK: Duration = Duration::from_millis(50);

/// The footprint, in bytes, above which a build waits for a footprint ceiling of `limit_mb` MiB;
/// `0` (no gate) when no ceiling is known.
pub(super) fn admit_ceiling_for_footprint_mb(limit_mb: u64) -> u64 {
    limit_mb
        .saturating_mul(1 << 20)
        .saturating_mul(CEILING_SHARE.0)
        / CEILING_SHARE.1
}

/// The budget for a footprint ceiling of `limit_mb` MiB, between [`MIN_BUDGET_BYTES`] and
/// [`max_budget_bytes`]; `0` (no ceiling known) is the default.
pub(super) fn budget_for_footprint_mb(limit_mb: u64) -> usize {
    if limit_mb == 0 {
        return DEFAULT_BUDGET_BYTES;
    }
    let bytes = limit_mb.saturating_mul(1 << 20) / FOOTPRINT_SHARE;
    usize::try_from(bytes)
        .unwrap_or(usize::MAX)
        .clamp(MIN_BUDGET_BYTES, max_budget_bytes(limit_mb))
}

/// Estimated admission weight of a file of `source_len` bytes, never under [`MIN_WEIGHT_BYTES`].
pub(super) fn weight_for(source_len: usize) -> usize {
    source_len.saturating_mul(BYTES_PER_SOURCE_BYTE).max(MIN_WEIGHT_BYTES)
}

#[derive(Default)]
struct State {
    /// Sum of the weights currently held.
    used: usize,
    /// Next arrival ticket to hand out.
    next_ticket: u64,
    /// Ticket that may be admitted next.
    serving: u64,
}

/// A byte budget shared by concurrent stack-graph builds.
pub(super) struct Admission {
    budget: AtomicUsize,
    state: Mutex<State>,
    freed: Condvar,
    waited_nanos: AtomicU64,
    /// Measured footprint in bytes at or above which new builds wait; `0` disables the gate.
    ceiling: AtomicU64,
    /// Reads the process footprint; `None` means unknown, which admits.
    footprint: fn() -> Option<u64>,
}

/// Weight held against an [`Admission`] until dropped.
pub(super) struct Permit<'a> {
    admission: &'a Admission,
    weight: usize,
}

impl Permit<'_> {
    /// The weight this permit holds, after clamping to the budget.
    #[cfg(test)]
    pub(super) fn weight(&self) -> usize {
        self.weight
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.admission.lock();
        state.used = state.used.saturating_sub(self.weight);
        drop(state);
        self.admission.freed.notify_all();
    }
}

impl Admission {
    /// An admission holding at most `budget` bytes of weight at once.
    pub(super) const fn new(budget: usize) -> Self {
        Self::with_footprint_reader(budget, crate::sysres::phys_footprint)
    }

    /// [`Admission::new`] reading the footprint through `footprint`, so a test can drive it.
    pub(super) const fn with_footprint_reader(budget: usize, footprint: fn() -> Option<u64>) -> Self {
        Self {
            budget: AtomicUsize::new(budget),
            state: Mutex::new(State {
                used: 0,
                next_ticket: 0,
                serving: 0,
            }),
            freed: Condvar::new(),
            waited_nanos: AtomicU64::new(0),
            ceiling: AtomicU64::new(0),
            footprint,
        }
    }

    /// Hold new builds back while the measured footprint is at or over `bytes` (`0` disables).
    pub(super) fn set_footprint_ceiling(&self, bytes: u64) {
        self.ceiling.store(bytes, Relaxed);
        self.freed.notify_all();
    }

    /// Weight currently held, in bytes.
    pub(super) fn in_use(&self) -> usize {
        self.lock().used
    }

    /// Replace the budget. Permits already held keep their weight.
    pub(super) fn set_budget(&self, budget: usize) {
        self.budget.store(budget.max(1), Relaxed);
        self.freed.notify_all();
    }

    pub(super) fn budget(&self) -> usize {
        self.budget.load(Relaxed)
    }

    /// Total time callers spent parked in [`Admission::acquire`].
    pub(super) fn waited(&self) -> Duration {
        Duration::from_nanos(self.waited_nanos.load(Relaxed))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A weight clamped into `1..=budget`, so any file can eventually be admitted.
    fn clamp(&self, weight: usize) -> usize {
        weight.clamp(1, self.budget().max(1))
    }

    /// Whether the measured footprint leaves room for another build.
    fn under_ceiling(&self) -> bool {
        let ceiling = self.ceiling.load(Relaxed);
        ceiling == 0 || (self.footprint)().is_none_or(|used| used < ceiling)
    }

    /// Whether `weight` may be admitted beside what is held: always when nothing is held, else when
    /// it fits the budget and the footprint is under the ceiling.
    fn fits(&self, state: &State, weight: usize) -> bool {
        state.used == 0 || (state.used.saturating_add(weight) <= self.budget() && self.under_ceiling())
    }

    /// Park until a permit drops or, with a footprint gate set, until it is time to read the
    /// footprint again.
    fn park<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        if self.ceiling.load(Relaxed) == 0 {
            return self.freed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        self.freed
            .wait_timeout(state, RECHECK)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// Block until `weight` fits, in arrival order, and hold it until the permit drops.
    pub(super) fn acquire(&self, weight: usize) -> Permit<'_> {
        let weight = self.clamp(weight);
        let mut state = self.lock();
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        let mut parked_since: Option<Instant> = None;
        while state.serving != ticket || !self.fits(&state, weight) {
            parked_since.get_or_insert_with(Instant::now);
            state = self.park(state);
        }
        state.used += weight;
        state.serving += 1;
        drop(state);
        self.freed.notify_all();
        if let Some(since) = parked_since {
            let nanos = u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.waited_nanos.fetch_add(nanos, Relaxed);
        }
        Permit {
            admission: self,
            weight,
        }
    }

    /// Take `weight` now if it fits and nobody is queued; never blocks.
    #[cfg(test)]
    pub(super) fn try_acquire(&self, weight: usize) -> Option<Permit<'_>> {
        let weight = self.clamp(weight);
        let mut state = self.lock();
        if state.serving != state.next_ticket || !self.fits(&state, weight) {
            return None;
        }
        state.used += weight;
        Some(Permit {
            admission: self,
            weight,
        })
    }
}

/// The process-wide admission every stack-graph build passes through.
pub(super) static ADMISSION: Admission = Admission::new(DEFAULT_BUDGET_BYTES);

/// Why a file skipped the stack-graph engine, or how the engine ended, counted per process.
static RESOLVED: AtomicU64 = AtomicU64::new(0);
static FALLBACK_LARGE: AtomicU64 = AtomicU64::new(0);
static FALLBACK_BUDGET: AtomicU64 = AtomicU64::new(0);

/// Counts of how the stack-graph engine handled files since the last [`take_stats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResolveStats {
    /// Files resolved by the stack-graph engine.
    pub stackgraph: u64,
    /// Files sent to the tree-sitter locals engine for being large or minified.
    pub fallback_large: u64,
    /// Files whose stack-graph build was abandoned for a time, step, path or phase budget, or any
    /// other failure, and fell back to the locals engine.
    pub fallback_budget: u64,
    /// Milliseconds workers spent queued for admission.
    pub slot_wait_ms: u64,
}

/// Outcome recorded for one file.
#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Resolved,
    FallbackLarge,
    FallbackBudget,
}

pub(super) fn record(outcome: Outcome) {
    let counter = match outcome {
        Outcome::Resolved => &RESOLVED,
        Outcome::FallbackLarge => &FALLBACK_LARGE,
        Outcome::FallbackBudget => &FALLBACK_BUDGET,
    };
    counter.fetch_add(1, Relaxed);
}

/// The counters now, without resetting them.
pub fn snapshot_stats() -> ResolveStats {
    ResolveStats {
        stackgraph: RESOLVED.load(Relaxed),
        fallback_large: FALLBACK_LARGE.load(Relaxed),
        fallback_budget: FALLBACK_BUDGET.load(Relaxed),
        slot_wait_ms: u64::try_from(ADMISSION.waited().as_millis()).unwrap_or(u64::MAX),
    }
}

/// The counters now, reset to zero so the next resolve pass starts from nothing.
pub fn take_stats() -> ResolveStats {
    ResolveStats {
        stackgraph: RESOLVED.swap(0, Relaxed),
        fallback_large: FALLBACK_LARGE.swap(0, Relaxed),
        fallback_budget: FALLBACK_BUDGET.swap(0, Relaxed),
        slot_wait_ms: u64::try_from(Duration::from_nanos(ADMISSION.waited_nanos.swap(0, Relaxed)).as_millis())
            .unwrap_or(u64::MAX),
    }
}

#[cfg(test)]
#[path = "stackgraph_admission_tests.rs"]
mod tests;
