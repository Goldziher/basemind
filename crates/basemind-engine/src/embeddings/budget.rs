//! Memory sizing of the embedder: what a resident-memory ceiling allows, and how a running pass
//! backs off under pressure.
//!
//! Two pure decisions and one gauge:
//!
//! - [`plan`] maps a ceiling and the model's width to a padded-token budget per call and a number
//!   of concurrent calls, shrinking the batch before it gives up concurrency, and concurrency before
//!   it fails. It never answers "no": the floor is one full-length text per call, on one call.
//! - [`next_budget`] is the back-off rule: halve the budget while the process is near the ceiling,
//!   grow it back by a quarter once there is room, hold in between.
//! - [`Governor`] holds the current budget between windows so the rule applies across the many
//!   short-lived embedders a scan builds.
//!
//! The byte figures are a model of the ONNX runtime, not a measurement: activations per padded
//! position and weights per squared hidden width. They are deliberately on the high side, so the
//! plan errs towards smaller calls, and the back-off corrects the rest from the real footprint.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Smallest padded-token budget the plan or the back-off picks: one full-length text per call.
pub(super) const MIN_BATCH_TOKENS: usize = super::windows::MODEL_MAX_TOKENS;

/// `f32` values of activations the runtime holds per padded position per unit of hidden width
/// (query, key, value, the attention scores and the 4x feed-forward expansion, plus temporaries).
const ACTIVATION_FLOATS_PER_HIDDEN: u64 = 40;

/// Bytes per `f32`.
const F32_BYTES: u64 = 4;

/// Resident weight bytes per square of the hidden width. A 768-wide base model (about 440 MB)
/// measures 740; a 1024-wide large one (about 1.3 GB) 1280. The larger figure keeps a large model
/// from being planned as a small one.
const WEIGHT_BYTES_PER_HIDDEN_SQUARED: u64 = 1280;

/// Share of the ceiling, as a fraction, above which the back-off halves the budget.
const SHRINK_ABOVE: (u64, u64) = (7, 8);

/// Share of the ceiling below which the back-off grows the budget back.
const GROW_BELOW: (u64, u64) = (5, 8);

/// Activation bytes of one padded token position for a model `hidden` wide.
pub(super) fn bytes_per_position(hidden: usize) -> u64 {
    (hidden as u64).saturating_mul(ACTIVATION_FLOATS_PER_HIDDEN * F32_BYTES)
}

/// Resident bytes of the weights of a model `hidden` wide.
pub(super) fn weight_bytes(hidden: usize) -> u64 {
    let hidden = hidden as u64;
    hidden
        .saturating_mul(hidden)
        .saturating_mul(WEIGHT_BYTES_PER_HIDDEN_SQUARED)
}

/// The `(threads, batch_tokens)` to build a `preset` embedder with so that `threads` concurrent calls
/// fit in `ceiling_bytes`: [`plan`] for the preset's width, with `threads` resolved (`0` = auto). An
/// unknown preset keeps the inputs.
pub fn memory_plan(preset: &str, ceiling_bytes: Option<u64>, batch_tokens: usize, threads: usize) -> (usize, usize) {
    let threads = super::resolve_embed_threads(threads);
    match super::known_preset_dimension(preset) {
        Ok(hidden) => {
            let plan = plan(ceiling_bytes, usize::from(hidden), batch_tokens, threads);
            (plan.concurrency, plan.batch_tokens)
        }
        Err(_) => (threads, batch_tokens),
    }
}

/// What the embedder may run with: padded token positions per call, and calls in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EmbedPlan {
    /// Padded token positions per model call.
    pub batch_tokens: usize,
    /// Model calls in flight at once; the embed pool's width.
    pub concurrency: usize,
}

/// Size the embedder for a resident-memory `ceiling_bytes` (`None`: unbounded) and a model
/// `hidden` wide, given the configured `batch_tokens` and `threads` (the widest it may run).
///
/// The room is the ceiling less the weights. The batch shrinks first, to what `threads` calls fit
/// in; when even the floor batch does not fit that many calls, concurrency drops to what does, and
/// to one at the least. A ceiling below the weights alone still yields the floor plan: the scan
/// runs slowly and the back-off keeps it from growing, rather than failing.
pub(super) fn plan(ceiling_bytes: Option<u64>, hidden: usize, batch_tokens: usize, threads: usize) -> EmbedPlan {
    let threads = threads.max(1);
    let batch_tokens = batch_tokens.max(1);
    let Some(ceiling) = ceiling_bytes else {
        return EmbedPlan {
            batch_tokens,
            concurrency: threads,
        };
    };
    let per_position = bytes_per_position(hidden).max(1);
    let room = ceiling.saturating_sub(weight_bytes(hidden));
    let positions = usize::try_from(room / per_position).unwrap_or(usize::MAX);
    let tokens = batch_tokens
        .min(positions / threads)
        .max(MIN_BATCH_TOKENS.min(batch_tokens));
    EmbedPlan {
        batch_tokens: tokens,
        concurrency: (positions / tokens).clamp(1, threads),
    }
}

/// The back-off rule: the budget for the next window, given the `current` one, the `configured`
/// one it never exceeds, and the process `footprint_bytes` against `ceiling_bytes`. An unreadable
/// footprint or no ceiling leaves the budget at `configured`.
pub(super) fn next_budget(
    current: usize,
    configured: usize,
    footprint_bytes: Option<u64>,
    ceiling_bytes: Option<u64>,
) -> usize {
    let configured = configured.max(1);
    let floor = MIN_BATCH_TOKENS.min(configured);
    let (Some(footprint), Some(ceiling)) = (footprint_bytes, ceiling_bytes) else {
        return configured;
    };
    let current = current.clamp(floor, configured);
    let over = |(num, den): (u64, u64)| u128::from(footprint) * u128::from(den) > u128::from(ceiling) * u128::from(num);
    if over(SHRINK_ABOVE) {
        (current / 2).max(floor)
    } else if !over(GROW_BELOW) {
        (current + current.div_ceil(4)).min(configured)
    } else {
        current
    }
}

/// The padded-token budget the running pass currently allows, shared by every embedder of the
/// process: memory pressure is a property of the process, and a scan builds an embedder per batch.
pub(super) struct Governor {
    /// The current budget; `0` until the first window sets it.
    current: AtomicUsize,
}

impl Governor {
    pub(super) const fn new() -> Self {
        Self {
            current: AtomicUsize::new(0),
        }
    }

    /// The budget for the next window under `configured`, after reading the process footprint
    /// against `ceiling_bytes` (no ceiling: no reading); it is remembered for the window after.
    pub(super) fn window_tokens(&self, configured: usize, ceiling_bytes: Option<u64>) -> usize {
        let footprint = ceiling_bytes.and_then(|_| crate::sysres::phys_footprint());
        self.window_tokens_at(configured, footprint, ceiling_bytes)
    }

    fn window_tokens_at(&self, configured: usize, footprint_bytes: Option<u64>, ceiling_bytes: Option<u64>) -> usize {
        let seen = self.current.load(Ordering::Relaxed);
        let current = if seen == 0 { configured } else { seen };
        let next = next_budget(current, configured, footprint_bytes, ceiling_bytes);
        self.current.store(next, Ordering::Relaxed);
        next
    }
}

/// The process-wide governor.
pub(super) static GOVERNOR: Governor = Governor::new();

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;
