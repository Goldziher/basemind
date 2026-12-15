//! The document pass a `slim` core runs when a `documents` component is installed (#855, ADR-0064).
//!
//! A build without the `documents` feature links no document tier: no xberg, no chunker, no
//! embedding stack, no LanceDB dataset. The half it keeps is the seam — a verified helper answers the
//! text, the chunks and the enrichment over the framed stdio protocol — so this lane walks the
//! document candidates the scan already found, asks the helper, and stores what it answered with the
//! same blob shape and the same `DocEntry` the gated lane stores. A search over those blobs is the
//! keyword lane ([`crate::engine::ops::docs_search`]'s ungated half).
//!
//! What this lane does **not** do, because the stack that owns it is not in this build: it writes no
//! vector rows (so `docs_search` ranks by keyword), runs no OCR and no local model, and keeps no
//! Lance dataset. A helper that fails is not tombstoned — the helper may be fixed between scans,
//! where a parse error in a linked engine would repeat deterministically — so the document is
//! counted under `extract_failed` and retried by the next pass.
//!
//! In a `documents` build the gated lane handles documents and this module is only exercised by the
//! parity tests, which compare the two lanes' blobs.

#![cfg_attr(
    feature = "documents",
    allow(dead_code, reason = "the gated lane indexes documents; these tests compare the two")
)]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use crate::config::{Config, DocumentsConfig, ResourcesConfig};
use crate::extract::ExtractError;
use crate::extract::doc_component::{ComponentDoc, extract_with_component};
use crate::extract::doc_record::{ChunkCutovers, DocConfig};
use crate::hashing;
use crate::scan_retrieval::PendingDocBatch;
use crate::scanner::{EmbedMode, FileResult, FileStatus};
use crate::scanner_docs_admission::{doc_entry_settled, should_extract_document_unstacked};
use crate::scanner_file::read_working_tree;
use crate::scanner_filter::Filters;
use crate::store::Store;

/// Translate the project-level `[documents]` config into the helper-facing [`DocConfig`]. Shared with
/// the gated lane (`crate::scanner_docs`) so both store what the same configuration asks for: the
/// only difference between them is `embed`.
pub(crate) fn doc_config_from(cfg: &DocumentsConfig, resources: &ResourcesConfig, embed: bool) -> DocConfig {
    DocConfig {
        max_pages: cfg.max_pages,
        extraction_timeout_secs: cfg.extraction_timeout_secs,
        max_abandoned_extractions: cfg.max_abandoned_extractions,
        phase: None,
        max_chunks_per_document: cfg.max_chunks_per_document,
        chunk_cutovers: ChunkCutovers {
            markdown_bytes: cfg.markdown_chunk_max_bytes,
            plain_text_bytes: cfg.plain_text_chunk_max_bytes,
        },
        max_characters: cfg.max_characters,
        overlap: cfg.overlap,
        embedding_preset: Some(cfg.embedding_preset.clone()),
        embed,
        language: cfg.language.clone(),
        keywords: cfg.keywords.clone(),
        ner: cfg.ner.clone(),
        summarization: cfg.summarization.clone(),
        embed_max_threads: resources.effective_embed_threads(cfg.embed_max_threads),
        embed_batch_size: resources.embed_batch_size,
        document_models: resources.document_models,
        onnx_provider: resources.onnx_provider,
        max_archive_bytes: usize::try_from(cfg.max_archive_bytes).unwrap_or(usize::MAX),
        max_archive_entries: cfg.max_archive_entries,
        isolation: crate::config::engine::with(|engine| engine.doc_isolation.mode),
    }
}

/// Whether a scan under `config` with `store` open runs this build's document lane: `[documents]` is
/// on and a helper is installed. A build with the document tier runs its own lane regardless, so this
/// asks the question only the ungated one has to ask.
pub(crate) fn lane_active(config: &Config, store: &Store) -> bool {
    config.documents.enabled && store.document_extractor().is_some()
}

/// Whether `lang` at `rel` routes to the document tier rather than the code map.
///
/// Only code is code-mapped: prose, data and config files are documents (chunked, searchable text),
/// and a markdown "outline" or a JSON file's keys are noise in the symbol index. A build with the
/// document tier routes them unconditionally. A build without it routes them only when a `documents`
/// component is installed and `[documents]` is on — otherwise there is nowhere for them to go, so
/// they keep their grammar.
pub(crate) fn routes_to_documents(lang: &str, rel: &str, enabled: bool, component_installed: bool) -> bool {
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    {
        let _ = component_installed;
        crate::lang::is_non_code(lang) || (enabled && crate::lang::is_document_markup(lang, Path::new(rel)))
    }
    #[cfg(not(all(feature = "documents", feature = "intelligence")))]
    {
        enabled
            && component_installed
            && (crate::lang::is_non_code(lang) || crate::lang::is_document_markup(lang, Path::new(rel)))
    }
}

/// Drop the document entries and tombstones of the paths a pass no longer tracks, in a build with no
/// document rows to flush: the entry is the whole tracking state, and the `.doc.msgpack` blob follows
/// the blob GC once nothing names it (ADR-0064).
#[cfg(not(all(feature = "documents", feature = "intelligence")))]
pub(crate) fn purge_entries(store: &mut Store, paths: &[String]) {
    for rel in paths {
        store.remove_doc(rel);
        store.remove_doc_tombstone(rel);
    }
}

/// The document branch of `process_file` in a build without the document tier: check the admission/// gate, ask the installed helper, and store its answer. Always a verdict on the file — one it cannot
/// read is the read's own failure status, one the helper does not cover is `SkippedNoLang`.
pub(crate) fn process_doc(
    root: &Path,
    rel: &str,
    filters: &Filters,
    store: &Store,
    config: &Config,
    _embed: EmbedMode,
) -> FileResult {
    // A dependency's documentation (ADR-0049) is keyed by its virtual path `rel` but read from its
    // package directory, never through a symlink.
    let dep = filters.dep_doc(rel);
    let (root, file_rel) = match dep {
        Some(file) => (file.package_dir.as_path(), file.rel.as_str()),
        None => (root, rel),
    };
    let follow_symlinks = dep.is_none() && config.scan.follow_symlinks;
    let abs = root.join(file_rel);
    if !filters.doc_allowed(rel) {
        return FileResult::bare(rel.to_string(), FileStatus::SkippedNoLang);
    }
    let Some(extractor) = store.document_extractor() else {
        return FileResult::bare(rel.to_string(), FileStatus::SkippedNoLang);
    };
    // A documents helper is the one thing in this build that may read a raster image, so the OCR
    // gate asks it rather than the compiled tier.
    let Some(mime_type) =
        should_extract_document_unstacked(&abs, &config.documents, dep.and_then(|file| file.mime), true)
    else {
        return FileResult::bare(rel.to_string(), FileStatus::SkippedNoLang);
    };
    let (bytes, size_bytes, mtime) =
        match read_working_tree(root, file_rel, filters.doc_max_file_bytes, follow_symlinks) {
            Ok(triple) => triple,
            Err(status) => return FileResult::bare(rel.to_string(), status),
        };
    // A stamp taken too close to the clock cannot vouch for the bytes just read (see
    // `settled_mtime`): 0 never matches, so the next scan re-reads the file.
    let settled = crate::scanner_file::settled_mtime(mtime, crate::scanner_file::now_nanos());
    let hash = hashing::hash_bytes(&bytes);
    let hex_buf = hashing::hex_buf(&hash);
    let hash_hex = hashing::hex_str(&hex_buf);
    let documents = &config.documents;

    // This pass asks the helper for text and chunks, never for vectors, so a tracked document is
    // settled as soon as its content, preset and extraction digest match and its blob is in place.
    let settled_entry = |entry: &crate::store::DocEntry| {
        doc_entry_settled(
            entry,
            hash_hex,
            &documents.embedding_preset,
            false,
            &filters.doc_digest,
            false,
        ) && if filters.verify_blobs {
            store.doc_blob_is_intact(hash_hex)
        } else {
            store.doc_blob_present(hash_hex)
        }
    };
    if store.lookup_doc(rel).is_some_and(settled_entry) {
        return FileResult::bare(rel.to_string(), FileStatus::DocUnchanged);
    }
    if store.doc_tombstoned(rel, hash_hex, &filters.doc_guard_digest) {
        tracing::debug!(
            path = rel,
            "skipping document: it failed before and nothing relevant changed"
        );
        return FileResult::bare(rel.to_string(), FileStatus::DocTombstoned);
    }

    let mut doc_config = doc_config_from(documents, &config.resources, false);
    doc_config.phase = Some(Arc::clone(&filters.doc_phase));
    drop(bytes);
    let started = Instant::now();
    match extract_with_component(&abs, rel, &mime_type, &doc_config, extractor.as_ref()) {
        Ok(ComponentDoc::Extracted(mut doc)) => {
            crate::extract::doc_ner::apply_component_ner(&mut doc, &doc_config, store.ner_extractor());
            doc.config_digest.clone_from(&filters.doc_digest);
            let chunk_count = doc.chunks.len();
            let over_chunk_cap = chunk_count > documents.max_chunks_per_document;
            if let Err(error) = store.write_doc_blob(&hash, &doc) {
                return FileResult::bare(
                    rel.to_string(),
                    FileStatus::ExtractFailed {
                        msg: format!("write doc blob for {rel}: {error}"),
                    },
                );
            }
            if let Some(first) = doc.processing_warnings.first() {
                tracing::debug!(
                    rel,
                    warnings = doc.processing_warnings.len(),
                    first = %first,
                    "document extracted only in part: the helper reported processing warnings"
                );
            }
            // A document that wants vectors owes them to whichever pass can embed it: a documents
            // build's later pass re-extracts it, exactly as that build's own deferred pass records
            // the debt. A document of a scan with `[documents] embed = false` owes none.
            let owes_vectors = documents.embed && filters.doc_embed_allowed(rel) && chunk_count > 0 && !over_chunk_cap;
            let entry = crate::store::DocEntry {
                hash_hex: hash_hex.to_string(),
                embedding_preset: documents.embedding_preset.clone(),
                size_bytes,
                mtime: settled,
                embedded: !owes_vectors,
                embed_attempted: false,
                config_digest: filters.doc_digest.clone(),
            };
            let batch = PendingDocBatch {
                rel_path: rel.to_string(),
                chunk_count,
                embedding_dim: 0,
                emit_rows: false,
                embedded: !owes_vectors,
                embed_attempted: false,
                reused: false,
                degraded: !doc.processing_warnings.is_empty(),
                text_fallback: doc.text_fallback,
                over_chunk_cap,
                warnings: doc.processing_warnings.len(),
            };
            let status = FileStatus::DocIndexed {
                chunk_count,
                embedding_dim: 0,
                reused: false,
                degraded: batch.degraded,
                text_fallback: doc.text_fallback,
                over_chunk_cap,
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            };
            FileResult {
                path: rel.to_string(),
                status,
                upsert: None,
                doc_batch: Some(batch),
                doc_upsert: Some(entry),
                doc_tombstone: None,
                #[cfg(feature = "code-search")]
                code_batch: None,
            }
        }
        Ok(ComponentDoc::NotUsed) => {
            tracing::debug!(
                path = rel,
                mime = %mime_type,
                "the documents helper does not cover this file; nothing in this build can extract it"
            );
            FileResult::bare(rel.to_string(), FileStatus::SkippedNoLang)
        }
        Ok(ComponentDoc::Failed(reason)) => {
            tracing::warn!(
                rel,
                reason = %reason,
                "the documents helper failed; the document is not indexed by this pass \
                 (install it with `basemind component install documents`)"
            );
            FileResult::bare(
                rel.to_string(),
                FileStatus::ExtractFailed {
                    msg: format!("document extract: {reason}"),
                },
            )
        }
        Err(error) => match error {
            ExtractError::DocDeferred(_) => {
                tracing::debug!(path = rel, "deferring document: {error}");
                FileResult::bare(rel.to_string(), FileStatus::DocDeferred)
            }
            other => FileResult::bare(
                rel.to_string(),
                FileStatus::ExtractFailed {
                    msg: format!("document extract: {other}"),
                },
            ),
        },
    }
}

#[cfg(test)]
#[path = "scanner_docs_component_fault_tests.rs"]
mod fault_tests;

#[cfg(test)]
#[path = "scanner_docs_component_ner_tests.rs"]
mod ner_tests;

#[cfg(test)]
#[path = "scanner_docs_component_stamp_tests.rs"]
mod stamp_tests;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::routes_to_documents;

    #[test]
    fn prose_routes_to_documents_on_its_language_alone() {
        // A language with no code grammar is a document; whether the tier or the helper has to be on
        // depends on which extractor this build links.
        #[cfg(all(feature = "documents", feature = "intelligence"))]
        {
            assert!(routes_to_documents("markdown", "notes.md", false, false));
            assert!(routes_to_documents("toml", "settings.toml", false, false));
        }
        #[cfg(not(all(feature = "documents", feature = "intelligence")))]
        {
            // The component lane reads prose only when a helper is installed and `[documents]` is on.
            assert!(routes_to_documents("markdown", "notes.md", true, true));
            assert!(routes_to_documents("toml", "settings.toml", true, true));
            assert!(!routes_to_documents("markdown", "notes.md", true, false));
            assert!(!routes_to_documents("toml", "settings.toml", false, true));
        }
    }

    #[test]
    fn markup_routes_by_the_tier_this_build_links() {
        let (lang, rel) = ("html", "page.html");
        assert!(crate::lang::is_document_markup(lang, Path::new(rel)));
        #[cfg(all(feature = "documents", feature = "intelligence"))]
        {
            // The in-core extractor reads markup: `[documents]` decides.
            assert!(routes_to_documents(lang, rel, true, false));
            assert!(!routes_to_documents(lang, rel, false, false));
        }
        #[cfg(not(all(feature = "documents", feature = "intelligence")))]
        {
            // The component lane reads it only when the helper is installed and `[documents]` is on.
            assert!(routes_to_documents(lang, rel, true, true));
            assert!(!routes_to_documents(lang, rel, true, false));
            assert!(!routes_to_documents(lang, rel, false, true));
        }
    }
}
