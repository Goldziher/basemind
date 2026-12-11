//! The document-extraction seam: one interface the core's built-in extractor and a component helper
//! both implement.
//!
//! The document tier turns a non-source file into text and chunks it (`crate::extract::doc`). That
//! extraction is the heavy half of the tier: xberg's parsers, and every format they claim. [`DocumentExtractor`]
//! is that half as a value, so the document pass can ask an out-of-process helper first without
//! knowing which it has (ADR-0063, #855).
//!
//! The interface is deliberately narrow: the helper answers text, never chunks or vectors. The core
//! chunks what it receives with its own chunker, which is what keeps a component's text usable
//! without a second copy of the chunking rules on the other side of the pipe. A file the helper does
//! not cover is `Declined`, and a file it tried and failed to extract is `Failed` with the reason;
//! the pass falls back to the built-in extractor either way and records the failure against that one
//! document.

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

/// The text a helper extracted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentText {
    /// The document's text, as the helper's engine rendered it.
    pub text: String,
    /// Pages the document has, 0 for a format with none.
    pub pages: u32,
    /// Pages whose text came from OCR, 0 when none did.
    pub ocr_pages: u32,
    /// Why the document was extracted only in part.
    pub warnings: Vec<String>,
}

/// What became of one document in a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentOutcome {
    /// The helper extracted the document.
    Extracted(DocumentText),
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
