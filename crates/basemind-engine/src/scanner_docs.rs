//! Document-tier branch helpers for the scanner.
//!
//! Gated on `feature = "documents"`. Lives in its own file so the core
//! `src/scanner.rs` module stays under the 1000-line cap and so the
//! intelligence-only code path is easy to inspect in isolation.
//!
//! The flow that the scanner drives is:
//!
//! 1. `process_file` sees `lang::detect` return `None` (non-source file).
//! 2. `should_extract_document` decides whether the file qualifies for the
//!    document tier based on `[documents]` config + MIME allowlist.
//! 3. `extract_and_persist_doc` runs xberg, writes the msgpack blob, and
//!    returns a `PendingDocBatch` carrying only the lightweight metadata (path,
//!    blob hash, scope, counts) needed to rebuild rows later — never the
//!    embedding vectors themselves.
//! 4. The single-threaded apply pass calls `flush_document_batches`, which — per
//!    file — re-reads that file's already-persisted `.doc.msgpack` blob, builds
//!    its LanceDB rows, writes them, and drops them before moving on. Peak embed
//!    RAM is one file's rows, independent of corpus size (the streaming write
//!    that replaced the old "accumulate every file's rows, then write once" pass
//!    which held multiple GB resident on a large repo).

#![cfg(feature = "documents")]

use std::path::Path;
use std::sync::Arc;

use anyhow::Context as _;
use xberg::core::mime;
use xberg::embeddings::{EMBEDDING_PRESETS, EmbeddingPreset};

use crate::config::{DocumentsConfig, ResourcesConfig};
use crate::extract::ExtractError;
use crate::extract::doc::{DocBlobs, DocConfig, FileMapDoc};
use crate::hashing::{self, Hash};
use crate::scan_retrieval::PendingDocBatch;
use crate::scanner::EmbedMode;
use crate::scanner_filter::Filters;
use crate::store::Store;

/// Look the configured embedding preset up in xberg's preset table and
/// return its vector dimension as a `u16` (LanceDB's `FixedSizeList<Float32, N>`
/// uses `i32` but we treat the value as a `u16` everywhere because every
/// shipped preset is < 65 535 dims).
///
/// Returns an error rather than guessing when the preset name is unknown — a
/// silent fallback would create a LanceDB table with the wrong dim and force a
/// later wipe-and-rebuild.
pub(crate) fn preset_dim(name: &str) -> anyhow::Result<u16> {
    if let Some(backend) = crate::embeddings::static_tier::backend_for(name) {
        return Ok(backend.dim());
    }
    let preset: &EmbeddingPreset = EMBEDDING_PRESETS
        .iter()
        .find(|p| p.name == name)
        .with_context(|| format!("unknown xberg embedding preset: {name}"))?;
    u16::try_from(preset.dimensions)
        .with_context(|| format!("preset {name} dimensions {} exceeds u16", preset.dimensions))
}

/// The helper-facing [`DocConfig`] this configuration asks for. The ungated component lane owns the
/// translation ([`crate::scanner_docs_component::doc_config_from`]) so both lanes store what the same
/// configuration says; this build asks for vectors, which only it can produce.
pub(crate) use crate::scanner_docs_component::doc_config_from;

/// The MIME type of `abs` as the document tier's detector reports it: the extension table, then
/// `mime_guess`. The ungated lane answers the same question from
/// [`crate::scanner_docs_admission::document_mime`], and the parity tests compare the two.
pub(crate) fn detect_document_mime(abs: &Path) -> Option<String> {
    mime::detect_mime_type(abs, false).ok()
}

/// Quick filter run before any xberg work happens, with this build's detector and OCR tier. See
/// [`crate::scanner_docs_admission::should_extract_document_with`] for the contract.
pub(crate) fn should_extract_document_as(abs: &Path, cfg: &DocumentsConfig, given: Option<&str>) -> Option<String> {
    crate::scanner_docs_admission::should_extract_document_with(
        abs,
        cfg,
        given,
        crate::scanner_docs_admission::ocr_compiled(),
        detect_document_mime,
    )
}

/// [`should_extract_document_as`] with the type detected from the name.
#[cfg(test)]
pub(crate) fn should_extract_document(abs: &Path, cfg: &DocumentsConfig) -> Option<String> {
    should_extract_document_as(abs, cfg, None)
}

/// The pure settled-entry test both document lanes share, re-exported here for the callers that have
/// always named it through this module.
pub(crate) use crate::scanner_docs_admission::doc_entry_settled;

/// The MIME matcher the admission tests drive through this module's re-exports.
#[cfg(test)]
pub(crate) use crate::scanner_docs_admission::matches_mime;

/// The unreachable-checkout verdict for `abs` as this build answers it (the compiled OCR tier).
#[cfg(test)]
pub(crate) fn is_denied_binary_or_archive(abs: &Path, mime_type: &str, cfg: &DocumentsConfig) -> bool {
    crate::scanner_docs_admission::is_denied_binary_or_archive(
        abs,
        mime_type,
        cfg,
        crate::scanner_docs_admission::ocr_compiled(),
    )
}

/// Run xberg against `abs`, write the document blob to the content-addressed
/// store, and assemble a [`PendingDocBatch`] for the apply pass. Returns
/// `Ok(None)` when extraction succeeded but produced no embeddings (we still
/// persist the blob; the LanceDB side is just a no-op for that file).
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_and_persist_doc(
    store: &Store,
    rel: &str,
    abs: &Path,
    hash: &Hash,
    read_stamp: (u64, i64),
    mime_type: &str,
    cfg: &DocumentsConfig,
    resources: &ResourcesConfig,
    filters: &Filters,
    mode: EmbedMode,
) -> Result<Option<PendingDocBatch>, anyhow::Error> {
    let embed = doc_embed_requested(rel, cfg, mode, filters);
    let hex_buf = hashing::hex_buf(hash);
    let hash_hex = hashing::hex_str(&hex_buf);

    if let Some(mut cached) = store.read_doc_by_hex(hash_hex).ok().flatten()
        && cached_doc_is_reusable(&cached, cfg, embed, &filters.doc_digest)
    {
        if cached.config_digest.is_empty() {
            cached.config_digest.clone_from(&filters.doc_digest);
            store
                .write_doc(hash, &cached)
                .with_context(|| format!("stamp doc blob for {rel}"))?;
        }
        // Keep this reused blob "young" so the blob GC's grace window protects it through a NoCache
        // rename's transient entry-less gap (issue #44) instead of reaping it and forcing a re-embed.
        store.touch_doc_blob(hash_hex);
        return Ok(Some(pending_from_doc(&cached, rel, cfg, embed, true)));
    }

    let mut doc_config = doc_config_from(cfg, resources, embed);
    doc_config.phase = Some(Arc::clone(&filters.doc_phase));
    let (mut doc, degraded_by_component) = extract_document(store, rel, abs, mime_type, &doc_config)?;
    // xberg read the file by path after `hash` was taken from an earlier read; a blob stored under
    // that hash must describe those bytes, or a later revert to them would reuse the wrong text.
    if file_stamp(abs) != Some(read_stamp) {
        return Err(ExtractError::DocDeferred(format!("{rel} changed while it was being extracted")).into());
    }
    doc.config_digest.clone_from(&filters.doc_digest);
    store
        .write_doc(hash, &doc)
        .map_err(|error| ExtractError::DocDeferred(format!("write doc blob for {rel}: {error:#}")))?;

    let mut batch = pending_from_doc(&doc, rel, cfg, embed, false);
    batch.degraded |= degraded_by_component;
    Ok(Some(batch))
}

/// The document at `abs`, from the installed helper when there is one and the built-in extractor
/// otherwise, plus whether the helper failed on this document.
///
/// A helper that declines a document is not a failure: the built-in extractor is the answer it asked
/// for. A helper that fails is logged with the reason and the install hint, and the document is
/// marked degraded so the scan summary counts it — the scan carries on with the built-in text rather
/// than losing the file (ADR-0063, #855).
///
/// A spent document-phase budget defers the document before either extractor runs, so a pass that
/// answers every document from the helper still honours `[documents] phase_budget_secs`.
fn extract_document(
    store: &Store,
    rel: &str,
    abs: &Path,
    mime_type: &str,
    doc_config: &DocConfig,
) -> Result<(FileMapDoc, bool), anyhow::Error> {
    use crate::extract::doc::ComponentDoc;
    // The `semantic` component's embedder, when one is installed: document vectors come from it
    // before this build's in-process model (ADR-0063, ADR-0064).
    let component = store.embedder().cloned();
    let ner = store.ner_extractor().cloned();
    let builtin = || {
        crate::extract::doc::extract_doc_with(
            abs,
            Some(mime_type),
            doc_config,
            component.clone(),
            ner.clone(),
        )
            .with_context(|| format!("extract document {rel}"))
    };
    let Some(extractor) = store.document_extractor() else {
        return builtin().map(|doc| (doc, false));
    };
    match crate::extract::doc::extract_with_component_using(
        abs,
        rel,
        mime_type,
        doc_config,
        extractor.as_ref(),
        component.clone(),
        ner.clone(),
    )? {
        ComponentDoc::Extracted(doc) => Ok((*doc, false)),
        ComponentDoc::NotUsed => builtin().map(|doc| (doc, false)),
        ComponentDoc::Failed(reason) => {
            tracing::warn!(
                rel,
                reason = %reason,
                "the documents helper failed; the built-in extractor answers this document \
                 (install it with `basemind component install documents`)"
            );
            builtin().map(|doc| (doc, true))
        }
    }
}

/// `(size, mtime)` of the file at `abs` now, as `read_working_tree` reports them for a read.
pub(crate) fn file_stamp(abs: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(abs).ok()?;
    Some((meta.len(), crate::scanner_file::mtime_nanos(&meta)))
}

/// Single source of truth for "will this pass embed this doc": embedding runs only on an `Inline`
/// pass, with `[documents] embed` on, for a path not excluded by `embed_exclude`. Shared by
/// `extract_and_persist_doc` (whether to ask xberg for vectors) and the `process_doc` unchanged
/// fast path (whether a tracked-but-unembedded doc must be re-processed) so the two sides can
/// never disagree about the requirement — a disagreement is exactly the issue-#44 loop.
pub(crate) fn doc_embed_requested(rel: &str, cfg: &DocumentsConfig, mode: EmbedMode, filters: &Filters) -> bool {
    matches!(mode, EmbedMode::Inline) && cfg.embed && filters.doc_embed_allowed(rel)
}

/// True when a cached document blob can be reused without re-extraction. When embedding is on the
/// cached blob must carry embeddings produced by the current preset — matching both its **dimension**
/// AND its **model**. The model check is load-bearing: `balanced` and `multilingual` share dim 768,
/// so a dim-only gate would falsely reuse stale-model vectors when switching between them. A preset
/// change (dim OR model) therefore forces recompute — same gate as `chunk_and_embed`. An
/// empty-of-chunks doc, or one over `max_chunks_per_document`, is always reusable (recompute would
/// embed nothing anyway). When embedding is
/// off, any cached doc is reusable (chunks only). In every case the blob must have been produced
/// under the current `config_digest` (or predate digests, in which case the caller stamps it).
fn cached_doc_is_reusable(cached: &FileMapDoc, cfg: &DocumentsConfig, embed: bool, config_digest: &str) -> bool {
    if !cached.config_digest.is_empty() && cached.config_digest != config_digest {
        return false;
    }
    if !embed || cached.chunks.is_empty() || cached.chunks.len() > cfg.max_chunks_per_document {
        return true;
    }
    doc_has_vectors_of(cached, &cfg.embedding_preset)
}

/// Whether every chunk of `doc` carries a vector of `preset`: the model's name and its dimension.
pub(crate) fn doc_has_vectors_of(doc: &FileMapDoc, preset: &str) -> bool {
    doc.embedding_dim > 0
        && Some(doc.embedding_dim) == preset_dim(preset).ok()
        && doc.embedding_model == crate::embeddings::model_key(preset)
        && doc
            .chunks
            .iter()
            .all(|c| c.embedding.len() == doc.embedding_dim as usize)
}

/// Assemble the deferred-write descriptor from an extracted-or-cached document. Decides — while the
/// document is in hand — whether this file will emit LanceDB rows at flush time: only when embedding
/// is on, the doc has embeddings, it has chunks, and it is under the per-doc chunk cap. The heavy
/// row-building (chunk text + embedding vectors) is deferred to [`flush_document_batches`], which
/// re-reads the persisted blob per file so no embeddings are held across the corpus.
pub(crate) fn pending_from_doc(
    doc: &FileMapDoc,
    rel: &str,
    cfg: &DocumentsConfig,
    embed: bool,
    reused: bool,
) -> PendingDocBatch {
    let chunk_count = doc.chunks.len();
    let embedding_dim = doc.embedding_dim;
    let over_cap = chunk_count > cfg.max_chunks_per_document;
    if over_cap {
        tracing::warn!(
            rel,
            chunks = chunk_count,
            cap = cfg.max_chunks_per_document,
            "document exceeds max_chunks_per_document; indexed without vectors"
        );
    }
    let emit_rows = embed && embedding_dim > 0 && chunk_count > 0 && !over_cap;
    if let Some(first) = doc.processing_warnings.first() {
        tracing::debug!(
            rel,
            warnings = doc.processing_warnings.len(),
            first = %first,
            "document extracted only in part: xberg reported processing warnings"
        );
    }
    PendingDocBatch {
        rel_path: rel.to_string(),
        chunk_count,
        embedding_dim,
        emit_rows,
        embedded: !embed || embedding_dim > 0 || chunk_count == 0,
        // Only a fresh extraction (`!reused`) ran an attempt; a reused blob already carries vectors ~keep
        // (the reuse gate requires them), so `embedded` covers it and the flag is moot there. A ~keep
        // failed attempt is not one: the document owes its vectors until the embedder works. ~keep
        // A document over the cap is never embedded, so it owes no attempt either. ~keep
        embed_attempted: embed && (over_cap || (!reused && !doc.embed_failed)),
        reused,
        degraded: !doc.processing_warnings.is_empty()
            || crate::extract::doc_guard::is_degraded_chunking(&doc.mime_type, doc.linear_chunked, doc.text_fallback),
        text_fallback: doc.text_fallback,
        over_chunk_cap: over_cap,
        warnings: doc.processing_warnings.len(),
    }
}

#[path = "scanner_docs_store.rs"]
mod doc_rows;
#[cfg(feature = "code-search")]
pub(crate) use doc_rows::BackendDocuments;
#[cfg(test)]
pub(crate) use doc_rows::open_doc_store;

/// Drop the `index.doc_files` entries of documents that no longer exist (or are no longer routed
/// to the doc tier), then the store rows no view of the group names. Serial apply pass. The
/// tracking entry is dropped unconditionally; the row delete is best-effort and never creates the
/// store.
pub(crate) fn delete_stale_documents(store: &mut Store, config: &crate::config::Config, stale: &[String]) {
    if stale.is_empty() {
        return;
    }
    for path in stale {
        store.remove_doc(path);
        store.remove_doc_tombstone(path);
    }
    doc_rows::remove_dead_document_rows(store, config);
}

/// Rewrite without vectors the rows of every tracked doc that is no longer embed-eligible
/// (`[documents] embed = false`, or every path of it now falls outside `embed_include` / inside
/// `embed_exclude`). The docs stay indexed and searchable by the lexical lane; only their vectors
/// go. Run when the embed policy changed since the last scan; see [`crate::scanner_policy`].
/// Returns whether the purge fully applied (no store counts as applied).
pub(crate) fn purge_unembedded_documents(store: &mut Store, config: &crate::config::Config, filters: &Filters) -> bool {
    doc_rows::strip_unwanted_vectors(store, config, filters)
}

/// Write the rows the store lacks for this scan's documents and every other live document (a
/// wiped store is rebuilt here from the cached blobs), delete the rows of documents the view no
/// longer names, and update the indexes. The batches only say that the scan touched documents:
/// what is written is decided against the store. Returns the number of documents written.
pub(crate) fn flush_document_batches(
    store: &mut Store,
    config: &crate::config::Config,
    filters: &Filters,
    batches: Vec<PendingDocBatch>,
    budget: usize,
) -> usize {
    let scanned: ahash::AHashSet<String> = batches.into_iter().map(|batch| batch.rel_path).collect();
    doc_rows::sync_document_rows(store, config, filters, &scanned, budget)
}

#[cfg(test)]
#[path = "scanner_docs_component_tests.rs"]
mod component_tests;

#[cfg(test)]
#[path = "scanner_docs_security_tests.rs"]
mod security_tests;

#[cfg(test)]
#[path = "scanner_docs_tests.rs"]
mod tests;
