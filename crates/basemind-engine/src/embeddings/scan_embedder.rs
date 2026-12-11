//! The scan's [`Embedder`](crate::scan_retrieval::Embedder): what the code-chunk scan embeds with.
//!
//! Split out of `embeddings.rs` at the module-size cap. It is the join between the scan's
//! `EmbedderSpec` and a [`SharedEmbedder`], including the `semantic` component's seam (ADR-0063,
//! #857): a batch is asked of the installed helper first, and a failed batch is embedded in
//! process.

use super::{SharedEmbedder, known_preset_dimension, model_key};

/// The scan's [`Embedder`](crate::scan_retrieval::Embedder). `dim` reads the preset table;
/// `embed_batch` loads a [`SharedEmbedder`] and embeds through it.
pub struct ScanEmbedder {
    /// The `semantic` component's embedder, when the store the scan runs for resolved one: every
    /// batch is asked of it first (ADR-0063, #857).
    component: Option<std::sync::Arc<dyn crate::embed_seam::Embedder>>,
}

impl ScanEmbedder {
    /// The in-process scan embedder, with no component behind it.
    #[must_use]
    pub fn new() -> Self {
        Self { component: None }
    }

    /// The scan embedder that asks `component` first and embeds a failed batch in process.
    #[must_use]
    pub fn with_component(component: Option<std::sync::Arc<dyn crate::embed_seam::Embedder>>) -> Self {
        Self { component }
    }
}

impl Default for ScanEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::scan_retrieval::Embedder for ScanEmbedder {
    fn dim(
        &self,
        spec: &crate::scan_retrieval::EmbedderSpec<'_>,
    ) -> Result<u16, crate::scan_retrieval::RetrievalError> {
        known_preset_dimension(spec.preset)
    }

    fn model_id(&self, spec: &crate::scan_retrieval::EmbedderSpec<'_>) -> String {
        model_key(spec.preset).into_owned()
    }

    fn embed_batch(
        &self,
        spec: &crate::scan_retrieval::EmbedderSpec<'_>,
        texts: &[&str],
    ) -> Result<Vec<Vec<f32>>, crate::scan_retrieval::RetrievalError> {
        SharedEmbedder::load_with_provider(spec.preset, spec.max_threads, spec.batch_size, spec.provider)?
            .with_batch_tokens(spec.batch_tokens)
            .with_component(self.component.clone())
            .embed_batch(texts)
    }

    fn embed_query(
        &self,
        spec: &crate::scan_retrieval::EmbedderSpec<'_>,
        query: &str,
    ) -> Result<Vec<f32>, crate::scan_retrieval::RetrievalError> {
        SharedEmbedder::load_with_provider(spec.preset, spec.max_threads, spec.batch_size, spec.provider)?
            .with_batch_tokens(spec.batch_tokens)
            .with_component(self.component.clone())
            .embed_query(query)
    }
}
