//! The named-entity recognition seam: one interface the core's in-process NER tier and a
//! `semantic` component both implement (#854).
//!
//! Document extraction stores named entities beside the text (`DocEntity`). That computation is an
//! ONNX model, so a build without the `documents-ner` tier can ask a helper instead of linking the
//! backend. The seam carries plain strings and byte offsets only: no signature here names an xberg
//! type, so this module compiles in every build.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use crate::config::NerConfig;

/// One entity the extractor found, with its span in the text it was asked about.
#[derive(Debug, Clone, PartialEq)]
pub struct NerEntity {
    /// The mention exactly as it appeared in the text.
    pub text: String,
    /// Lowercase category name (`person`, `organization`, …), or a custom label.
    pub category: String,
    /// UTF-8 byte offset where the mention starts.
    pub start: u32,
    /// UTF-8 byte offset where the mention ends (exclusive).
    pub end: u32,
    /// Backend confidence in `[0.0, 1.0]`, when the backend reports one.
    pub confidence: Option<f32>,
}

/// A named-entity recognition engine a document pass can ask before the tier compiled into the core.
///
/// Implementations are synchronous and answer all entities of one text. A failure leaves the
/// document's built-in entities in place, if any, and is never fatal to the scan.
pub trait NerExtractor: Send + Sync {
    /// Extract the entities of `text` under `config`'s ONNX settings.
    ///
    /// # Errors
    ///
    /// Why recognition could not run: a component that is unavailable, a model that could not be
    /// loaded, or an answer of the wrong shape. The message is what the caller logs before keeping
    /// the built-in result.
    fn extract_entities(&self, text: &str, config: &NerConfig) -> Result<Vec<NerEntity>, String>;
}

/// A host's factory for the NER extractor an installed component backs, keyed by the workspace
/// root (the repository whose `[components]` decides it).
pub type NerExtractorFactory = dyn Fn(&Path) -> Option<Arc<dyn NerExtractor>> + Send + Sync;

static HOST: OnceLock<Arc<NerExtractorFactory>> = OnceLock::new();

/// Install the process-global NER host. Called once by the binary; later calls are ignored, and a
/// library embedder that installs none keeps the tier compiled into the core.
pub fn install_host(factory: Arc<NerExtractorFactory>) {
    let _ = HOST.set(factory);
}

/// The NER extractor `root`'s installed component backs, when a host was installed and answers.
#[must_use]
pub fn host_ner(root: &Path) -> Option<Arc<dyn NerExtractor>> {
    HOST.get()?.as_ref()(root)
}
