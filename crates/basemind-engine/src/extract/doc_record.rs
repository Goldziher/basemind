//! The document record: the plain shapes a `.doc.msgpack` blob holds, and the configuration a
//! document pass reads, with no extraction engine linked.
//!
//! These types live outside the `documents` feature because the ungated half of the tier — asking
//! an installed helper and storing its answer — needs them (ADR-0064, #855). The built-in xberg
//! pipeline in [`super::doc`] fills the same records, which is what keeps a helper's blob and a
//! built-in blob the same shape.
//!
//! In a build without the document stack the pass that calls these is not compiled yet (#855 slice
//! C), so the seam is allowed to be unused rather than deleted: it is the half a `slim` build keeps.
#![cfg_attr(not(feature = "documents"), allow(dead_code))]

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::ExtractError;
use super::doc_seam::ExtractedDocument;
use crate::backpressure::DocPhase;
use crate::config::engine::DocIsolation;
use crate::config::{
    DocLanguageConfig, DocumentModelProfile, KeywordsConfig, NerConfig, OnnxProvider, SummarizationConfig,
};

/// Per-file document extraction result. Mirrors the shape of `FileMapL1` —
/// `schema_ver` for migration, plus the structured xberg output we care
/// about for downstream vector search.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileMapDoc {
    pub schema_ver: u16,
    /// IANA MIME type as reported by xberg's detector.
    pub mime_type: String,
    /// Plain-text representation of the document (concatenation of all chunks
    /// before chunking is applied; not exactly the source bytes).
    pub content: String,
    /// Document-level metadata (author, title, dates, format-specific keys).
    /// Flattened to `String -> String` so the on-disk shape stays stable.
    pub metadata: Vec<(String, String)>,
    /// ISO 639-3 language codes detected in the content, when language
    /// detection succeeded. (Xberg's wrapper around `whatlang` normalises
    /// every detected variant to its three-letter ISO 639-3 code — see
    /// `xberg::language_detection::lang_to_iso639_3`.)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_languages: Vec<String>,
    /// Chunks, each with its embedding vector inline. Empty when chunking is
    /// disabled in the xberg config; embedding fields empty when the
    /// embedding engine is not configured.
    pub chunks: Vec<DocChunk>,
    /// Name of the embedding model that produced the vectors. Empty when no
    /// embeddings were generated. Used by the LanceDB layer to detect
    /// model-change wipes.
    pub embedding_model: String,
    /// Length of each chunk embedding vector. 0 when no embeddings.
    pub embedding_dim: u16,
    /// Keywords extracted from `content` when keyword analysis is enabled.
    ///
    /// Appended at the TAIL of the struct so msgpack positional decoding stays
    /// backward-compatible: older `.doc.msgpack` blobs deserialize via
    /// `#[serde(default)]`, surfacing an empty vec without forcing a schema bump.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<DocKeyword>,
    /// Named entities detected in `content` by the NER backend (or empty when NER is off).
    ///
    /// TAIL field for the same reason as `keywords` — additive within the
    /// minor-version schema policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<DocEntity>,
    /// Document-level summary produced by the summarisation post-processor.
    /// `None` when summarisation was disabled at scan time or when xberg
    /// declined to produce one (e.g. empty content).
    ///
    /// TAIL field — pre-iter-7 blobs deserialise via `#[serde(default)]` and
    /// surface as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<DocSummary>,
    /// Structured language detection results reported by xberg 1.1.
    ///
    /// Tail field so older positional msgpack blobs remain readable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub language_confidences: Vec<DocLanguageConfidence>,
    /// Fingerprint ([`crate::config::rules::doc_digest`]) of the extraction settings this document
    /// was produced under; a blob under a different digest is re-extracted. Stamped by the scanner,
    /// empty straight out of `extract_doc` and on blobs that predate the field (adopted on first
    /// reuse). Tail field for the same reason as `language_confidences`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub config_digest: String,
    /// True when the chunks came from the linear fixed-size chunker instead of xberg's markdown
    /// splitter (large text-like files; see [`super::doc_guard`]). Tail field, absent in older blobs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub linear_chunked: bool,
    /// True when xberg's structured extractor rejected the file (parse error or security limit) and
    /// it was re-read as `text/plain` instead; implies `linear_chunked`. Tail field, absent in older
    /// blobs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_fallback: bool,
    /// True when vectors were asked for and the embedder could not produce them: the document owes
    /// its vectors and is re-extracted once the embedder works. Tail field, absent in older blobs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub embed_failed: bool,
    /// xberg's processing warnings for this document as `source: message` lines (at most
    /// 8): present means the document was extracted only in part (for
    /// example HTML nested past xberg's depth limit). Tail field, absent in older blobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processing_warnings: Vec<String>,
}

/// Stable mirror of xberg's per-language confidence metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct DocLanguageConfidence {
    /// ISO 639-3 language code.
    pub language: String,
    /// Detector confidence in `[0.0, 1.0]`.
    pub confidence: f64,
    /// Share of analyzed document content attributed to this language.
    pub proportion: f64,
    /// Detected writing system, such as `Latin` or `Cyrillic`.
    pub script: String,
    /// Whether xberg considers this detection reliable.
    pub reliable: bool,
}

/// Mirror of `xberg::keywords::Keyword`, narrowed to the fields we persist.
/// We do not re-export xberg's `Keyword` directly because we control the
/// on-disk blob shape and want a forward-compatible string for `algorithm`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct DocKeyword {
    /// Verbatim keyword span.
    pub text: String,
    /// Backend-reported score. YAKE scores lower-is-better; RAKE higher-is-better.
    pub score: f32,
    /// `"yake"` or `"rake"` — the xberg `KeywordAlgorithm` variant stringified
    /// so consumers don't need to depend on the xberg enum.
    pub algorithm: String,
}

/// Mirror of `xberg::types::entity::Entity` with `EntityCategory` flattened
/// to a string. Flattening keeps the blob shape forward-compatible: xberg
/// can add `EntityCategory` variants without invalidating our cached blobs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct DocEntity {
    /// Lowercase category name — `"person"`, `"organization"`, `"location"`,
    /// `"date"`, `"time"`, `"money"`, `"percent"`, `"email"`, `"phone"`,
    /// `"url"`, or any caller-supplied custom label.
    pub category: String,
    /// Raw mention text exactly as it appeared in `content`.
    pub text: String,
    /// Byte-offset span start in `content`.
    pub start: u32,
    /// Byte-offset span end in `content` (exclusive).
    pub end: u32,
    /// Backend-reported confidence in `[0.0, 1.0]`. `None` when the backend does
    /// not expose confidence scores (e.g. some LLM modes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

/// Mirror of `xberg::DocumentSummary` with `SummaryStrategy` flattened to
/// a string. Flattening keeps the blob shape forward-compatible: xberg can
/// add `SummaryStrategy` variants without invalidating our cached blobs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct DocSummary {
    /// Plain-prose summary text.
    pub text: String,
    /// Strategy that produced this summary: `"extractive"` (TextRank). Blobs written before LLM
    /// summarization was removed may still say `"abstractive"`.
    pub strategy: String,
    /// Approximate token count of `text`, when the backend reports one. `None`
    /// when the backend (typically the extractive path) does not measure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_count: Option<u32>,
}

/// A single chunked region of a document.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DocChunk {
    /// UTF-8 byte offset where this chunk starts in the original text.
    pub byte_start: u32,
    /// UTF-8 byte offset where this chunk ends.
    pub byte_end: u32,
    /// The chunk text. Stored even when an embedding is present so MCP search
    /// can return snippets without round-tripping to the source file.
    pub text: String,
    /// Embedding vector. Empty when chunking ran without an embedding config.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embedding: Vec<f32>,
    /// xberg's classification of the chunk (`heading`, `table_like`, `code_block`, ...), snake
    /// case; empty for the linear chunker. Tail fields from here on: older blobs decode them empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// Pages (slides) the chunk spans, 1-based; paged formats only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
    /// Heading trail the chunk sits under, outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section: Vec<String>,
    /// Source lines the chunk came from, 1-based; text sources only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
}

/// Caller-supplied knobs for document extraction.
///
/// Kept independent from xberg's full `ExtractionConfig` so the scanner
/// callsite stays readable; we translate to `ExtractionConfig` at the boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocConfig {
    pub max_pages: usize,
    pub extraction_timeout_secs: u64,
    /// Cap on timed-out extraction threads still running (`[documents] max_abandoned_extractions`).
    /// At the cap, further extractions are deferred instead of spawning another thread.
    pub max_abandoned_extractions: usize,
    /// Whole-scan document-phase budget, shared by every document of one scan. `None` (direct callers,
    /// tests) means unbounded. Never sent to an extraction worker: the budget is spent by the parent.
    #[serde(skip)]
    pub phase: Option<Arc<DocPhase>>,
    /// Size cutovers above which text-like files skip xberg's quadratic markdown splitter.
    pub chunk_cutovers: ChunkCutovers,
    /// Chunk-count cap (`[documents] max_chunks_per_document`). A document over it, whichever chunker
    /// cut it, is not embedded; its chunks are kept, so the lexical lane still finds it.
    pub max_chunks_per_document: usize,
    pub max_characters: usize,
    pub overlap: usize,
    pub embedding_preset: Option<String>,
    pub embed: bool,
    pub language: DocLanguageConfig,
    pub keywords: KeywordsConfig,
    pub ner: NerConfig,
    /// Summarisation knobs (`enabled`, `max_tokens`; `strategy` is always extractive).
    pub summarization: SummarizationConfig,
    /// Bounded thread cap for xberg's internal ONNX embedding fan-out.
    /// `0` resolves to `max(2, cores / 4)` via `crate::embeddings::resolve_embed_threads`.
    pub embed_max_threads: usize,
    /// Chunks embedded per ONNX call (from `[resources].embed_batch_size`). Threaded into the
    /// xberg `EmbeddingConfig` so the document tier honours the same batch cap as the code-search
    /// and query embed paths.
    pub embed_batch_size: usize,
    /// Which model families run during extraction (from `[resources].document_models`). Narrower
    /// profiles strip enrichment / embeddings to shrink the scan-time footprint — see
    /// [`crate::config::DocumentModelProfile`] and [`DocConfig::to_xberg`].
    pub document_models: DocumentModelProfile,
    /// ONNX execution provider for the embedder and xberg's NER model (from
    /// `[resources].onnx_provider`).
    pub onnx_provider: OnnxProvider,
    /// Cap on total uncompressed bytes unpacked from one archive (from `[documents].max_archive_bytes`).
    pub max_archive_bytes: usize,
    /// Cap on entries in one archive (from `[documents].max_archive_entries`).
    pub max_archive_entries: usize,
    /// Where extraction runs: on a thread of this process, or in a pooled worker process
    /// (`[documents] isolate`, an operator setting; see [`super::doc_pool`]).
    #[serde(default)]
    pub isolation: DocIsolation,
}

impl Default for DocConfig {
    fn default() -> Self {
        Self {
            max_pages: 500,
            extraction_timeout_secs: 120,
            max_abandoned_extractions: 4,
            phase: None,
            chunk_cutovers: ChunkCutovers {
                markdown_bytes: 1024 * 1024,
                plain_text_bytes: 4 * 1024 * 1024,
            },
            max_chunks_per_document: 2000,
            max_characters: 1000,
            overlap: 200,
            embedding_preset: Some("balanced".to_string()),
            embed: true,
            language: DocLanguageConfig::default(),
            keywords: KeywordsConfig::default(),
            ner: NerConfig::default(),
            summarization: SummarizationConfig::default(),
            embed_max_threads: 0,
            embed_batch_size: 32,
            document_models: DocumentModelProfile::default(),
            onnx_provider: OnnxProvider::default(),
            max_archive_bytes: 64 * 1024 * 1024,
            max_archive_entries: 1000,
            isolation: DocIsolation::Thread,
        }
    }
}

/// Size cutovers above which a text-like document skips the markdown splitter. Lives here so a
/// build without the document stack can describe the same configuration its helper answered under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkCutovers {
    /// Structured or marked-up text: markdown, csv, json, yaml, xml, toml, ini.
    pub markdown_bytes: u64,
    /// `text/plain`: `.txt`, `.log` and friends.
    pub plain_text_bytes: u64,
}

/// How a source's lines group, which decides where a chunk may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Paragraphs and log lines.
    Prose,
    /// One record per line; `header` when the first line names the columns, `quoted` when a field
    /// in double quotes may hold a line break (CSV).
    Records { header: bool, quoted: bool },
    /// Nested keys, by indentation.
    Tree,
}

/// The shape of a document of `mime` when its file is its text, else `None`.
pub(crate) fn shape(mime: &str) -> Option<Shape> {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match mime.as_str() {
        "text/plain" => Some(Shape::Prose),
        "text/csv" | "application/csv" => Some(Shape::Records {
            header: true,
            quoted: true,
        }),
        "text/tab-separated-values" => Some(Shape::Records {
            header: true,
            quoted: false,
        }),
        "application/x-ndjson" | "application/jsonl" | "application/x-jsonlines" => Some(Shape::Records {
            header: false,
            quoted: false,
        }),
        "application/json" | "text/json" | "application/yaml" | "application/x-yaml" | "text/yaml" | "text/x-yaml"
        | "application/toml" | "application/x-toml" | "text/toml" | "text/x-toml" => Some(Shape::Tree),
        _ => None,
    }
}

/// The text of the file at `path`, when it is UTF-8 and not only whitespace.
pub(crate) fn read(path: &Path) -> Option<String> {
    let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

/// Admit one more document to the scan's document phase, or defer it.
pub(crate) fn admit_to_phase(path: &Path, phase: &DocPhase) -> Result<(), ExtractError> {
    phase.admit().map_err(|spent| {
        if spent.cancelled {
            tracing::debug!(path = %path.display(), "the scan was cancelled; deferring the document to the next scan");
            return ExtractError::DocDeferred("the scan was cancelled before the document started".to_owned());
        }
        tracing::debug!(
            path = %path.display(),
            elapsed_secs = spent.elapsed.as_secs(),
            budget_secs = spent.budget.as_secs(),
            "document-phase budget spent ([documents] phase_budget_secs); deferring the document to the next scan"
        );
        ExtractError::DocDeferred(format!(
            "the {}s document-phase budget ([documents] phase_budget_secs) is spent",
            spent.budget.as_secs()
        ))
    })
}

/// Whether the built-in path would cut this document linearly: its file is not its own UTF-8 text,
/// or its type takes the linear chunker at any size (structured data, or a text-like file past its
/// size cutover). The helper answers the chunks; this only records which chunker produced them, as
/// the built-in path records its own.
pub(crate) fn chunked_from_decoded_text(path: &Path, mime: &str, cutovers: ChunkCutovers) -> bool {
    if shape(mime).is_some() && read(path).is_none() {
        return true;
    }
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let text_like = mime.starts_with("text/")
        || mime == "message/rfc822"
        || ["json", "yaml", "xml", "toml", "csv"]
            .iter()
            .any(|marker| mime.contains(marker));
    if !text_like {
        return false;
    }
    let office = mime.contains("officedocument") || mime.contains("opendocument");
    let structured = mime.contains("json") && !office
        || ["yaml", "xml", "svg", "csv", "tab-separated"]
            .iter()
            .any(|marker| mime.contains(marker))
            && !office
        || mime.contains("toml") && !office;
    if structured {
        return true;
    }
    let len = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let limit = if mime == "text/plain" {
        cutovers.plain_text_bytes
    } else {
        cutovers.markdown_bytes
    };
    len > limit
}

/// The blob a helper's answer becomes: the helper's text, chunks and enrichment, in the shape the
/// built-in path stores.
///
/// The helper computes what the core would otherwise compute with the extraction stack, so the
/// core copies rather than re-derives (ADR-0064). Entities carry no byte span over the wire; each
/// is placed in the text here, as the built-in path places the ones its engine found in a
/// rendering that is not the indexed text.
pub(crate) fn from_extracted(
    path: &Path,
    mime_type: &str,
    config: &DocConfig,
    extracted: ExtractedDocument,
) -> FileMapDoc {
    let linear_chunked = chunked_from_decoded_text(path, mime_type, config.chunk_cutovers);
    // ~keep The helper answers its own enrichment policy; the effective configuration is the
    // ~keep authority. Storing what the config switched off would make a scan's blobs depend on
    // ~keep which side extracted them, so each enrichment the config disables is dropped here.
    let mut entities: Vec<DocEntity> = if config.ner.enabled {
        extracted
            .entities
            .iter()
            .map(|entity| DocEntity {
                category: entity.category.clone(),
                text: entity.text.clone(),
                start: 0,
                end: 0,
                confidence: None,
            })
            .collect()
    } else {
        Vec::new()
    };
    if config.ner.enabled {
        place_entities(&extracted.text, &mut entities);
    }
    let confidences: Vec<DocLanguageConfidence> = extracted
        .languages
        .iter()
        .map(|language| DocLanguageConfidence {
            language: language.language.clone(),
            confidence: language.confidence,
            proportion: 0.0,
            script: String::new(),
            reliable: true,
        })
        .collect();
    FileMapDoc {
        schema_ver: super::SCHEMA_VER,
        mime_type: mime_type.to_string(),
        content: extracted.text,
        metadata: Vec::new(),
        detected_languages: extracted.detected_languages,
        chunks: extracted
            .chunks
            .into_iter()
            .map(|chunk| DocChunk {
                byte_start: chunk.byte_start,
                byte_end: chunk.byte_end,
                text: chunk.text,
                embedding: Vec::new(),
                kind: chunk.source.unwrap_or_default(),
                page_start: chunk.page_start,
                page_end: chunk.page_end,
                section: chunk.section,
                line_start: chunk.line_start,
                line_end: chunk.line_end,
            })
            .collect(),
        embedding_model: String::new(),
        embedding_dim: 0,
        keywords: if config.keywords.enabled {
            extracted
                .keywords
                .into_iter()
                .take(config.keywords.max_keywords)
                .map(|keyword| DocKeyword {
                    text: keyword.term,
                    score: keyword.score,
                    algorithm: keyword.algorithm,
                })
                .collect()
        } else {
            Vec::new()
        },
        entities,
        summary: if config.summarization.enabled {
            extracted.summary.map(|text| DocSummary {
                text,
                strategy: "extractive".to_string(),
                token_count: None,
            })
        } else {
            None
        },
        language_confidences: confidences,
        config_digest: String::new(),
        linear_chunked,
        text_fallback: false,
        embed_failed: false,
        processing_warnings: extracted.warnings,
    }
}

/// Point each entity at its text in `source`, searching forward from the previous match.
fn place_entities(source: &str, entities: &mut [DocEntity]) {
    let bytes = source.as_bytes();
    let mut cursor = 0usize;
    for entity in entities.iter_mut() {
        if !entity.text.is_empty()
            && let Some(found) = memchr::memmem::find(&bytes[cursor..], entity.text.as_bytes())
        {
            let start = cursor + found;
            cursor = start + entity.text.len();
            entity.start = u32::try_from(start).unwrap_or(u32::MAX);
            entity.end = u32::try_from(cursor).unwrap_or(u32::MAX);
        }
    }
}
