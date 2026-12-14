//! The workspace's embedding engine as one handle: the model compiled into the core, or the one a
//! `semantic` component provides.
//!
//! A build with `intelligence` embeds in process; a build without it (ADR-0064's gate flip) has no
//! ONNX Runtime, so the component is the only engine there is. Every caller reads the same five
//! answers — the model's name, its dimension, and a passage, a query or a batch of vectors — and
//! never learns which side ran the model.

use std::sync::Arc;

use crate::embed_seam::Embedder;
use crate::scan_retrieval::RetrievalError;

/// The embedding engine a workspace embeds through.
pub enum WorkspaceEmbedder {
    /// The engine compiled into the core (xberg's ONNX presets and the static tier).
    #[cfg(feature = "intelligence")]
    InCore(Arc<crate::embeddings::SharedEmbedder>),
    /// The `semantic` component's engine, reached through the [`Embedder`] seam.
    Component(ComponentEmbedder),
}

impl WorkspaceEmbedder {
    /// The preset name (e.g. `"balanced"`), the same on both sides.
    pub(crate) fn model(&self) -> &str {
        match self {
            #[cfg(feature = "intelligence")]
            Self::InCore(embedder) => embedder.model(),
            Self::Component(embedder) => &embedder.preset,
        }
    }

    /// The length of every vector this engine answers.
    pub(crate) fn dim(&self) -> u16 {
        match self {
            #[cfg(feature = "intelligence")]
            Self::InCore(embedder) => embedder.dim(),
            Self::Component(embedder) => embedder.dim,
        }
    }

    /// Embed a passage: no query prefix.
    ///
    /// # Errors
    ///
    /// An empty text is refused; a model that will not load or run is the call's failure.
    #[cfg_attr(
        not(any(feature = "memory", feature = "code-search")),
        allow(dead_code, reason = "the memory and code-search lanes embed passages")
    )]
    pub(crate) fn embed(&self, text: &str) -> Result<Vec<f32>, RetrievalError> {
        if text.is_empty() {
            return Err(RetrievalError::InvalidInput("the text to embed is empty".into()));
        }
        match self {
            #[cfg(feature = "intelligence")]
            Self::InCore(embedder) => embedder.embed(text),
            Self::Component(embedder) => embedder.one(text),
        }
    }

    /// Embed a search query, with the preset's query prefix.
    ///
    /// # Errors
    ///
    /// As [`Self::embed`].
    pub(crate) fn embed_query(&self, query: &str) -> Result<Vec<f32>, RetrievalError> {
        if query.is_empty() {
            return Err(RetrievalError::InvalidInput("the text to embed is empty".into()));
        }
        match self {
            #[cfg(feature = "intelligence")]
            Self::InCore(embedder) => embedder.embed_query(query),
            Self::Component(embedder) => {
                let prefix = embedder.query_prefix();
                embedder.one(&crate::embed_presets::with_query_prefix(prefix.as_deref(), query))
            }
        }
    }

    /// Embed a batch of passages in one call.
    ///
    /// # Errors
    ///
    /// An empty text in the batch is refused, as an empty batch is not: it answers no vectors.
    #[cfg_attr(
        not(feature = "memory"),
        allow(dead_code, reason = "the memory lane is its only caller")
    )]
    pub(crate) fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(position) = texts.iter().position(|text| text.is_empty()) {
            return Err(RetrievalError::InvalidInput(format!(
                "text {} of the batch is empty; every text must hold something",
                position + 1
            )));
        }
        match self {
            #[cfg(feature = "intelligence")]
            Self::InCore(embedder) => embedder.embed_batch(texts),
            Self::Component(embedder) => embedder.batch(texts),
        }
    }
}

/// A `semantic` component's embedder, plus the preset it is asked to run and the table's dimension.
pub struct ComponentEmbedder {
    component: Arc<dyn Embedder>,
    preset: String,
    dim: u16,
}

impl ComponentEmbedder {
    /// The component behind `preset`'s model. The dimension comes from the preset table, so no model
    /// is loaded to learn it.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::ModelUnavailable`] when the preset is unknown or its dimension does not fit.
    #[cfg_attr(
        feature = "intelligence",
        allow(
            dead_code,
            reason = "an in-process build embeds in the core; the component variant is built without it, and by the tests"
        )
    )]
    pub(crate) fn new(component: Arc<dyn Embedder>, preset: &str) -> Result<Self, RetrievalError> {
        Ok(Self {
            component,
            preset: preset.to_string(),
            dim: crate::embed_presets::known_preset_dimension(preset)?,
        })
    }

    fn query_prefix(&self) -> Option<String> {
        crate::embed_presets::query_prefix(&self.preset)
    }

    fn one(&self, text: &str) -> Result<Vec<f32>, RetrievalError> {
        self.batch(&[text])?
            .pop()
            .ok_or_else(|| embed_failed("the semantic component returned no vector"))
    }

    fn batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        let vectors = self.component.embed_batch(&self.preset, texts).map_err(embed_failed)?;
        if vectors.len() != texts.len() {
            return Err(embed_failed(format!(
                "the semantic component answered {} vectors for {} texts",
                vectors.len(),
                texts.len()
            )));
        }
        if let Some(vector) = vectors.iter().find(|vector| vector.len() != usize::from(self.dim)) {
            return Err(embed_failed(format!(
                "the semantic component answered a {}-length vector for `{}`, which is {} long",
                vector.len(),
                self.preset,
                self.dim
            )));
        }
        Ok(vectors)
    }
}

/// A component's failure as the caller reads it: the call can succeed later (a restarted helper, a
/// batch that ran out of time), so it is a retryable embedding failure, not a missing model.
fn embed_failed(error: impl Into<String>) -> RetrievalError {
    RetrievalError::Embed(error.into().into())
}

#[cfg(test)]
#[path = "workspace_embedder_tests.rs"]
mod tests;
