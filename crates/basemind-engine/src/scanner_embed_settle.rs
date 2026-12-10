//! The embed-progress record a working-tree pass settles.
//!
//! A whole working-tree scan names the documents that still owe their vectors so a restarted
//! process resumes them, and removes the record once none are owed. The scan body needs only the
//! reporter and the two settle calls, so they live here rather than in `scanner.rs`, which sits at
//! its module-size cap.

use crate::config::Config;
use crate::scanner::{EmbedMode, ScanSource};
use crate::scanner_filter::Filters;
use crate::store::Store;

/// Start reporting the embedding progress of a whole working-tree `Inline` pass that has documents
/// owed their vectors (see [`crate::embed_progress`]); `None` for every other pass.
#[cfg(feature = "documents")]
pub(crate) fn begin_embed_reporter<'a>(
    store: &Store,
    config: &Config,
    filters: &'a Filters,
    source: &ScanSource,
    embed: EmbedMode,
) -> Option<crate::embed_progress::EmbedReporter<'a>> {
    if !matches!(source, ScanSource::WorkingTree) || !matches!(embed, EmbedMode::Inline) {
        return None;
    }
    let owed = crate::embed_progress::docs_owed(store, config, filters);
    (owed > 0)
        .then(|| crate::embed_progress::EmbedReporter::begin(store.basemind_dir.clone(), owed, &filters.docs_embedded))
}

#[cfg(not(feature = "documents"))]
pub(crate) fn begin_embed_reporter<'a>(
    _store: &Store,
    _config: &Config,
    _filters: &'a Filters,
    _source: &ScanSource,
    _embed: EmbedMode,
) -> Option<crate::embed_progress::EmbedReporter<'a>> {
    None
}

/// Documents the store tracks that still owe their vectors; none without the document tier.
fn docs_owed(store: &Store, config: &Config, filters: &Filters) -> usize {
    #[cfg(feature = "documents")]
    return crate::embed_progress::docs_owed(store, config, filters);
    #[cfg(not(feature = "documents"))]
    {
        let _ = (store, config, filters);
        0
    }
}

/// The end of a whole working-tree pass settles the embedding record: it names the documents still
/// owed their vectors (the mark a restarted process resumes from) and is removed once none are. An
/// `Inline` pass that could not pay a document (no embedder, a budget) leaves it owed too.
pub(crate) fn settle_embed_progress(store: &Store, config: &Config, filters: &Filters, source: &ScanSource) {
    if !matches!(source, ScanSource::WorkingTree) {
        return;
    }
    let cache_dir = &store.basemind_dir;
    match docs_owed(store, config, filters) {
        0 => crate::embed_progress::clear(cache_dir),
        owed => crate::embed_progress::record_owed(cache_dir, owed),
    }
}

/// A cancelled pass skips [`settle_embed_progress`]: when it had already paid every document, the
/// record it wrote is removed; while any is owed it stays as written.
pub(crate) fn settle_cancelled_embed_progress(store: &Store, config: &Config, filters: &Filters, source: &ScanSource) {
    if matches!(source, ScanSource::WorkingTree) && docs_owed(store, config, filters) == 0 {
        crate::embed_progress::clear(&store.basemind_dir);
    }
}

#[cfg(all(test, feature = "documents"))]
#[path = "scanner_embed_settle_tests.rs"]
mod embed_settle_tests;
