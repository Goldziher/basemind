//! Indexing a file from a sibling worktree's evidence instead of reading it (`[scan] seed_worktree_map`).
//!
//! The first scan of a linked worktree reads, hashes and extracts every file even when the same
//! files are already indexed for a sibling worktree of the group. The sibling's file map
//! ([`crate::store_seed`]) is not copied: the rows that describe a path live under this view's own
//! id, so they have to be written by this view. What the map supplies is the one thing a read
//! produces that the checkout can vouch for without a read, a path's content hash.
//!
//! A file is taken from the donor only when every condition below holds; any miss returns `None`
//! and the file goes down the ordinary read-and-index path, so the seed can only skip work, never
//! change what is indexed:
//!
//! - the donor has an entry for the path that records a git blob id, a language equal to the file's,
//!   a current extract epoch, content rows and a line count;
//! - this checkout's staging index vouches that the file on disk is that blob
//!   ([`crate::scanner_checkout::vouches`]: a regular file, the stat git recorded, an entry that is
//!   not racily clean). Mtimes of the donor are never compared with anything here;
//! - the file is a regular file (not a link) within the size cap and of the recorded size;
//! - the extraction blobs of the recorded hash are present (and intact when the pass verifies blobs),
//!   the outline blob is of the current epoch and language, and, when code search is on, the chunk
//!   sidecar stands in for the bytes ([`crate::scanner_code::batch_from_sidecar`]).
//!
//! The rows are then staged exactly as the reused-extraction branch of `process_file` stages them:
//! symbols and calls, keyword postings from the sidecar's chunks and the grep bloom. The entry that
//! is recorded carries this worktree's own size and stamp.

use std::path::Path;

use crate::config::Config;
use crate::extract;
use crate::lang::LangId;
use crate::path::RelPath;
use crate::scanner::{EmbedMode, FileResult, FileStatus};
use crate::scanner_filter::Filters;
use crate::scanner_index_batch::WorkerIndexBatch;
use crate::store::{FileEntry, Store};

/// The stamp of the chunk sidecar this pass just wrote or reused for `hash_hex`, read back from its
/// header; `None` when chunking is off or no sidecar exists.
#[cfg(feature = "code-search")]
pub(crate) fn written_stamp(
    store: &Store,
    config: &Config,
    hash_hex: &str,
) -> Option<crate::chunk_stamp::ChunkStamp> {
    if !crate::scanner_code::should_chunk(config) {
        return None;
    }
    let peek = store.peek_chunk_state(hash_hex).ok().flatten()?;
    Some(crate::chunk_stamp::ChunkStamp::from_peek(&peek))
}

#[cfg(not(feature = "code-search"))]
pub(crate) fn written_stamp(
    _store: &Store,
    _config: &Config,
    _hash_hex: &str,
) -> Option<crate::chunk_stamp::ChunkStamp> {
    None
}

/// The donor entry that stands in for `rel` and the blob id that vouches for it, or `None`.
fn vouched_entry<'a>(
    root: &Path,
    rel: &str,
    filters: &'a Filters,
    store: &Store,
    lang: LangId,
) -> Option<(&'a FileEntry, std::fs::Metadata)> {
    let donor = filters.seed.as_ref()?;
    if store.lookup(rel).is_some() {
        return None;
    }
    let entry = donor.get(bstr::BStr::new(rel))?;
    if entry.language != lang
        || entry.extract_epoch < extract::EXTRACT_EPOCH
        || entry.content_key.is_none()
        || entry.lines == 0
        || entry.git_oid.is_none()
    {
        return None;
    }
    // `symlink_metadata`: a link must not be vouched for by the entry of the file it points at.
    let meta = std::fs::symlink_metadata(root.join(rel)).ok()?;
    let sized = meta.len() == entry.size_bytes && meta.len() <= filters.max_file_bytes;
    (meta.is_file() && sized && crate::scanner_checkout::vouches(filters.checkout.as_ref(), rel, &meta, entry))
        .then_some((entry, meta))
}

/// Index `rel` from the donor's evidence when it can be done without reading the file, else `None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seeded_file(
    root: &Path,
    rel: &str,
    filters: &Filters,
    store: &Store,
    config: &Config,
    lang: LangId,
    embed: EmbedMode,
    index_batch: &mut WorkerIndexBatch<'_>,
) -> Option<FileResult> {
    let (donor, meta) = vouched_entry(root, rel, filters, store, lang)?;
    let hash_hex = donor.hash_hex.as_str();
    if !crate::scanner_file::extraction_sidecars_present(store, config, filters, hash_hex) {
        return None;
    }
    let l1 = store
        .read_l1_by_hex(hash_hex)
        .ok()
        .flatten()
        .filter(|l1| l1.language == lang && l1.extract_epoch >= extract::EXTRACT_EPOCH)?;
    let l2 = if filters.eager_l2 && store.index_db.is_some() {
        Some(store.read_l2_by_hex(hash_hex).ok().flatten()?)
    } else {
        None
    };
    #[cfg(feature = "code-search")]
    let code_batch = if crate::scanner_code::should_chunk(config) {
        crate::scanner_code::batch_from_sidecar(store, rel, hash_hex, &l1.language, config, filters, embed)?
    } else {
        None
    };
    #[cfg(not(feature = "code-search"))]
    let _ = embed;

    crate::scanner_file::touch_reused_blobs(store, hash_hex);
    let rel_path = RelPath::from(rel);
    let content = crate::index::keys::content_key(hash_hex, lang, extract::EXTRACT_EPOCH);
    if !index_batch.stage(&rel_path, &content, &l1, l2.as_ref()) {
        tracing::warn!(rel, "index upsert failed; reference search may be incomplete");
    }
    index_batch.backfill_grep_bloom(root, &rel_path, hash_hex);
    #[cfg(feature = "code-search")]
    let code_batch = code_batch.map(|mut batch| {
        let key = crate::index::keys::bm25_content_key(hash_hex, &l1.language, &filters.code_digest);
        index_batch.stage_bm25(&rel_path, &key, &batch.bm25);
        batch.bm25 = Vec::new();
        batch
    });

    let entry = FileEntry {
        hash_hex: hash_hex.to_string(),
        language: lang.to_string(),
        size_bytes: meta.len(),
        mtime: crate::scanner_file::settled_mtime(
            crate::scanner_file::mtime_nanos(&meta),
            crate::scanner_file::now_nanos(),
        ),
        extract_epoch: extract::EXTRACT_EPOCH,
        content_key: Some(content),
        lines: donor.lines,
        git_oid: donor.git_oid.clone(),
        chunk_stamp: written_stamp(store, config, hash_hex),
    };
    let mut result = FileResult::bare(
        rel.to_string(),
        FileStatus::Updated {
            had_errors: l1.had_errors,
            error_count: l1.error_count,
            reused: true,
        },
    );
    result.upsert = Some(entry);
    #[cfg(feature = "code-search")]
    {
        result.code_batch = code_batch;
    }
    Some(result)
}

#[cfg(test)]
#[path = "scanner_seed_tests.rs"]
mod tests;
