//! Token counting for savings telemetry, budgets, `admin eval` and `basemind admin tokens`.
//!
//! Real HF-tokenizer counts (o200k / gpt-4o, via xberg) when the `tokenizer`
//! feature is enabled (pulled in unconditionally by `documents`, which needs it
//! for the same reason plus more); a `bytes/4` heuristic otherwise. The real
//! path downloads the tokenizer from HF on first use and caches it, and falls
//! back to a word estimate offline — acceptable for `basemind admin tokens`, NOT
//! for any per-call hot path.

/// `bytes / 4` token estimate, saturating. The byte-only fallback used wherever the full text
/// is NOT in hand — only a byte length. Shared by the budget helper ([`super::budget`]) and the
/// telemetry estimator, so both use the exact same bytes→token factor.
pub(crate) fn bytes_to_tokens(bytes: u64) -> u64 {
    bytes / 4
}

/// How a `max_tokens` budget turns the bytes a list item is written as into tokens.
///
/// The default ([`BytesPerFour`]) is the factor the telemetry estimator uses. A host whose client
/// budgets in another unit (a model's own tokenizer, characters) holds its own on the engine
/// ([`crate::engine::EngineBuilder::token_estimate`]), so `budgeted` and `next_cursor` match the
/// budget the client set.
pub trait TokenEstimate: Send + Sync + std::fmt::Debug {
    /// The tokens `bytes` written bytes cost.
    fn estimate_bytes(&self, bytes: u64) -> u64;

    /// [`TokenEstimate::estimate_bytes`] for the bytes of a row in a list written as a table, where
    /// the cost of many small rows must not sum below what they write: an estimate that rounds down
    /// answers the same, one that can round up overrides this.
    fn estimate_bytes_rounded_up(&self, bytes: u64) -> u64 {
        self.estimate_bytes(bytes)
    }
}

/// The default estimate: one token per four bytes.
#[derive(Debug, Clone, Copy, Default)]
pub struct BytesPerFour;

impl TokenEstimate for BytesPerFour {
    fn estimate_bytes(&self, bytes: u64) -> u64 {
        bytes_to_tokens(bytes)
    }

    fn estimate_bytes_rounded_up(&self, bytes: u64) -> u64 {
        bytes.div_ceil(4)
    }
}

/// Count the tokens in `text`: the counter compiled into the core (`tokenizer`) when present, else
/// the installed helper, else the `bytes / 4` heuristic (#854). A source build with `tokenizer`
/// keeps counting in process; a build without it asks the helper.
pub fn count_tokens(text: &str) -> u64 {
    count_for_root(None, text)
}

/// [`count_tokens`] for `root`'s workspace, asking the helper whose `[components]` that repository
/// allows when this build has no in-core tokenizer.
pub fn count_tokens_at(root: &std::path::Path, text: &str) -> u64 {
    count_for_root(Some(root), text)
}

fn count_for_root(root: Option<&std::path::Path>, text: &str) -> u64 {
    if cfg!(feature = "tokenizer") {
        return local_count_tokens(text);
    }
    count_with(crate::token_seam::host_tokenizer(root), text)
}

fn count_with(host: Option<std::sync::Arc<dyn crate::token_seam::Tokenizer>>, text: &str) -> u64 {
    if let Some(tokenizer) = host {
        match tokenizer.count_batch(&[text]) {
            Ok(counts) if counts.len() == 1 => return counts[0],
            Ok(counts) => tracing::debug!(
                counts = counts.len(),
                "the semantic tokenizer answered the wrong number of counts; using the in-core counter"
            ),
            Err(reason) => tracing::debug!(%reason, "the semantic tokenizer failed; using the in-core counter"),
        }
    }
    local_count_tokens(text)
}

/// The counter compiled into the core: xberg's o200k tokenizer under `tokenizer`, else `bytes/4`.
#[cfg(feature = "tokenizer")]
fn local_count_tokens(text: &str) -> u64 {
    xberg::chunking::count_tokens(text, None) as u64
}

/// `bytes / 4` fallback when no tokenizer is compiled in.
#[cfg(not(feature = "tokenizer"))]
fn local_count_tokens(text: &str) -> u64 {
    (text.len() as u64) / 4
}

/// `true` when [`count_tokens`] uses a real tokenizer (the `tokenizer` feature),
/// `false` when it uses the `bytes/4` heuristic.
pub const TOKENS_ARE_COUNTED: bool = cfg!(feature = "tokenizer");

/// A string whose o200k count differs from the offline word estimate (2), so a count of it tells
/// the real tokenizer from the fallback. `benchmarks/eval/run_gate.sh` checks the same pair.
pub(crate) const O200K_PROBE: &str = "Hello, world!";
/// The o200k token count of [`O200K_PROBE`].
pub(crate) const O200K_PROBE_TOKENS: u64 = 4;

/// `true` when [`count_tokens`] really counts o200k: an installed helper or the `tokenizer` feature
/// answered, which `O200K_PROBE` proves because the word-estimate fallback (an offline first use)
/// counts it differently. Probed once.
pub fn o200k_counted() -> bool {
    static COUNTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *COUNTED.get_or_init(|| count_tokens(O200K_PROBE) == O200K_PROBE_TOKENS)
}

/// `true` when [`count_tokens_at`] really counts o200k for `root`'s workspace.
pub fn o200k_counted_at(root: &std::path::Path) -> bool {
    count_tokens_at(root, O200K_PROBE) == O200K_PROBE_TOKENS
}

/// Whether `root` has a tokenizer that can count: the `tokenizer` feature compiled in, or an
/// installed helper answering for that workspace (#854).
pub fn tokenizer_available_at(root: &std::path::Path) -> bool {
    cfg!(feature = "tokenizer") || crate::token_seam::host_tokenizer(Some(root)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The word estimate must not equal the probe's o200k count, or the probe could not tell them apart.
    #[test]
    fn probe_is_not_what_the_word_estimate_counts() {
        assert_ne!(O200K_PROBE.split_whitespace().count() as u64, O200K_PROBE_TOKENS);
    }

    /// With the tokenizer cached or downloadable the probe counts as o200k.
    #[cfg(feature = "tokenizer")]
    #[test]
    fn probe_counts_as_o200k_when_the_tokenizer_loads() {
        assert_eq!(count_tokens(O200K_PROBE), O200K_PROBE_TOKENS);
        assert!(o200k_counted());
    }

    #[cfg(not(feature = "tokenizer"))]
    #[test]
    fn no_feature_is_never_o200k() {
        assert!(!o200k_counted());
    }

    /// Under the heuristic path (no `tokenizer`), the count is exactly `bytes / 4`.
    #[cfg(not(feature = "tokenizer"))]
    #[test]
    fn fallback_count_is_bytes_over_four() {
        let text = "a".repeat(400);
        assert_eq!(count_tokens(&text), 100);
        assert_eq!(count_tokens("aaaa"), 1);
        assert_eq!(count_tokens(""), 0);
    }

    /// `TOKENS_ARE_COUNTED` mirrors the `tokenizer` feature. Read through a runtime
    /// binding so the comparison is not a compile-time constant (which clippy flags).
    #[test]
    fn tokens_are_counted_tracks_documents_feature() {
        let counted = TOKENS_ARE_COUNTED;
        assert_eq!(counted, cfg!(feature = "tokenizer"));
    }
}
