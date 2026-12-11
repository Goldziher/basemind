//! `documents`: the document tier's extraction, chunking and enrichment as a basemind component
//! (ADR-0063, ADR-0064, #855).
//!
//! The component answers what the core would otherwise compute with the extraction stack it is not
//! built with: the text, the chunks it is cut into, and the keywords, summary and languages of the
//! document (protocol 5). It links the same xberg crate the core links, asks it with the same
//! configuration, and cuts the text with the core's own rules (`chunk.rs`), so the blob the host
//! stores is the one its built-in path would have written.
//!
//! A file the helper does not cover is `Declined`, so the host runs its built-in extractor; a file
//! that does not parse is `Failed` with the reason, so the host records one degraded document
//! instead of losing the scan.

use std::sync::{Mutex, OnceLock};

use basemind_component_protocol::{
    BasemindComponent, BatchFile, Capability, ComponentCallError, Describe, ExtractBatch, ExtractBatchResult,
    ExtractOutcome, ExtractedDocument, ExtractedEntity, ExtractedKeyword, ExtractedLanguage, PROTOCOL_VERSION, Request,
    Response, decode_request, encode_describe, encode_response,
};
use xberg::ExtractInput;
use xberg::core::config::ExtractionConfig;
use xberg::core::config::processing::{ChunkerType, ChunkingConfig, TableChunkingMode};
use xberg::core::config::{LanguageDetectionConfig, OutputFormat};

pub mod chunk;

/// The component id alef's manifest and the host's index both name.
pub const COMPONENT: &str = "documents";

/// The engine id the host expects this text from.
pub const ENGINE: &str = "xberg";

/// The xberg release the component links, for the capability row. Informational: the host routes by
/// the component id, and alef's lock is what pins the build.
pub const ENGINE_VERSION: &str = "1.6.0";

/// The document the component extracts, by extension: the three formats it covers today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Markdown, rendered to Markdown.
    Markdown,
    /// Plain text, taken as written.
    Text,
    /// A Jupyter notebook, rendered to Markdown from its cells.
    Notebook,
}

impl Format {
    /// The format of `path`, or `None` when the component does not cover it.
    #[must_use]
    pub fn of(path: &str) -> Option<Self> {
        let extension = path.rsplit('.').next()?.to_ascii_lowercase();
        match extension.as_str() {
            "md" | "markdown" | "mdown" | "mkd" => Some(Self::Markdown),
            "txt" | "text" | "log" => Some(Self::Text),
            "ipynb" => Some(Self::Notebook),
            _ => None,
        }
    }

    /// The MIME type the extractor is told, which is the type the core's detector reports for the
    /// extension. The host's hint wins when it names the same file: a dependency's documentation can
    /// carry its own type (ADR-0049).
    fn mime(self, hint: &str) -> &str {
        match self {
            Self::Markdown => "text/markdown",
            // A notebook is JSON that xberg's notebook extractor claims by extension.
            Self::Notebook => "application/x-ipynb+json",
            Self::Text => {
                if hint.starts_with("text/") {
                    hint
                } else {
                    "text/plain"
                }
            }
        }
    }
}

/// Extract, chunk and enrich the document `bytes`, which the host read from `path`.
///
/// `mime_type` is the host's type hint, used only for plain text: Markdown and notebooks are told
/// their own type so a mis-detected hint cannot change the rendering.
///
/// # Errors
///
/// Why the document could not be extracted: it is not UTF-8 text, the extractor refused the bytes,
/// or it returned no document. The message is what the host records as the document's degradation.
pub fn extract(path: &str, mime_type: &str, bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let format = Format::of(path).ok_or_else(|| format!("{path}: this component does not cover the format"))?;
    // A text file is its own extraction: the core reads the file rather than trusting a renderer,
    // and taking the bytes here is the same answer without a parser in the way. The enrichment
    // still runs over that text, as the core's post-processors do.
    if format == Format::Text
        && let Ok(text) = std::str::from_utf8(bytes)
        && !text.trim().is_empty()
    {
        let mut document = enriched(path, text.as_bytes())?;
        document.text = text.to_owned();
        document.chunks = chunk::text_chunks(text);
        return Ok(document);
    }
    extract_with_xberg(path, format, format.mime(mime_type), bytes)
}

/// Run xberg over the bytes and keep the one document it answers with, plus the chunks and the
/// enrichment the host stores.
fn extract_with_xberg(path: &str, format: Format, mime_type: &str, bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let runtime = runtime()?;
    // Structured data always takes the linear chunker, as the core decides before it asks xberg;
    // asking xberg's splitter would only be told to cut again.
    let linear = format == Format::Text || chunk::prefers_linear_chunking(mime_type, bytes.len() as u64);
    let input = ExtractInput::from_bytes(bytes.to_vec(), mime_type, Some(path.to_owned()));
    let result = runtime
        .block_on(xberg::extract(input, &config(!linear)))
        .map_err(|error| format!("{path}: {error}"))?;
    let mut results = result.results;
    let mut document = results.pop().ok_or_else(|| match result.errors.into_iter().next() {
        Some(error) => format!("{path}: {}", error.message),
        None => format!("{path}: the extractor returned no document"),
    })?;
    // The file's own text, when it is UTF-8: the core looks a chunk's lines up in the source even
    // when the renderer rewrote the text it stores.
    let source = (format != Format::Text)
        .then(|| String::from_utf8(bytes.to_vec()).ok())
        .flatten();
    let extracted = document.extracted_keywords.take().unwrap_or_default();
    let entities = document.entities.take().unwrap_or_default();
    let summary = document.summary.take();
    let languages = document.detected_language_confidences.take().unwrap_or_default();
    let content_chunks = document.chunks.take().unwrap_or_default();
    let mut answer = ExtractedDocument {
        text: document.content,
        chunks: Vec::new(),
        keywords: extracted.into_iter().map(keyword).collect(),
        entities: entities
            .into_iter()
            .map(|entity| ExtractedEntity {
                text: entity.text,
                category: entity_category(entity.category),
                count: 1,
            })
            .collect(),
        summary: summary.map(|summary| summary.text),
        detected_languages: document.detected_languages.take().unwrap_or_default(),
        languages: languages
            .into_iter()
            .map(|language| ExtractedLanguage {
                language: language.language,
                confidence: language.confidence,
            })
            .collect(),
        pages: u32::try_from(document.counts.pages).unwrap_or(u32::MAX),
        // This build links no OCR tier, so no page of any covered format can come from OCR.
        ocr_pages: 0,
        warnings: warning_lines(&document.processing_warnings),
    };
    answer.chunks = if linear || content_chunks.is_empty() {
        chunk::linear_chunks(&answer.text, source.as_deref())
    } else {
        chunk::xberg_chunks(&answer.text, mime_type, source.as_deref(), &content_chunks)
    };
    if answer.chunks.is_empty() && !answer.text.trim().is_empty() {
        answer.chunks = chunk::linear_chunks(&answer.text, source.as_deref());
    }
    Ok(answer)
}

/// The enrichment a text document carries, computed by xberg over its own bytes as `text/plain`.
/// The text is not chunked again: the host's chunker already runs over it.
fn enriched(path: &str, bytes: &[u8]) -> Result<ExtractedDocument, String> {
    let runtime = runtime()?;
    let input = ExtractInput::from_bytes(bytes.to_vec(), "text/plain", Some(path.to_owned()));
    let result = runtime
        .block_on(xberg::extract(input, &config(false)))
        .map_err(|error| format!("{path}: {error}"))?;
    let mut results = result.results;
    let Some(mut document) = results.pop() else {
        return Err(format!("{path}: the extractor returned no document"));
    };
    Ok(ExtractedDocument {
        text: document.content,
        chunks: Vec::new(),
        keywords: document
            .extracted_keywords
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(keyword)
            .collect(),
        entities: document
            .entities
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(|entity| ExtractedEntity {
                text: entity.text,
                category: entity_category(entity.category),
                count: 1,
            })
            .collect(),
        summary: document.summary.take().map(|summary| summary.text),
        detected_languages: document.detected_languages.take().unwrap_or_default(),
        languages: document
            .detected_language_confidences
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(|language| ExtractedLanguage {
                language: language.language,
                confidence: language.confidence,
            })
            .collect(),
        pages: 0,
        ocr_pages: 0,
        warnings: warning_lines(&document.processing_warnings),
    })
}

/// One xberg keyword as the wire carries it.
fn keyword(keyword: xberg::keywords::Keyword) -> ExtractedKeyword {
    ExtractedKeyword {
        term: keyword.text,
        score: keyword.score,
        algorithm: match keyword.algorithm {
            xberg::KeywordAlgorithm::Yake => "yake".to_string(),
            #[allow(unreachable_patterns)]
            _ => "rake".to_string(),
        },
    }
}

/// An xberg entity category as the core's lowercase string.
fn entity_category(category: xberg::types::entity::EntityCategory) -> String {
    use std::borrow::Cow;

    use xberg::types::entity::EntityCategory::*;
    let category: Cow<'static, str> = match category {
        Person => Cow::Borrowed("person"),
        Organization => Cow::Borrowed("organization"),
        Location => Cow::Borrowed("location"),
        Date => Cow::Borrowed("date"),
        Time => Cow::Borrowed("time"),
        Money => Cow::Borrowed("money"),
        Percent => Cow::Borrowed("percent"),
        Email => Cow::Borrowed("email"),
        Phone => Cow::Borrowed("phone"),
        Url => Cow::Borrowed("url"),
        Custom(name) => Cow::Owned(name),
    };
    category.into_owned()
}

/// The extractor's warnings as `source: message` lines, capped the way the core caps them (at most
/// eight): a document that carried more is described by the first few, and the count is not what the
/// host stores.
fn warning_lines(warnings: &[xberg::types::ProcessingWarning]) -> Vec<String> {
    warnings
        .iter()
        .take(MAX_KEPT_WARNINGS)
        .map(|warning| format!("{}: {}", warning.source, warning.message))
        .collect()
}

/// How many of one document's processing warnings the host keeps.
const MAX_KEPT_WARNINGS: usize = 8;

/// The extraction settings the component asks xberg for.
///
/// The fields that matter are the ones that change the answer: the Markdown output format, no cache
/// (the host's content-addressed blob store is the only cache), OCR off because the tier is not
/// linked, and the host's default chunk size and overlap. Enrichment (keywords, summary, language
/// detection) is on: it is the half the host would otherwise compute after the helper answered.
/// NER stays off because this build links no NER backend, and the host's built-in path would run
/// none either.
fn config(chunking: bool) -> ExtractionConfig {
    ExtractionConfig {
        use_cache: false,
        output_format: OutputFormat::Markdown,
        disable_ocr: true,
        chunking: chunking.then(|| ChunkingConfig {
            max_characters: chunk::MAX_CHARACTERS,
            overlap: chunk::OVERLAP,
            embedding: None,
            preset: None,
            chunker_type: ChunkerType::Markdown,
            table_chunking: TableChunkingMode::RepeatHeader,
            ..Default::default()
        }),
        language_detection: Some(LanguageDetectionConfig {
            enabled: true,
            min_confidence: 0.8,
            detect_multiple: false,
        }),
        keywords: Some(xberg::KeywordConfig {
            language: None,
            ..Default::default()
        }),
        summarization: Some(xberg::SummarizationConfig {
            strategy: xberg::SummaryStrategy::Extractive,
            max_tokens: None,
            llm: None,
        }),
        ..Default::default()
    }
}

/// The blocking runtime xberg's async extractor runs on. Built once: a sidecar keeps it for the
/// life of the process, and a build failure is the same failure on every call.
fn runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("the extraction runtime could not start: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// The `documents` component.
#[derive(Default)]
pub struct DocumentsComponent {
    /// The configuration generation the host last configured this session under; `None` until a
    /// `Configure` arrives, when the host's unconfigured generation (`0`) is what a batch carries.
    configured: Mutex<Option<u64>>,
}

impl DocumentsComponent {
    /// A component with nothing to configure: the corpus arrives with each batch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// One extraction batch: an outcome per file, in request order.
    fn extract_batch(&self, batch: &ExtractBatch, body: &[u8]) -> ExtractBatchResult {
        if let Some(reason) = self.stale_batch(batch) {
            return ExtractBatchResult {
                items: (0..batch.files.len())
                    .map(|_| ExtractOutcome::Failed(reason.clone()))
                    .collect(),
                reads: Vec::new(),
            };
        }
        let items = batch.files.iter().map(|file| outcome(file, body)).collect();
        ExtractBatchResult {
            items,
            // Every file travels in the body; the helper reads nothing outside its batch.
            reads: Vec::new(),
        }
    }

    /// Why this batch was built under another configuration generation, or `None` when it agrees.
    ///
    /// A batch names the generation its host built it under so a re-`Configure` between pipelined
    /// calls cannot be missed (`ExtractBatch::config_id`): extracting under a configuration the host
    /// has already replaced would answer text every caller has stopped expecting.
    fn stale_batch(&self, batch: &ExtractBatch) -> Option<String> {
        let expected = self
            .configured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or(0);
        (batch.config_id != expected).then(|| {
            format!(
                "the batch was built under configuration generation {} but this session is configured for \
                 generation {expected}",
                batch.config_id
            )
        })
    }
}

/// One file's outcome: its text, a decline for a format it does not cover, or the reason it failed.
fn outcome(file: &BatchFile, body: &[u8]) -> ExtractOutcome {
    let Some(range) = file.body_range(body.len()) else {
        return ExtractOutcome::Failed(format!(
            "{}: the file's range {}..{} does not lie inside the {} byte body",
            file.path,
            file.start,
            file.start.saturating_add(file.len),
            body.len()
        ));
    };
    let bytes = &body[range];
    // The digest is the host's statement about the bytes it sent. A mismatch is a host bug, and a
    // document extracted from the wrong bytes would be worse than a degraded one.
    let digest = blake3::hash(bytes).to_hex();
    if !file.digest.is_empty() && file.digest != digest.as_str() {
        return ExtractOutcome::Failed(format!(
            "{}: the body digest {} does not match the request's {}",
            file.path, digest, file.digest
        ));
    }
    if Format::of(&file.path).is_none() {
        return ExtractOutcome::Declined(format!("{}: this component does not cover it", file.path));
    }
    // `language` carries the MIME type on a document batch (see `ExtractBatch`).
    match extract(&file.path, &file.language, bytes) {
        Ok(extracted) => ExtractOutcome::Extracted(extracted),
        Err(reason) => ExtractOutcome::Failed(reason),
    }
}

impl BasemindComponent for DocumentsComponent {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        let describe = Describe {
            component: COMPONENT.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            // Alef's manifest does not carry a content hash; the host compares this with its
            // companion index (ADR-0063), which the release pipeline fills in.
            input_hash: String::new(),
            protocol: PROTOCOL_VERSION,
            capabilities: vec![Capability {
                capability: "extract".to_string(),
                // Not language-scoped: the capability covers named document formats, and a host
                // routes to it by the file the document tier admitted.
                languages: Vec::new(),
                engine: ENGINE.to_string(),
                engine_version: ENGINE_VERSION.to_string(),
            }],
        };
        encode_describe(&describe).map_err(|error| ComponentCallError::new(error.to_string()))
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        let request = decode_request(header).map_err(|error| ComponentCallError::new(error.to_string()))?;
        let response = match request {
            // A documents helper has no corpus to replace, but it does record the configuration
            // generation: an `Extract` batch built under another generation is refused (see
            // [`DocumentsComponent::stale_batch`]).
            Request::Configure(configure) => {
                *self
                    .configured
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(configure.config_id);
                Response::Configured
            }
            // The shared conformance suite sends `Index`, and an empty corpus is what this component
            // already has.
            Request::Index(_) => Response::Indexed,
            Request::Extract(batch) => Response::Extracted(self.extract_batch(&batch, body)),
            Request::Resolve(_) | Request::ResolveModule(_) => {
                return Err(ComponentCallError::new(
                    "documents answers document text, not import resolution",
                ));
            }
            Request::Embed(_) => {
                return Err(ComponentCallError::new(
                    "documents answers document text, not embedding batches",
                ));
            }
            Request::Shutdown => Response::ShuttingDown,
        };
        encode_response(&response).map_err(|error| ComponentCallError::new(error.to_string()))
    }
}

/// Serve this process's stdin and stdout until alef closes the connection.
///
/// # Errors
///
/// The sidecar error when the manifest beside the executable is missing, a frame is malformed, or
/// the host closes the stream. `main` prints it and exits nonzero.
pub fn serve() -> Result<(), basemind_component_protocol::producer::ServeError> {
    basemind_component_protocol::producer::serve_stdio(&DocumentsComponent::new())
}
