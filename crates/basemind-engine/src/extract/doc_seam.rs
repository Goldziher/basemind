//! The document-extraction seam: one interface the core's built-in extractor and a component helper
//! both implement.
//!
//! The document tier turns a non-source file into text and chunks it (`crate::extract::doc`). That
//! extraction is the heavy half of the tier: xberg's parsers, and every format they claim. [`DocumentExtractor`]
//! is that half as a value, so the document pass can ask an out-of-process helper first without
//! knowing which it has (ADR-0063, #855).
//!
//! The interface carries what the core stores: the text, the chunks and the enrichment (protocol 5,
//! ADR-0064). The helper cuts the text because the core it answers may not link a chunker or an
//! extraction engine at all; the chunks are compared byte for byte with the built-in path's by
//! `doc_component_parity_tests.rs`. A file the helper does not cover is `Declined`, and a file it
//! tried and failed to extract is `Failed` with the reason; the pass falls back to the built-in
//! extractor either way and records the failure against that one document.

use std::path::Path;
use std::sync::{Arc, OnceLock};

/// One file the document pass asks a helper to extract.
#[derive(Debug, Clone, Copy)]
pub struct DocumentInput<'a> {
    /// Repository-relative path with forward slashes.
    pub path: &'a str,
    /// The MIME type the host's detector reported.
    pub mime_type: &'a str,
    /// The file's bytes, which travel in the request body.
    pub bytes: &'a [u8],
}

/// One chunk a helper cut, in the multi-lingual shape the blob stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentChunk {
    /// The chunk's text, as stored and searched.
    pub text: String,
    /// The extracting engine's classification of the chunk, when it has one.
    pub source: Option<String>,
    /// UTF-8 byte offset where the chunk starts.
    pub byte_start: u32,
    /// UTF-8 byte offset where the chunk ends.
    pub byte_end: u32,
    /// First source line the chunk covers, 1-based.
    pub line_start: Option<u32>,
    /// Last source line the chunk covers, 1-based.
    pub line_end: Option<u32>,
    /// Heading trail the chunk sits under, outermost first.
    pub section: Vec<String>,
    /// First page the chunk covers, 1-based; paged formats only (PDF, Office).
    pub page_start: Option<u32>,
    /// Last page the chunk covers, 1-based.
    pub page_end: Option<u32>,
}

/// One keyword a helper's enrichment pass found.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentKeyword {
    /// The keyword span.
    pub term: String,
    /// The backend's score.
    pub score: f32,
    /// `yake` or `rake`.
    pub algorithm: String,
}

/// One named entity a helper's enrichment pass found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentEntity {
    /// The mention, exactly as it appeared.
    pub text: String,
    /// Lowercase category name.
    pub category: String,
    /// How many times the mention occurs.
    pub count: u32,
}

/// One language a helper detected.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentLanguage {
    /// ISO 639-3 language code.
    pub language: String,
    /// Detector confidence in `[0.0, 1.0]`.
    pub confidence: f64,
}

/// A document as a helper extracted it: the text, its chunks and the enrichment the blob stores.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExtractedDocument {
    /// The document's text, as the helper's engine rendered it.
    pub text: String,
    /// The chunks the text was cut into, in order.
    pub chunks: Vec<DocumentChunk>,
    /// Keywords the helper's enrichment pass found.
    pub keywords: Vec<DocumentKeyword>,
    /// Entities the helper's enrichment pass found.
    pub entities: Vec<DocumentEntity>,
    /// The document's summary, when the helper produced one.
    pub summary: Option<String>,
    /// ISO 639-3 language codes detected in the document.
    pub detected_languages: Vec<String>,
    /// Language confidences the detector reported.
    pub languages: Vec<DocumentLanguage>,
    /// Pages the document has, 0 for a format with none.
    pub pages: u32,
    /// Pages whose text came from OCR, 0 when none did.
    pub ocr_pages: u32,
    /// Why the document was extracted only in part.
    pub warnings: Vec<String>,
}

/// What became of one document in a batch.
#[derive(Debug, Clone, PartialEq)]
pub enum DocumentOutcome {
    /// The helper extracted the document.
    Extracted(ExtractedDocument),
    /// The helper does not cover this document; the pass runs the built-in extractor.
    Declined(String),
    /// The helper tried and failed; the pass degrades this document and falls back.
    Failed(String),
}

/// A document-extraction engine the document pass can ask before the one compiled into the core.
///
/// Implementations are synchronous and answer one outcome per file, in request order. A
/// component-wide failure (no install, a budget spent, a dead child) is a [`DocumentOutcome::Failed`]
/// for every file rather than an error, so the pass never loses a document to a broken helper.
pub trait DocumentExtractor: Send + Sync {
    /// Extract `files`, one outcome each, in order.
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome>;

    /// One pass begins over this extractor: forget what the previous pass recorded about the
    /// component it asks. A store outlives a pass under the watcher and the daemon, so a verify that
    /// failed before the component was installed must be attempted again instead of reported for the
    /// rest of the store's life.
    fn begin_pass(&self) {}

    /// The `<component>@<version>` engine tag of the helper answering, when a component backs this
    /// extractor. The document digest carries it, so installing or updating the helper re-extracts
    /// the documents it covers (#855, ADR-0063).
    fn engine_tag(&self) -> Option<String> {
        None
    }
}

/// A host's factory for the document extractor an installed component backs, keyed by the workspace
/// root (the repository whose `[components]` decides it).
pub type ExtractorFactory = dyn Fn(&Path) -> Option<Arc<dyn DocumentExtractor>> + Send + Sync;

static HOST: OnceLock<Arc<ExtractorFactory>> = OnceLock::new();

/// Install the process-global component host. Called once by the binary; later calls are ignored,
/// and a library embedder that installs none gets the extractor compiled into the core.
pub fn install_host(factory: Arc<ExtractorFactory>) {
    let _ = HOST.set(factory);
}

/// The document extractor `root`'s installed component backs, when a host was installed and answers.
#[must_use]
pub fn host_extractor(root: &Path) -> Option<Arc<dyn DocumentExtractor>> {
    HOST.get()?.as_ref()(root)
}
