//! Whether an unchanged file's code-chunk sidecar already satisfies this scan, answered from the
//! [`ChunkStamp`] in the file's entry and only otherwise from the sidecar's header.

use crate::chunk_stamp::ChunkStamp;
use crate::config::Config;
use crate::scanner::EmbedMode;
use crate::scanner_filter::Filters;
use crate::store::Store;

/// The verdict of [`embed_state`].
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct EmbedState {
    /// The sidecar satisfies this scan, so an otherwise unchanged file stays `Unchanged`.
    pub satisfied: bool,
    /// A stamp read from the sidecar that the entry did not hold (or held otherwise): the caller
    /// records it on the entry so later scans skip the read.
    pub learned: Option<ChunkStamp>,
}

impl EmbedState {
    /// `Some` with what the scan learned when the sidecar satisfies it, `None` when it does not.
    pub(crate) fn learned_if_satisfied(self) -> Option<Option<ChunkStamp>> {
        self.satisfied.then_some(self.learned)
    }
}

/// True when the on-disk chunk sidecar already satisfies THIS scan's requirements, so an otherwise
/// unchanged file may be short-circuited as `Unchanged`.
///
/// This is distinct from the blob *presence* check (which governs l1/l2/chunk reuse and is answered
/// from the presence cache). The sidecar must have been chunked under the current `[code_search]`
/// settings (its `config_digest`; a legacy digest-less sidecar is re-checked once so it can be
/// stamped) and from an outline of the current extract epoch (a refresh scan run with code-search
/// off rewrites the outline but leaves the sidecar cut from the old one). Then, a `Deferred` pass
/// never embeds, so any such sidecar satisfies it; an `Inline` pass over an embed-eligible file
/// requires embeddings for the current preset to already exist, else the file must be re-processed
/// to fill them, and a changed embed policy re-processes it so its vector rows are rebuilt. The
/// daemon writes chunk-only sidecars in `Deferred`, which a later `Inline` pass upgrades in place:
/// without this gate the Inline pass would short-circuit past `chunk_and_embed` and never embed.
///
/// `stamp` is the entry's recorded [`ChunkStamp`]: when present it answers without a filesystem
/// call. A scan that verifies blobs after an unclean shutdown ignores it and reads the sidecar, so a
/// torn one is found. Without a stamp the sidecar header is read once and the stamp it yields is
/// returned in [`EmbedState::learned`].
#[cfg(feature = "code-search")]
pub(crate) fn embed_state(
    store: &Store,
    config: &Config,
    filters: &Filters,
    rel: &str,
    hash_hex: &str,
    mode: EmbedMode,
    stamp: Option<&ChunkStamp>,
) -> EmbedState {
    if !crate::scanner_code::should_chunk(config) {
        return EmbedState {
            satisfied: true,
            learned: None,
        };
    }
    let (current, learned) = match stamp.filter(|_| !filters.verify_blobs) {
        Some(recorded) => (*recorded, None),
        None => {
            let Ok(Some(peek)) = store.peek_chunk_state(hash_hex) else {
                return EmbedState::default();
            };
            let read = ChunkStamp::from_peek(&peek);
            (read, (stamp != Some(&read)).then_some(read))
        }
    };
    EmbedState {
        satisfied: stamp_satisfies(&current, config, filters, rel, mode),
        learned,
    }
}

#[cfg(feature = "code-search")]
fn stamp_satisfies(stamp: &ChunkStamp, config: &Config, filters: &Filters, rel: &str, mode: EmbedMode) -> bool {
    if !stamp.current(&filters.code_digest, crate::extract::EXTRACT_EPOCH) {
        return false;
    }
    // A changed embed policy may have purged this file's keyword postings along with its vectors
    // (`[code_search] enabled = false`), and the cached sidecar alone would leave them gone when the
    // tier is switched back on. Send every file back through the cached-chunk path to re-stage them,
    // whatever its own embed eligibility.
    if filters.reflush_embeds {
        return false;
    }
    let cfg = &config.code_search;
    if !matches!(mode, EmbedMode::Inline) || !cfg.embed || !filters.code_embed_allowed(rel) {
        return true;
    }
    stamp.embeds_with(&filters.model_key)
}

/// Without `code-search` there is no embedding tier, so every scan's embed requirement is trivially
/// satisfied.
#[cfg(not(feature = "code-search"))]
pub(crate) fn embed_state(
    _store: &Store,
    _config: &Config,
    _filters: &Filters,
    _rel: &str,
    _hash_hex: &str,
    _mode: EmbedMode,
    _stamp: Option<&ChunkStamp>,
) -> EmbedState {
    EmbedState {
        satisfied: true,
        learned: None,
    }
}

#[cfg(all(test, feature = "code-search"))]
#[path = "scanner_embed_state_tests.rs"]
mod tests;
