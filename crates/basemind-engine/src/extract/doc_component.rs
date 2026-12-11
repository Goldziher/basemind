//! The document pass's component path (#855, ADR-0063).
//!
//! An installed `documents` helper answers the text of a file, and nothing else: no chunks, no
//! enrichment. Everything downstream of that text is the built-in path's own work — the same
//! chunker choice, the same post-processors and the same vectors — so a blob stores the same fields
//! whichever side produced the text.
//!
//! The pass's two budgets apply here as they do to the built-in extractor: the scan's document-phase
//! budget is admitted before the helper is asked, and an answer past
//! `[documents] extraction_timeout_secs` is not used.

use std::path::Path;
use std::time::{Duration, Instant};

use xberg::ExtractInput;

use super::map::{entity_rows, keyword_rows, map_language_confidences, summary_row};
use super::{
    ComponentDoc, DocChunk, DocConfig, DocEntity, DocKeyword, DocLanguageConfidence, DocSummary, Extracted, FileMapDoc,
    admit_to_phase, embed_extracted, embedding_requested, extraction_runtime, source, text,
};
use crate::extract::ExtractError;
use crate::extract::SCHEMA_VER;
use crate::extract::doc_seam::{DocumentExtractor, DocumentInput, DocumentOutcome};

/// Extract `path` through an installed document helper, and chunk its text with the core's chunker.
///
/// # Errors
///
/// [`ExtractError::DocDeferred`] when the scan's document-phase budget is spent. The document is then
/// deferred to the next scan, and no extractor — the helper's or the built-in one — is started for it.
pub(crate) fn extract_with_component(
    path: &Path,
    rel: &str,
    mime_type: &str,
    config: &DocConfig,
    extractor: &dyn DocumentExtractor,
) -> Result<ComponentDoc, ExtractError> {
    // The phase clock belongs to the pass, not to one extractor: without this an all-helper pass never
    // starts it, and a mixed pass keeps asking the helper after the budget is spent.
    if let Some(phase) = &config.phase {
        admit_to_phase(path, phase)?;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return Ok(ComponentDoc::Failed(format!("{rel}: {error}"))),
    };
    let timeout = Duration::from_secs(config.extraction_timeout_secs);
    let started = Instant::now();
    let outcomes = extractor.extract(&[DocumentInput {
        path: rel,
        mime_type,
        bytes: &bytes,
    }]);
    let elapsed = started.elapsed();
    let [outcome] = outcomes.as_slice() else {
        return Ok(ComponentDoc::Failed(format!(
            "{rel}: the documents helper answered {} outcomes for one file",
            outcomes.len()
        )));
    };
    match outcome {
        DocumentOutcome::Declined(_) => Ok(ComponentDoc::NotUsed),
        DocumentOutcome::Failed(reason) => Ok(ComponentDoc::Failed(reason.clone())),
        DocumentOutcome::Extracted(extracted) => {
            // ~keep alef fixes a session's per-call deadline when the session opens, so a helper call
            // ~keep cannot be interrupted: `[documents] extraction_timeout_secs` cannot shorten a call
            // ~keep already in flight, and the component's own `[components.limits] deadline_secs` is
            // ~keep what bounds it. An answer that arrives past the document's budget is therefore not
            // ~keep used: the document is degraded and falls back, exactly as a built-in extraction that
            // ~keep overruns is abandoned.
            if elapsed > timeout {
                tracing::warn!(
                    rel,
                    elapsed_ms = elapsed.as_millis(),
                    timeout_secs = timeout.as_secs(),
                    "the documents helper answered past [documents] extraction_timeout_secs; \
                     degrading the document and using the built-in extraction"
                );
                return Ok(ComponentDoc::Failed(format!(
                    "{rel}: the documents helper answered after {}ms, over the {}s document timeout",
                    elapsed.as_millis(),
                    timeout.as_secs()
                )));
            }
            let left = timeout.saturating_sub(elapsed);
            match doc_from_text(path, mime_type, &extracted.text, &extracted.warnings, config, left) {
                Ok(doc) => Ok(ComponentDoc::Extracted(Box::new(doc))),
                Err(error) => Ok(ComponentDoc::Failed(format!("{rel}: {error}"))),
            }
        }
    }
}

/// Turn a helper's text into the document the blob store holds: the content, the chunks the core's
/// chunker cuts, the enrichment the built-in path records, and the vectors [`embed_extracted`] adds.
fn doc_from_text(
    path: &Path,
    mime_type: &str,
    text: &str,
    warnings: &[String],
    config: &DocConfig,
    budget: Duration,
) -> Result<FileMapDoc, ExtractError> {
    let started = Instant::now();
    let chunk_budget = text::ChunkBudget::new(budget);
    let embed = embedding_requested(config);
    // A text-like document is cut from the file itself only when the file reads as UTF-8 text; a
    // BOM-prefixed UTF-16 `.txt` is cut linearly from xberg's decoded text. Ask exactly the question
    // the built-in path asks (`source::chunk_document`), so the two paths pick one chunker per file.
    let shape = source::shape(mime_type).filter(|_| source::read(path).is_some());
    let (chunks, dense, linear) = match shape {
        Some(shape) => {
            let limits = source::ChunkLimits {
                max_characters: config.max_characters,
                overlap: config.overlap,
                max_chunks: config.max_chunks_per_document,
                budget: &chunk_budget,
            };
            let (chunks, dense) = source::chunks(text, shape, &limits, embed)?;
            (chunks, dense, false)
        }
        None => {
            let (chunks, dense) = linear_chunks(path, mime_type, text, config, embed, &chunk_budget)?;
            (chunks, dense, true)
        }
    };
    // What the helper's answer left of the document's budget. The enrichment pass runs under the same
    // clock the built-in path's post-processors do.
    let mut enrichment = enrichment(path, text, config, budget.saturating_sub(started.elapsed()));
    if shape.is_some() {
        // The chunks were cut from the file's own text and the enrichment was computed from a
        // rendering of it; place each entity in the text the chunks index, as the built-in path does.
        source::place_entities(text, &mut enrichment.entities);
    }
    let doc = FileMapDoc {
        schema_ver: SCHEMA_VER,
        mime_type: mime_type.to_string(),
        content: text.to_string(),
        metadata: Vec::new(),
        detected_languages: enrichment.detected_languages,
        chunks,
        embedding_model: String::new(),
        embedding_dim: 0,
        keywords: enrichment.keywords,
        entities: enrichment.entities,
        summary: enrichment.summary,
        language_confidences: enrichment.language_confidences,
        config_digest: String::new(),
        // The branch actually taken: a linear cut is what a `.txt` that is not its own UTF-8 text
        // gets, and what a document over the size cutover gets.
        linear_chunked: linear,
        text_fallback: false,
        embed_failed: false,
        processing_warnings: warnings.to_vec(),
    };
    Ok(embed_extracted(path, Extracted { doc, dense }, config))
}

/// The enrichment a blob stores, as the built-in path records it.
#[derive(Default)]
struct Enrichment {
    keywords: Vec<DocKeyword>,
    entities: Vec<DocEntity>,
    summary: Option<DocSummary>,
    detected_languages: Vec<String>,
    language_confidences: Vec<DocLanguageConfidence>,
}

/// The enrichment the built-in path records — keywords, entities, the summary, detected languages and
/// their confidences — computed from the helper's text.
///
/// The built-in path runs no enrichment stage of its own: xberg's extraction pipeline runs the
/// configured post-processors over the text it extracted. A helper answers text and nothing else, so
/// the same pipeline is asked about that text, as `text/plain`, whose extractor takes the bytes as
/// written. A blob then carries the same enrichment whichever side produced the text.
///
/// Best effort, like the embedder: a pass that fails or overruns leaves the document indexed without
/// enrichment rather than losing its text.
fn enrichment(path: &Path, text: &str, config: &DocConfig, budget: Duration) -> Enrichment {
    let mut krz = config.to_xberg();
    let wanted =
        krz.keywords.is_some() || krz.ner.is_some() || krz.summarization.is_some() || krz.language_detection.is_some();
    if !wanted || text.trim().is_empty() || budget.is_zero() {
        return Enrichment::default();
    }
    // The core chunked the helper's text already; asking xberg to cut it again would only cost time.
    krz.chunking = None;
    let runtime = match extraction_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "no extraction runtime for the enrichment pass");
            return Enrichment::default();
        }
    };
    let input = ExtractInput::from_bytes(
        text.as_bytes().to_vec(),
        "text/plain",
        Some(path.to_string_lossy().into_owned()),
    );
    let ledger = crate::extract::doc_guard::AbandonedThreads::global();
    let extracted =
        crate::extract::doc_guard::run_with_deadline(ledger, config.max_abandoned_extractions, budget, move || {
            runtime.block_on(xberg::extract(input, &krz))
        });
    let mut results = match extracted {
        Ok(Ok(result)) => result.results,
        Ok(Err(error)) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "the enrichment pass failed; the document is stored without it"
            );
            return Enrichment::default();
        }
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = ?error,
                "the enrichment pass did not finish inside the document budget; the document is stored without it"
            );
            return Enrichment::default();
        }
    };
    let Some(mut extracted) = results.pop() else {
        tracing::warn!(path = %path.display(), "the enrichment pass returned no document");
        return Enrichment::default();
    };
    Enrichment {
        keywords: keyword_rows(extracted.extracted_keywords.take().unwrap_or_default()),
        entities: entity_rows(extracted.entities.take().unwrap_or_default()),
        summary: extracted.summary.take().map(summary_row),
        detected_languages: extracted.detected_languages.take().unwrap_or_default(),
        language_confidences: map_language_confidences(
            extracted.detected_language_confidences.take().unwrap_or_default(),
        ),
    }
}

/// The linear chunker over the helper's text, with source lines looked up in the file.
fn linear_chunks(
    path: &Path,
    mime_type: &str,
    content: &str,
    config: &DocConfig,
    embed: bool,
    budget: &text::ChunkBudget,
) -> Result<(Vec<DocChunk>, Vec<String>), ExtractError> {
    let inputs: Vec<text::ChunkInput<'_>> =
        crate::extract::doc_guard::linear_chunk_spans(content, config.max_characters, config.overlap)
            .into_iter()
            .map(|(start, end)| text::ChunkInput::of_span(content, start, end))
            .collect();
    let embed = embed && inputs.len() <= config.max_chunks_per_document;
    let source = text::read_text_source(path, mime_type);
    text::build_chunks(content, mime_type, source.as_deref(), inputs, embed, budget)
}
