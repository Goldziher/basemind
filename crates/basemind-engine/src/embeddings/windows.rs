//! Planning of the windows a batch of texts is embedded in.
//!
//! The model pads every text of a call to the longest one, so a call costs
//! `texts x longest text` token positions of activations, not the sum of the texts. Capping only the
//! number of texts leaves that product unbounded: 32 code chunks of ~500 tokens each is ~16k
//! positions per call, and every concurrent call on the embed pool holds its own. A window is
//! therefore bounded by both a text count and a padded-token budget.

use std::ops::Range;

/// Longest input the preset models read; a longer text is truncated by the model, so it never
/// costs more positions than this.
pub(super) const MODEL_MAX_TOKENS: usize = 512;

/// Characters per token assumed when estimating a text's length. Source code tokenizes at about
/// three characters per token with a wordpiece vocabulary; assuming fewer overestimates the cost,
/// which only makes windows smaller.
const CHARS_PER_TOKEN: usize = 3;

/// Default padded-token budget of one model call (`[resources] embed_batch_tokens`): eight
/// full-length texts (`config::DEFAULT_EMBED_BATCH_TOKENS`).
pub const DEFAULT_BATCH_TOKENS: usize = crate::config::DEFAULT_EMBED_BATCH_TOKENS;

/// Estimated tokens `text` occupies in a model call, between 1 and [`MODEL_MAX_TOKENS`].
pub(super) fn estimated_tokens(text: &str) -> usize {
    text.len().div_ceil(CHARS_PER_TOKEN).clamp(1, MODEL_MAX_TOKENS)
}

/// The window starting at `start`: at most `max_texts` texts (`0` counts as `1`) whose padded size,
/// `texts in the window x the longest estimate among them`, stays within `max_tokens`. A text that
/// alone exceeds the budget still gets a window of its own, so every text is embedded. `start` must
/// be inside `texts`.
pub(super) fn next_window(texts: &[&str], start: usize, max_texts: usize, max_tokens: usize) -> Range<usize> {
    let max_texts = max_texts.max(1);
    let mut longest = 0;
    let mut end = start;
    for text in &texts[start..] {
        let widest = longest.max(estimated_tokens(text));
        let count = end - start + 1;
        if count > 1 && (count > max_texts || count.saturating_mul(widest) > max_tokens) {
            break;
        }
        longest = widest;
        end += 1;
    }
    start..end
}

/// Split `texts` into consecutive [`next_window`]s under one fixed budget. Order is preserved; the
/// ranges cover `texts` exactly once.
#[cfg(test)]
pub(super) fn plan_windows(texts: &[&str], max_texts: usize, max_tokens: usize) -> Vec<Range<usize>> {
    let mut windows = Vec::new();
    let mut start = 0;
    while start < texts.len() {
        let window = next_window(texts, start, max_texts, max_tokens);
        start = window.end;
        windows.push(window);
    }
    windows
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
