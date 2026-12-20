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
use xberg::core::config::{LanguageDetectionConfig, OcrMode, OutputFormat};

pub mod chunk;

/// The component id alef's manifest and the host's index both name.
pub const COMPONENT: &str = "documents";

/// The engine id the host expects this text from.
pub const ENGINE: &str = "xberg";

/// The xberg release the component links, for the capability row. Informational: the host routes by
/// the component id, and alef's lock is what pins the build.
pub const ENGINE_VERSION: &str = "1.6.0";

/// The document the component extracts, by extension. Markdown, plain text and notebooks have a
/// path of their own; every other document (Office, spreadsheets, email, HTML, XML, MDX) is handed
/// to xberg with the MIME type the host's detector reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Markdown, rendered to Markdown.
    Markdown,
    /// Plain text, taken as written.
    Text,
    /// A Jupyter notebook, rendered to Markdown from its cells.
    Notebook,
    /// A document xberg claims by the host's MIME type.
    Document,
}

impl Format {
    /// The format of `path`: the three the component renders itself, else [`Self::Document`].
    #[must_use]
    pub fn of(path: &str) -> Self {
        let extension = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        match extension.as_str() {
            "md" | "markdown" | "mdown" | "mkd" => Self::Markdown,
            "txt" | "text" | "log" => Self::Text,
            "ipynb" => Self::Notebook,
            _ => Self::Document,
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
            Self::Document => hint,
        }
    }
}

/// The core's coarse MIME group (`docs_mime::mime_group`), which decides whether a document is
/// paged and whether its own text is the chunking source. Kept in step with it: a side that reads a
/// source the other does not stores different spans for the same file.
fn group(mime: &str) -> &'static str {
    let mime = mime.to_ascii_lowercase();
    let mime = mime.split(';').next().unwrap_or_default().trim();
    if mime == "application/pdf" {
        "pdf"
    } else if mime.contains("markdown") || mime == "text/mdx" || mime == "text/x-rst" || mime.contains("rst") {
        "markdown"
    } else if mime == "text/html" || mime == "application/xhtml+xml" {
        "html"
    } else if mime == "message/rfc822" || mime.contains("outlook") || mime == "application/mbox" {
        "email"
    } else if mime.contains("ipynb") {
        "notebook"
    } else if mime.contains("officedocument")
        || mime.contains("opendocument")
        || mime.contains("msword")
        || mime.contains("ms-excel")
        || mime.contains("ms-powerpoint")
        || mime == "application/rtf"
        || mime == "text/rtf"
    {
        "office"
    } else if mime.starts_with("text/") {
        "text"
    } else {
        "other"
    }
}

/// Whether the core keeps page ranges for `mime`: its group is `pdf` or `office`.
fn paged(mime: &str) -> bool {
    matches!(group(mime), "pdf" | "office")
}

/// The file's own text, when the core reads it as the chunking source: Markdown and text only, up
/// to the core's own size cap.
fn text_source(mime: &str, bytes: &[u8]) -> Option<String> {
    if !matches!(group(mime), "markdown" | "text") || bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}

/// Whether this build's xberg features cover a document the host classified as `mime`.
///
/// The host sends every document the document tier admitted, so a format this build does not link
/// is declined per file and the core's own extractor answers it: HEIC without the `heic` feature,
/// and anything else outside the formats this build links. PDF is covered: `xberg/pdf` is the
/// native Rust engine, not the optional pdfium renderer. An image is covered when the `ocr`
/// feature is on; without it xberg would return metadata and no text. HEIC and HEIF need the
/// `heic` feature too, which decodes them with the pure-Rust `heifer` decoder.
#[must_use]
pub fn covers(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let heif = matches!(mime.as_str(), "image/heic" | "image/heif");
    mime.starts_with("text/")
        || mime == "application/pdf"
        // An image is a document only when OCR is compiled in: without it xberg returns metadata
        // and no text, so the core's extractor (which may have the tier) should answer instead.
        || (cfg!(feature = "ocr")
            && mime.starts_with("image/")
            && mime != "image/svg+xml"
            && (!heif || cfg!(feature = "heic")))
        || mime == "message/rfc822"
        || mime.contains("officedocument")
        || mime.contains("opendocument")
        || mime.ends_with("+xml")
        || matches!(
            mime.as_str(),
            "application/xml"
                | "application/rtf"
                | "application/msword"
                | "application/vnd.ms-excel"
                | "application/vnd.ms-powerpoint"
                | "application/x-ipynb+json"
        )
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
    extract_with(path, mime_type, bytes, &Policy::default())
}

/// [`extract`] under the settings the host configured.
fn extract_with(path: &str, mime_type: &str, bytes: &[u8], policy: &Policy) -> Result<ExtractedDocument, String> {
    let format = Format::of(path);
    // A text file is its own extraction: the core reads the file rather than trusting a renderer,
    // and taking the bytes here is the same answer without a parser in the way. The enrichment
    // still runs over that text, as the core's post-processors do.
    if format == Format::Text
        && let Ok(text) = std::str::from_utf8(bytes)
        && !text.trim().is_empty()
    {
        let mut document = enriched(path, text.as_bytes(), policy)?;
        document.text = text.to_owned();
        document.chunks = chunk::text_chunks(text);
        return Ok(document);
    }
    let mut answer = extract_with_xberg(path, format, format.mime(mime_type), bytes, policy)?;
    if policy.max_chunks > 0 && answer.chunks.len() > policy.max_chunks {
        answer.chunks.truncate(policy.max_chunks);
    }
    if answer.keywords.len() > policy.max_keywords {
        answer.keywords.truncate(policy.max_keywords);
    }
    Ok(answer)
}

/// Run xberg over the bytes and keep the one document it answers with, plus the chunks and the
/// enrichment the host stores.
fn extract_with_xberg(
    path: &str,
    format: Format,
    mime_type: &str,
    bytes: &[u8],
    policy: &Policy,
) -> Result<ExtractedDocument, String> {
    let runtime = runtime()?;
    // Structured data always takes the linear chunker, as the core decides before it asks xberg;
    // asking xberg's splitter would only be told to cut again.
    let linear = format == Format::Text || chunk::prefers_linear_chunking(mime_type, bytes.len() as u64);
    let input = ExtractInput::from_bytes(bytes.to_vec(), mime_type, Some(path.to_owned()));
    let result = runtime
        .block_on(xberg::extract(input, &config(!linear, policy)))
        .map_err(|error| format!("{path}: {error}"))?;
    let mut results = result.results;
    let mut document = results.pop().ok_or_else(|| match result.errors.into_iter().next() {
        Some(error) => format!("{path}: {}", error.message),
        None => format!("{path}: the extractor returned no document"),
    })?;
    // The file's own text, when the core reads it as the chunking source: the lines a chunk covers
    // are looked up there even when the renderer rewrote the text it stores.
    let source = text_source(mime_type, bytes);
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
        chunk::xberg_chunks(
            &answer.text,
            mime_type,
            source.as_deref(),
            &content_chunks,
            paged(mime_type),
        )
    };
    if answer.chunks.is_empty() && !answer.text.trim().is_empty() {
        answer.chunks = chunk::linear_chunks(&answer.text, source.as_deref());
    }
    Ok(answer)
}

/// The operator's Tesseract data, when `BASEMIND_TESSDATA_DIR` names a directory: OCR reads it and
/// downloads nothing, the same contract the core's own tier honours.
fn ocr_config() -> Option<xberg::core::config::OcrConfig> {
    let dir = std::env::var_os("BASEMIND_TESSDATA_DIR").filter(|value| !value.is_empty())?;
    Some(xberg::core::config::OcrConfig {
        tessdata_path: Some(std::path::PathBuf::from(dir)),
        ..Default::default()
    })
}

/// The enrichment a text document carries, computed by xberg over its own bytes as `text/plain`.
/// The text is not chunked again: the host's chunker already runs over it.
fn enriched(path: &str, bytes: &[u8], policy: &Policy) -> Result<ExtractedDocument, String> {
    let runtime = runtime()?;
    let input = ExtractInput::from_bytes(bytes.to_vec(), "text/plain", Some(path.to_owned()));
    let result = runtime
        .block_on(xberg::extract(input, &config(false, policy)))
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

/// The document settings the host's `Configure` carries, as far as this helper honours them.
///
/// The host is the authority: it sends what the repository configured, and the core drops any
/// enrichment the config disabled even if an unconfigured helper produced it. Honouring the
/// switches here keeps the helper from computing what nobody will store.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    /// `[documents] keywords.enabled`.
    pub keywords: bool,
    /// `[documents] keywords.max_keywords`.
    pub max_keywords: usize,
    /// `[documents] summarization.enabled`.
    pub summary: bool,
    /// `[documents] max_chunks_per_document`; `0` keeps every chunk.
    pub max_chunks: usize,
}

impl Default for Policy {
    /// What an unconfigured session does: enrich, and keep every chunk.
    fn default() -> Self {
        Self {
            keywords: true,
            max_keywords: 10,
            summary: true,
            max_chunks: 0,
        }
    }
}

/// The subset of `basemind.toml` a documents helper reads from `Configure.toml`.
#[derive(Debug, serde::Deserialize)]
struct ConfiguredDocuments {
    #[serde(default)]
    documents: ConfiguredDocumentSettings,
}

#[derive(Debug, Default, serde::Deserialize)]
struct ConfiguredDocumentSettings {
    #[serde(default)]
    keywords: ConfiguredKeywords,
    #[serde(default)]
    summarization: ConfiguredSummary,
    #[serde(default)]
    max_chunks_per_document: Option<usize>,
}

#[derive(Debug, serde::Deserialize)]
struct ConfiguredKeywords {
    #[serde(default = "enabled_default")]
    enabled: bool,
    #[serde(default = "max_keywords_default")]
    max_keywords: usize,
}

impl Default for ConfiguredKeywords {
    fn default() -> Self {
        Self {
            enabled: enabled_default(),
            max_keywords: max_keywords_default(),
        }
    }
}

#[derive(Debug, serde::Deserialize)]
struct ConfiguredSummary {
    #[serde(default = "enabled_default")]
    enabled: bool,
}

impl Default for ConfiguredSummary {
    fn default() -> Self {
        Self {
            enabled: enabled_default(),
        }
    }
}

fn enabled_default() -> bool {
    true
}

fn max_keywords_default() -> usize {
    10
}

impl Policy {
    /// The policy a host's `Configure.toml` names, or the default when it cannot be read.
    ///
    /// A TOML document this build cannot parse leaves the defaults in place and is logged: the host
    /// validates its own configuration, so an unreadable one is a version skew, and refusing every
    /// document would be worse than enriching more than the host will store.
    fn from_toml(toml: &str) -> Self {
        match toml::from_str::<ConfiguredDocuments>(toml) {
            Ok(configured) => Self {
                keywords: configured.documents.keywords.enabled,
                max_keywords: configured.documents.keywords.max_keywords.max(1),
                summary: configured.documents.summarization.enabled,
                max_chunks: configured.documents.max_chunks_per_document.unwrap_or(0),
            },
            Err(error) => {
                eprintln!("basemind-component-documents: Configure.toml did not parse ({error}); using defaults");
                Self::default()
            }
        }
    }
}

/// The extraction settings the component asks xberg for.
///
/// The fields that matter are the ones that change the answer: the Markdown output format, no cache
/// (the host's content-addressed blob store is the only cache), OCR off because the tier is not
/// linked, and the host's default chunk size and overlap. Enrichment (keywords, summary, language
/// detection) is on: it is the half the host would otherwise compute after the helper answered.
/// NER stays off because this build links no NER backend, and the host's built-in path would run
/// none either.
fn config(chunking: bool, policy: &Policy) -> ExtractionConfig {
    ExtractionConfig {
        use_cache: false,
        output_format: OutputFormat::Markdown,
        // OCR is the `ocr` feature; without it the mode keeps xberg from trying, exactly as a
        // core built without `documents-ocr` does.
        ocr_mode: if cfg!(feature = "ocr") {
            OcrMode::Auto
        } else {
            OcrMode::Disabled
        },
        ocr: ocr_config(),
        chunking: chunking.then(|| ChunkingConfig {
            max_size: chunk::MAX_CHARACTERS,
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
        keywords: policy.keywords.then(|| xberg::KeywordConfig {
            language: None,
            max_keywords: policy.max_keywords,
            ..Default::default()
        }),
        summarization: policy.summary.then(|| xberg::SummarizationConfig {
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
    /// What the host's `Configure` asked for, as far as this helper honours it.
    policy: Mutex<Policy>,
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
        let policy = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let items = batch.files.iter().map(|file| outcome(file, body, &policy)).collect();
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
fn outcome(file: &BatchFile, body: &[u8], policy: &Policy) -> ExtractOutcome {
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
    if !covers(&file.language) {
        return ExtractOutcome::Declined(format!("{}: this component does not cover it", file.path));
    }
    // `language` carries the MIME type on a document batch (see `ExtractBatch`).
    match extract_with(&file.path, &file.language, bytes, policy) {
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
                *self.policy.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Policy::from_toml(&configure.toml);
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
            Request::Rerank(_) => {
                return Err(ComponentCallError::new(
                    "documents answers document text, not rerank batches",
                ));
            }
            Request::Ner(_) | Request::Tokenize(_) => {
                return Err(ComponentCallError::new(
                    "documents answers document text, not NER or token counting",
                ));
            }
            Request::VectorUpsert(_)
            | Request::VectorSearch(_)
            | Request::VectorDelete(_)
            | Request::VectorStats(_)
            | Request::VectorPresent(_)
            | Request::VectorStamps(_)
            | Request::VectorClear(_)
            | Request::VectorLexical(_) => {
                return Err(ComponentCallError::new(
                    "documents answers document text, not vector-store operations",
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

#[cfg(test)]
mod policy_tests {
    use super::*;
    use basemind_component_protocol::{BatchFile, ExtractBatch, Request, Response, decode_response, encode_request};

    fn configure(component: &DocumentsComponent, toml: &str) -> u64 {
        let request = Request::Configure(basemind_component_protocol::Configure {
            config_id: 7,
            fingerprint: "test".to_owned(),
            toml: toml.to_owned(),
        });
        let header = encode_request(&request).expect("encode");
        let answer = BasemindComponent::call(component, &header, &[]).expect("configure");
        assert_eq!(decode_response(&answer).expect("decode"), Response::Configured);
        7
    }

    fn extract_guide(component: &DocumentsComponent, config_id: u64) -> ExtractedDocument {
        let bytes =
            std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/guide.md")).expect("read the fixture");
        let request = Request::Extract(ExtractBatch {
            config_id,
            engine: "xberg".to_owned(),
            files: vec![BatchFile {
                path: "guide.md".to_owned(),
                language: "text/markdown".to_owned(),
                digest: blake3::hash(&bytes).to_hex().to_string(),
                start: 0,
                len: u32::try_from(bytes.len()).expect("fixture length"),
            }],
        });
        let header = encode_request(&request).expect("encode");
        let answer = BasemindComponent::call(component, &header, &bytes).expect("extract");
        match decode_response(&answer).expect("decode") {
            Response::Extracted(result) => match result.items.into_iter().next().expect("one outcome") {
                ExtractOutcome::Extracted(document) => document,
                other => panic!("expected an extracted document, got {other:?}"),
            },
            other => panic!("expected an extraction answer, got {other:?}"),
        }
    }

    #[test]
    fn the_policy_reads_the_settings_the_host_sends() {
        let policy = Policy::from_toml(
            "[documents]\nmax_chunks_per_document = 2\n\n[documents.keywords]\nenabled = false\nmax_keywords = 3\n\n\
             [documents.summarization]\nenabled = false\n",
        );
        assert!(!policy.keywords);
        assert_eq!(policy.max_keywords, 3);
        assert!(!policy.summary);
        assert_eq!(policy.max_chunks, 2);
    }

    #[test]
    fn a_configuration_with_enrichment_off_answers_without_it() {
        let component = DocumentsComponent::new();
        let config_id = configure(
            &component,
            "[documents]\n\n[documents.keywords]\nenabled = false\n\n[documents.summarization]\nenabled = false\n",
        );
        let document = extract_guide(&component, config_id);
        assert!(document.keywords.is_empty(), "{:?}", document.keywords);
        assert_eq!(document.summary, None);
        assert!(!document.chunks.is_empty(), "the text is still chunked");
    }

    #[test]
    fn a_chunk_cap_truncates_the_answer() {
        let component = DocumentsComponent::new();
        let config_id = configure(&component, "[documents]\nmax_chunks_per_document = 1\n");
        let document = extract_guide(&component, config_id);
        assert_eq!(document.chunks.len(), 1);
    }
}
