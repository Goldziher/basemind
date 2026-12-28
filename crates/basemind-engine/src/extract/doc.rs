//! Document extraction tier — non-source files (PDFs, Office docs, emails,
//! images, …) ingested via `xberg::extract` and serialised to
//! `.basemind/blobs/<hash>.doc.msgpack`.
//!
//! Layered on top of the existing `l1` / `l2` blob shape:
//! - `l1`/`l2`/`l3` cover source code (tree-sitter outlines + calls + body hashes)
//! - `doc` covers everything else (PDFs, DOCX, XLSX, EML, HTML, …; images and scanned PDFs when the
//!   OCR tier is compiled in, see [`super::doc_tiers`])
//!
//! When the document feature is on, each extracted chunk carries its embedding
//! vector inline so the scanner can stage it for LanceDB insert without a second
//! pass through the embedding engine.
//!
//! The record itself — [`FileMapDoc`] and its parts, and the configuration — lives in
//! [`super::doc_record`], which compiles without xberg so the ungated helper path can store it.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use xberg::core::config::ExtractionConfig;
use xberg::{ExtractInput, ExtractOptions, extract_with_options};

use super::doc_guard::{self, DeadlineError};
pub(crate) use super::doc_record::admit_to_phase;
pub use super::doc_record::{
    ChunkCutovers, DocChunk, DocConfig, DocEntity, DocKeyword, DocLanguageConfidence, DocSummary, FileMapDoc,
};
use super::{ExtractError, SCHEMA_VER};
use crate::config::DocumentModelProfile;
use crate::config::engine::DocIsolation;
use crate::embed_seam::Embedder;
use crate::ner_seam::NerExtractor;

#[path = "doc_text.rs"]
pub(crate) mod text;

#[path = "doc_source.rs"]
pub(crate) mod source;

#[path = "doc_map.rs"]
mod map;
use map::{entity_rows, keyword_rows, map_language_confidences, metadata_pairs, summary_row, warning_lines};

pub(crate) use super::doc_component::ComponentDoc;

/// [`extract_with_component_using`] with no component: the parity tests' entry, which compares the
/// helper's answer with the in-core extractor's.
#[cfg(test)]
pub(crate) fn extract_with_component(
    path: &Path,
    rel: &str,
    mime_type: &str,
    config: &DocConfig,
    extractor: &dyn super::doc_seam::DocumentExtractor,
) -> Result<ComponentDoc, ExtractError> {
    extract_with_component_using(path, rel, mime_type, config, extractor, None, None)
}

/// Extract `path` through an installed helper, then give its document the vectors `component`
/// produces, or this build's in-process embedder's. The component half runs in both builds;
/// embedding is the part only a `documents` build links.
pub(crate) fn extract_with_component_using(
    path: &Path,
    rel: &str,
    mime_type: &str,
    config: &DocConfig,
    extractor: &dyn super::doc_seam::DocumentExtractor,
    component: Option<Arc<dyn Embedder>>,
    ner: Option<Arc<dyn NerExtractor>>,
) -> Result<ComponentDoc, ExtractError> {
    let outcome = super::doc_component::extract_with_component(path, rel, mime_type, config, extractor)?;
    Ok(match outcome {
        ComponentDoc::Extracted(mut doc) => {
            super::doc_ner::apply_component_ner(&mut doc, config, ner.as_ref());
            let asked = embedding_requested(config) && doc.chunks.len() <= config.max_chunks_per_document;
            let dense: Vec<String> = if asked {
                doc.chunks.iter().map(|chunk| chunk.text.clone()).collect()
            } else {
                Vec::new()
            };
            ComponentDoc::Extracted(Box::new(embed_extracted(
                path,
                Extracted { doc: *doc, dense },
                config,
                component,
            )))
        }
        ComponentDoc::NotUsed => ComponentDoc::NotUsed,
        ComponentDoc::Failed(reason) => ComponentDoc::Failed(reason),
    })
}

#[cfg(test)]
#[path = "doc_component_parity_tests.rs"]
mod component_parity_tests;

#[path = "doc_blobs.rs"]
mod blobs;
pub use blobs::DocBlobs;

/// The runtime that drives xberg's async extraction API from the synchronous rayon scan path, with
/// a blocking pool of its own ([`crate::lance::runtime::extraction`]). xberg 1.0 dropped its
/// `extract_file_sync` wrapper, so basemind owns the sync bridge; rayon workers `block_on` it
/// concurrently.
///
/// A failed build (thread exhaustion) surfaces as an [`ExtractError`] for the file at hand instead of
/// panicking a scan worker; the failure is cached, so later files fail fast the same way.
fn extraction_runtime() -> Result<std::sync::Arc<tokio::runtime::Runtime>, ExtractError> {
    crate::lance::runtime::extraction().map_err(|error| ExtractError::Document(error.to_string()))
}

/// One guarded xberg call. It runs on its own thread under the wall-clock budget, so the text/plain
/// retry in [`extract_doc`] is bounded exactly like the first attempt.
fn run_guarded(
    path: &Path,
    mime_type: Option<&str>,
    krz_config: ExtractionConfig,
    config: &DocConfig,
    budget: std::time::Duration,
) -> Result<xberg::Result<xberg::ExtractionResult>, ExtractError> {
    let mut input = ExtractInput::from_uri(path.to_string_lossy().into_owned());
    input.mime_type = mime_type.map(str::to_string);
    let runtime = extraction_runtime()?;
    let max_threads = crate::embeddings::resolve_embed_threads(config.embed_max_threads);
    let options = ExtractOptions::new().with_max_threads(max_threads);
    let ledger = doc_guard::AbandonedThreads::global();
    let stall = doc_guard::stall_ticket(path);
    doc_guard::run_with_deadline(ledger, config.max_abandoned_extractions, budget, move || {
        if let Some(released) = stall.map(doc_guard::wait_out) {
            return Err(released.into());
        }
        // The global OCR admission limit follows the first thread budget, with xberg's memory clamp.
        static CONFIGURE_RUNTIME: std::sync::Once = std::sync::Once::new();
        CONFIGURE_RUNTIME.call_once(|| {
            if let Err(error) = xberg::configure_runtime(&xberg::ConcurrencyConfig {
                max_threads: Some(max_threads),
                max_concurrent_ocr: None,
            }) {
                tracing::warn!(%error, "xberg's runtime was already configured. Applying the extraction thread limit per call.");
            }
        });
        runtime.block_on(extract_with_options(input, &krz_config, &options))
    })
    .map_err(|error| match error {
        DeadlineError::Elapsed => {
            tracing::warn!(
                path = %path.display(),
                budget_secs = budget.as_secs(),
                abandoned_live = ledger.live(),
                abandoned_cap = config.max_abandoned_extractions,
                "document extraction exceeded [documents] extraction_timeout_secs; abandoning it"
            );
            ExtractError::DocTimeout(budget)
        }
        DeadlineError::AtCapacity { live, cap } => {
            tracing::debug!(
                path = %path.display(),
                abandoned_live = live,
                abandoned_cap = cap,
                "deferring document: abandoned extraction threads are at [documents] max_abandoned_extractions"
            );
            ExtractError::DocDeferred(format!(
                "{live} timed-out extraction threads are still running (cap {cap}, \
                 [documents] max_abandoned_extractions)"
            ))
        }
        DeadlineError::Failed(message) => ExtractError::Document(message),
    })
}

/// The time left for the text/plain retry of a failed extraction: what the first attempt left of
/// `timeout`, so the pair is bounded like one extraction. `Ok(None)` when it left nothing, in which
/// case the original error stands. A document phase that refuses the retry (its budget is spent or
/// the scan was cancelled) is [`ExtractError::DocDeferred`]: the document is owed to the next scan,
/// never recorded as a failure.
fn retry_budget(
    path: &Path,
    timeout: std::time::Duration,
    elapsed: std::time::Duration,
    config: &DocConfig,
) -> Result<Option<std::time::Duration>, ExtractError> {
    let Some(left) = timeout.checked_sub(elapsed).filter(|left| !left.is_zero()) else {
        return Ok(None);
    };
    if let Some(phase) = &config.phase {
        admit_to_phase(path, phase)?;
    }
    Ok(Some(left))
}

/// Run xberg against `path` and translate the result into a `FileMapDoc`.
///
/// `mime_type` may be supplied by the caller (e.g. from `lang::detect`); when
/// `None`, xberg sniffs the file content.
///
/// Extraction runs on a thread of this process or, under [`DocIsolation::Process`], in a pooled worker
/// process; embedding always runs here, because the embedder lives in this process.
pub fn extract_doc(path: &Path, mime_type: Option<&str>, config: &DocConfig) -> Result<FileMapDoc, ExtractError> {
    extract_doc_with(path, mime_type, config, None, None)
}

/// [`extract_doc`], with `component` asked for the document's vectors before this build's
/// in-process embedder and `ner` asked for its entities before the tier compiled into the core
/// (ADR-0063, ADR-0064, #854).
pub(crate) fn extract_doc_with(
    path: &Path,
    mime_type: Option<&str>,
    config: &DocConfig,
    component: Option<Arc<dyn Embedder>>,
    ner: Option<Arc<dyn NerExtractor>>,
) -> Result<FileMapDoc, ExtractError> {
    if let Some(phase) = &config.phase {
        admit_to_phase(path, phase)?;
    }
    let mut extracted = match config.isolation {
        DocIsolation::Thread => extract_unembedded(path, mime_type, config)?,
        DocIsolation::Process => super::doc_pool::extract(path, mime_type, config)?,
    };
    super::doc_ner::apply_component_ner(&mut extracted.doc, config, ner.as_ref());
    Ok(embed_extracted(path, extracted, config, component))
}

/// A document extracted and chunked, before any vector exists: what crosses the pipe from an
/// extraction worker, and what [`embed_extracted`] completes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Extracted {
    /// The document, its chunks carrying no vectors yet.
    pub doc: FileMapDoc,
    /// The text to embed for each chunk, in chunk order; empty when nothing is to be embedded.
    pub dense: Vec<String>,
}

/// Whether this configuration asks for chunk vectors at all.
fn embedding_requested(config: &DocConfig) -> bool {
    config.embed && !matches!(config.document_models, DocumentModelProfile::None_)
}

/// Everything [`extract_doc`] does short of embedding: the extraction itself (under the wall-clock
/// budget), chunking, and the chunk-count cap. This is the part that parses untrusted bytes, so it is
/// the part an extraction worker runs.
pub(crate) fn extract_unembedded(
    path: &Path,
    mime_type: Option<&str>,
    config: &DocConfig,
) -> Result<Extracted, ExtractError> {
    let mut krz_config = config.to_xberg();
    let file_len = std::fs::metadata(path)
        .map_err(|e| ExtractError::Document(format!("cannot stat {}: {e}", path.display())))?
        .len();
    let linear = doc_guard::prefers_linear_chunking(mime_type.unwrap_or(""), file_len, config.chunk_cutovers);
    if linear {
        tracing::debug!(
            path = %path.display(),
            bytes = file_len,
            mime = mime_type.unwrap_or(""),
            "using linear chunking instead of the markdown splitter"
        );
        krz_config.chunking = None;
    }
    // A file that is its own text is chunked from the file; xberg's chunks would be thrown away.
    let shape = source::shape(mime_type.unwrap_or(""));
    if shape.is_some() {
        krz_config.chunking = None;
    }
    let timeout = std::time::Duration::from_secs(config.extraction_timeout_secs);
    let started = std::time::Instant::now();
    let mut outcome = run_guarded(path, mime_type, krz_config.clone(), config, timeout)?;
    let mut text_fallback = false;
    if let Err(error) = &outcome
        && super::doc_fallback::should_retry_as_text(mime_type, error)
        && let Some(retry_budget) = retry_budget(path, timeout, started.elapsed(), config)?
    {
        tracing::warn!(
            path = %path.display(),
            mime = mime_type.unwrap_or(""),
            error = %error,
            "structured document extraction failed; retrying as text/plain with linear chunking"
        );
        krz_config.chunking = None;
        match run_guarded(path, Some("text/plain"), krz_config, config, retry_budget)? {
            Ok(result) => {
                outcome = Ok(result);
                text_fallback = true;
            }
            Err(retry_error) => tracing::warn!(
                path = %path.display(),
                error = %retry_error,
                "text/plain retry also failed; reporting the original error"
            ),
        }
    }
    let linear = linear || text_fallback;
    let mut extraction = outcome.map_err(|e| ExtractError::Document(e.to_string()))?;
    let mut result = extraction.results.pop().ok_or_else(|| {
        let message = extraction
            .errors
            .into_iter()
            .next()
            .map(|e| e.message)
            .unwrap_or_else(|| "xberg returned no extracted document".to_string());
        ExtractError::Document(message)
    })?;
    if let Some(warning) = super::doc_tiers::textless_pdf_warning(&result.mime_type, &result.content) {
        tracing::warn!(path = %path.display(), "{warning}");
    }

    let budget = text::ChunkBudget::new(std::time::Duration::from_secs(config.extraction_timeout_secs));
    let chunked = source::chunk_document(
        path,
        shape,
        &mut result,
        linear,
        config,
        embedding_requested(config),
        &budget,
    )?;
    let (chunks, dense_inputs) = (chunked.chunks, chunked.dense);

    if chunks.len() > config.max_chunks_per_document {
        tracing::warn!(
            path = %path.display(),
            chunks = chunks.len(),
            cap = config.max_chunks_per_document,
            "document exceeds max_chunks_per_document; indexed without vectors"
        );
    }
    let metadata = metadata_pairs(&result.metadata);
    let processing_warnings = warning_lines(&result.processing_warnings);

    let keywords = keyword_rows(result.extracted_keywords);

    let mut entities = entity_rows(result.entities);
    if chunked.from_source {
        source::place_entities(&chunked.content, &mut entities);
    }

    let summary = result.summary.map(summary_row);

    let language_confidences = map_language_confidences(result.detected_language_confidences);

    let doc = FileMapDoc {
        config_digest: String::new(),
        schema_ver: SCHEMA_VER,
        mime_type: result.mime_type.into_owned(),
        content: chunked.content,
        metadata,
        detected_languages: result.detected_languages,
        chunks,
        embedding_model: String::new(),
        embedding_dim: 0,
        keywords,
        entities,
        summary,
        language_confidences,
        linear_chunked: linear,
        text_fallback,
        embed_failed: false,
        processing_warnings,
    };
    Ok(Extracted {
        doc,
        dense: dense_inputs,
    })
}

/// Give an [`Extracted`] document its vectors, in this process. An embedder that cannot load or run
/// leaves the document indexed without vectors: it is still found by the lexical lane, and the vector
/// lane says it has none (review M1).
pub(crate) fn embed_extracted(
    path: &Path,
    extracted: Extracted,
    config: &DocConfig,
    component: Option<Arc<dyn Embedder>>,
) -> FileMapDoc {
    let Extracted { mut doc, dense } = extracted;
    if !(embedding_requested(config) && !dense.is_empty()) {
        return doc;
    }
    let preset = config.embedding_preset.as_deref().unwrap_or("balanced");
    let embedded = text::embed_chunks(&dense, &mut doc.chunks, |inputs| {
        text::embed_document_inputs(
            preset,
            config.embed_max_threads,
            config.embed_batch_size,
            config.onnx_provider,
            component.as_ref(),
            inputs,
        )
    });
    match embedded {
        Ok(dim) => {
            doc.embedding_dim = dim;
            if dim > 0 {
                doc.embedding_model = config.embedding_preset.as_deref().map_or_else(
                    || "default".to_string(),
                    |p| crate::embed_presets::model_key(p).into_owned(),
                );
            }
        }
        Err(reason) => {
            tracing::warn!(path = %path.display(), %reason, "document indexed without vectors");
            doc.embed_failed = true;
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::backpressure::DocPhase;
    use crate::config::{KeywordsConfig, NerBackend, NerConfig, SummarizationConfig};
    use xberg::core::config::OcrMode;
    use xberg::core::config::processing::ChunkerType;
    use xberg::types::{HeadingContext, HeadingLevel};

    /// Build a `DocConfig` with every enrichment post-processor turned on so a
    /// profile that strips them is observable in `to_xberg`'s output.
    fn doc_config_all_enrichment_on(profile: DocumentModelProfile) -> DocConfig {
        DocConfig {
            keywords: KeywordsConfig {
                enabled: true,
                ..KeywordsConfig::default()
            },
            ner: NerConfig {
                enabled: true,
                ..NerConfig::default()
            },
            summarization: SummarizationConfig {
                enabled: true,
                ..SummarizationConfig::default()
            },
            document_models: profile,
            ..DocConfig::default()
        }
    }

    #[test]
    fn an_unreadable_document_fails_with_the_stat_error_instead_of_picking_a_chunker_blind() {
        let missing = std::env::temp_dir().join("basemind-no-such-document.md");
        let error = extract_unembedded(&missing, Some("text/markdown"), &DocConfig::default())
            .expect_err("a missing file cannot be extracted");
        let message = error.to_string();
        assert!(message.contains("cannot stat"), "{message}");
        assert!(message.contains("basemind-no-such-document.md"), "{message}");
    }

    #[test]
    fn the_text_retry_gets_only_the_budget_the_first_attempt_left() {
        use std::time::Duration;
        let path = Path::new("a.yaml");
        let config = DocConfig::default();
        let secs = Duration::from_secs;
        assert!(matches!(retry_budget(path, secs(60), secs(45), &config), Ok(Some(left)) if left == secs(15)));
        assert!(matches!(retry_budget(path, secs(60), secs(60), &config), Ok(None)));
        assert!(matches!(retry_budget(path, secs(60), secs(90), &config), Ok(None)));
    }

    #[test]
    fn the_text_retry_is_refused_once_the_phase_budget_is_spent() {
        use std::time::Duration;
        let phase = Arc::new(DocPhase::with_budget(Duration::ZERO));
        let config = DocConfig {
            phase: Some(phase),
            ..DocConfig::default()
        };
        let refused = retry_budget(
            Path::new("a.yaml"),
            Duration::from_secs(60),
            Duration::from_secs(1),
            &config,
        );
        assert!(matches!(refused, Err(ExtractError::DocDeferred(_))), "{refused:?}");
    }

    #[test]
    fn the_text_retry_is_deferred_when_the_scan_is_cancelled() {
        use std::time::Duration;
        let cancel = crate::scanner::ScanCancel::new();
        let phase = Arc::new(DocPhase::default());
        phase.begin_cancellable(Duration::from_secs(600), &cancel);
        cancel.cancel();
        let config = DocConfig {
            phase: Some(phase),
            ..DocConfig::default()
        };
        let refused = retry_budget(
            Path::new("a.yaml"),
            Duration::from_secs(60),
            Duration::from_secs(1),
            &config,
        );
        assert!(
            matches!(&refused, Err(ExtractError::DocDeferred(reason)) if reason.contains("cancelled")),
            "{refused:?}"
        );
    }

    #[test]
    fn to_xberg_full_profile_keeps_enrichment_and_the_compiled_tiers() {
        let cfg = doc_config_all_enrichment_on(DocumentModelProfile::Full);
        let x = cfg.to_xberg();
        assert!(x.keywords.is_some(), "Full keeps keyword extraction");
        assert_eq!(
            x.ner.is_some(),
            crate::extract::doc_tiers::ner_compiled(),
            "Full runs NER exactly when the tier is compiled in"
        );
        assert!(x.summarization.is_some(), "Full keeps summarisation");
        assert_eq!(
            matches!(x.ocr_mode, OcrMode::Disabled),
            !crate::extract::doc_tiers::ocr_compiled(),
            "Full leaves OCR on exactly when the tier is compiled in"
        );
        assert!(x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none());
    }

    #[test]
    fn to_xberg_code_only_strips_enrichment_disables_ocr_keeps_embeddings() {
        let cfg = doc_config_all_enrichment_on(DocumentModelProfile::CodeOnly);
        let x = cfg.to_xberg();
        assert!(x.keywords.is_none(), "CodeOnly forces keywords off");
        assert!(x.ner.is_none(), "CodeOnly forces NER off");
        assert!(x.summarization.is_none(), "CodeOnly forces summarisation off");
        assert!(matches!(x.ocr_mode, OcrMode::Disabled), "CodeOnly disables OCR");
        assert!(x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none());
    }

    #[test]
    fn to_xberg_none_profile_strips_everything_including_embeddings() {
        let cfg = doc_config_all_enrichment_on(DocumentModelProfile::None_);
        let x = cfg.to_xberg();
        assert!(x.keywords.is_none(), "None strips keywords");
        assert!(x.ner.is_none(), "None strips NER");
        assert!(x.summarization.is_none(), "None strips summarisation");
        assert!(matches!(x.ocr_mode, OcrMode::Disabled), "None disables OCR");
        assert!(
            x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none(),
            "None skips embeddings entirely even when embed = true"
        );
    }

    #[test]
    fn abstractive_summarization_falls_back_to_extractive() {
        let cfg = DocConfig {
            summarization: SummarizationConfig {
                enabled: true,
                strategy: crate::config::SummarizationStrategy::Abstractive,
                max_tokens: Some(64),
            },
            ..DocConfig::default()
        };
        let summarization = cfg.to_xberg().summarization.expect("summarisation stays on");
        assert_eq!(summarization.strategy, xberg::SummaryStrategy::Extractive);
        assert_eq!(summarization.max_tokens, Some(64));
        assert!(summarization.llm.is_none());
    }

    #[test]
    fn the_llm_ner_backend_is_never_handed_to_xberg() {
        let cfg = DocConfig {
            ner: NerConfig {
                enabled: true,
                backend: NerBackend::Llm,
                ..NerConfig::default()
            },
            ..DocConfig::default()
        };
        assert!(cfg.to_xberg().ner.is_none());
    }

    #[test]
    fn to_xberg_defers_embedding_to_basemind() {
        let cfg = DocConfig {
            embed: true,
            embed_batch_size: 8,
            ..DocConfig::default()
        };
        let x = cfg.to_xberg();
        assert!(
            x.chunking.as_ref().and_then(|c| c.embedding.as_ref()).is_none(),
            "basemind must embed the breadcrumbed retrieval view after extraction"
        );
    }

    #[test]
    fn to_xberg_bounds_pages_timeout_and_disables_duplicate_cache() {
        let cfg = DocConfig {
            max_pages: 37,
            extraction_timeout_secs: 42,
            ..doc_config_all_enrichment_on(DocumentModelProfile::Full)
        };

        let xberg = cfg.to_xberg();
        let security = xberg.security_limits.expect("security limits configured");
        let chunking = xberg.chunking.expect("chunking configured");

        assert!(
            !xberg.use_cache,
            "basemind's content-addressed blob cache is the only extraction cache"
        );
        assert_eq!(xberg.extraction_timeout_secs, 42);
        assert_eq!(security.max_pages, Some(37));
        assert_eq!(chunking.chunker_type, ChunkerType::Markdown);
    }

    fn input<'a>(text: &str, context: Option<&'a HeadingContext>) -> text::ChunkInput<'a> {
        text::ChunkInput {
            text: text.to_string(),
            byte_start: 0,
            byte_end: text.len(),
            kind: String::new(),
            pages: Some((3, 4)),
            section: vec!["Guide".to_string()],
            heading_context: context,
        }
    }

    #[test]
    fn dense_retrieval_text_adds_breadcrumb_without_changing_source() {
        let source = "## Setup\n\nInstall dependencies.";
        let context = HeadingContext {
            headings: vec![
                HeadingLevel {
                    level: 1,
                    text: "Guide".to_string(),
                },
                HeadingLevel {
                    level: 2,
                    text: "Setup".to_string(),
                },
            ],
        };

        let (stored, retrieval) = text::build_chunks(
            source,
            "text/markdown",
            None,
            vec![input(source, Some(&context))],
            true,
            &text::ChunkBudget::unbounded(),
        )
        .unwrap();

        assert_eq!(stored[0].text, source);
        assert_eq!((stored[0].byte_start, stored[0].byte_end), (0, 31));
        assert_eq!(stored[0].section, vec!["Guide".to_string()]);
        assert_eq!(stored[0].page_start, None, "a Markdown file has no pages");
        assert_eq!(
            retrieval,
            vec!["# Guide > ## Setup\n\nInstall dependencies.".to_string()]
        );
    }

    #[test]
    fn paged_formats_keep_their_pages_and_embedding_off_builds_no_input() {
        let source = "Exact source span";
        let (stored, retrieval) = text::build_chunks(
            source,
            "application/pdf",
            None,
            vec![input(source, None)],
            false,
            &text::ChunkBudget::unbounded(),
        )
        .unwrap();
        assert_eq!(stored[0].text, "Exact source span");
        assert_eq!((stored[0].page_start, stored[0].page_end), (Some(3), Some(4)));
        assert!(retrieval.is_empty());
    }

    #[test]
    fn language_confidences_are_persisted_without_xberg_types() {
        let mapped = map_language_confidences(vec![xberg::types::LanguageConfidence {
            language: "eng".to_string(),
            confidence: 0.98,
            proportion: 0.75,
            script: "Latin".to_string(),
            reliable: true,
        }]);

        assert_eq!(
            mapped,
            vec![DocLanguageConfidence {
                language: "eng".to_string(),
                confidence: 0.98,
                proportion: 0.75,
                script: "Latin".to_string(),
                reliable: true,
            }]
        );
    }
}
