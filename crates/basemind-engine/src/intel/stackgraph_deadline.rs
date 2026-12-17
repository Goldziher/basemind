//! The per-file wall-clock deadline and count caps of the stack-graph build and stitch.

use super::caps;
use super::{DegradedReason, FailureCause, StackgraphFailure};

/// Per-file wall-clock budget shared by the stack-graph build and both partial-path stitcher
/// passes. The parse step is already timeout-bounded (`parse_with_default_timeout`); this bounds the
/// graph construction + path-stitching that follow, which are worst-case combinatorial in scope
/// nesting / reference count, so a crafted or pathological file (within `max_file_bytes`) can't pin
/// a scanner rayon worker indefinitely. On expiry the call errors and `resolve_stackgraph` degrades
/// to the tree-sitter `locals` fallback. Generous enough to never trip on legitimate source.
pub(super) const STACKGRAPH_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Cap on partial paths one file may produce before resolution is abandoned. The wall-clock budget
/// does not bound memory: several scan workers each stitching a pathological file for 5 s grew the
/// process from ~2 GB to >11 GB on a large monorepo. Legitimate files stay orders of magnitude below.
pub(super) const MAX_PARTIAL_PATHS: usize = 50_000;

/// Default cap on graph-builder steps (one per executed `.tsg` statement) per file; see [`caps::caps_for`].
/// A wall-clock budget alone let four parallel workers each reach several GB on files of 3-12 KB.
pub(super) const MAX_STEPS: usize = 600_000;

/// Upper bound on the extension work (candidate paths appended) one stitching phase performs before
/// it yields to the cancellation check, and so the bound that actually limits memory. The vendored
/// stitcher polls its flag once per *phase*, and an unbounded phase on a file whose path frontier
/// multiplies each level could allocate gigabytes between two polls, so [`MAX_STEPS`] and
/// [`MAX_PARTIAL_PATHS`] never got to trip. Unfinished work stays queued for the next phase, so the
/// paths found are unchanged. Small enough that one phase is ~100 KB of transient state.
pub(super) const STITCH_PHASE_WORK: usize = 256;

/// Default stitching phases one file may run (both passes together) before resolution is abandoned; see
/// [`caps::caps_for`]. With [`STITCH_PHASE_WORK`] this caps the extension work per file at about one
/// million candidate paths, bounding the per-file arenas. A file that hits it degrades to `locals`.
pub(super) const MAX_STITCH_PHASES: usize = 4_096;

/// The `at` label the vendored stitcher passes to its cancellation flag once per phase.
pub(super) const STITCH_PHASE_CHECK: &str = "finding complete partial paths";

/// A shared wall-clock deadline implementing both the `stack_graphs` and `tree_sitter_stack_graphs`
/// `CancellationFlag` traits (identical `check` shape, distinct error types), so one budget covers
/// the build + both stitcher passes of a single file.
pub(super) struct Deadline {
    pub(super) limit: std::time::Duration,
    pub(super) start: std::time::Instant,
    /// Partial paths produced so far across the stitcher passes; see [`MAX_PARTIAL_PATHS`].
    pub(super) paths: std::sync::atomic::AtomicUsize,
    /// Graph-builder cancellation checks so far — one per executed statement.
    pub(super) steps: std::sync::atomic::AtomicUsize,
    /// Stitching phases started so far; see [`MAX_STITCH_PHASES`].
    pub(super) phases: std::sync::atomic::AtomicUsize,
    /// The step and phase caps this file runs under.
    pub(super) caps: caps::Caps,
    /// Set once the clock budget is seen spent, so later polls answer without reading the clock.
    pub(super) timed_out: std::sync::atomic::AtomicBool,
}

/// The clock is read on one poll in this many: a poll comes once per executed statement, and reading
/// the clock each time cost more CPU than the statement.
const CLOCK_POLL_EVERY: usize = 64;

impl Deadline {
    pub(super) fn start(limit: std::time::Duration) -> Self {
        Self {
            limit,
            start: std::time::Instant::now(),
            paths: std::sync::atomic::AtomicUsize::new(0),
            steps: std::sync::atomic::AtomicUsize::new(0),
            phases: std::sync::atomic::AtomicUsize::new(0),
            caps: caps::Caps::DEFAULT,
            timed_out: std::sync::atomic::AtomicBool::new(false),
        }
    }
    /// Count one produced path; the stitchers keep every path in an arena, so this is the memory
    /// proxy that a wall-clock budget alone cannot provide.
    pub(super) fn note_path(&self) {
        self.paths.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    /// True once a budget is spent. `stitching` selects which counter this poll advances: the
    /// vendored stitcher polls once per phase, the graph builder once per statement.
    pub(super) fn expired(&self, stitching: bool) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let (seen, over_count) = if stitching {
            let seen = self.phases.fetch_add(1, Relaxed);
            (seen, seen > self.caps.phases)
        } else {
            let seen = self.steps.fetch_add(1, Relaxed);
            (seen, seen > self.caps.steps)
        };
        over_count || self.paths.load(Relaxed) > MAX_PARTIAL_PATHS || self.clock_spent(seen)
    }

    /// True once the wall-clock budget is spent; reads the clock on one poll in [`CLOCK_POLL_EVERY`]
    /// (the first poll included) and remembers a spent budget.
    pub(super) fn clock_spent(&self, poll: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.timed_out.load(Relaxed) {
            return true;
        }
        if !poll.is_multiple_of(CLOCK_POLL_EVERY) {
            return false;
        }
        let spent = self.start.elapsed() > self.limit;
        if spent {
            self.timed_out.store(true, Relaxed);
        }
        spent
    }

    /// Why a failed build or stitch gave up: a spent count cap is [`DegradedReason::NodeCap`], a
    /// spent clock [`DegradedReason::Timeout`], and neither is an engine [`DegradedReason::Error`].
    pub(super) fn failure(&self, detail: String) -> StackgraphFailure {
        use std::sync::atomic::Ordering::Relaxed;
        // The counters hold the polls made, and `expired` cancels on the value before its own
        // increment, so a count-cancelled poll leaves at least `MAX + 2`; `MAX + 1` is the poll the
        // clock cancelled while the count was still within budget.
        let (reason, cause) = if self.steps.load(Relaxed) > self.caps.steps + 1 {
            (DegradedReason::NodeCap, FailureCause::StepCap)
        } else if self.phases.load(Relaxed) > self.caps.phases + 1 {
            (DegradedReason::NodeCap, FailureCause::StitchCap)
        } else if self.paths.load(Relaxed) > MAX_PARTIAL_PATHS {
            (DegradedReason::NodeCap, FailureCause::PathCap)
        } else if self.start.elapsed() > self.limit {
            (DegradedReason::Timeout, FailureCause::Deadline)
        } else {
            (DegradedReason::Error, FailureCause::Other)
        };
        StackgraphFailure { reason, cause, detail }
    }

    /// Counters for the debug log, so a file that tripped a budget can be told from one that did not.
    pub(super) fn summary(&self) -> String {
        use std::sync::atomic::Ordering::Relaxed;
        format!(
            "steps={} phases={} paths={} elapsed_ms={}",
            self.steps.load(Relaxed),
            self.phases.load(Relaxed),
            self.paths.load(Relaxed),
            self.start.elapsed().as_millis()
        )
    }
}

impl stack_graphs::CancellationFlag for Deadline {
    fn check(&self, at: &'static str) -> Result<(), stack_graphs::CancellationError> {
        if self.expired(at == STITCH_PHASE_CHECK) {
            return Err(stack_graphs::CancellationError(at));
        }
        Ok(())
    }
}

impl tree_sitter_stack_graphs::CancellationFlag for Deadline {
    fn check(&self, at: &'static str) -> Result<(), tree_sitter_stack_graphs::CancellationError> {
        if self.expired(false) {
            return Err(tree_sitter_stack_graphs::CancellationError(at));
        }
        Ok(())
    }
}
