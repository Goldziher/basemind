//! The `semantic` component as the engine's [`Embedder`]: the seam the retrieval tier asks before
//! the embedder compiled into the core (#857, ADR-0063).
//!
//! One call is one batch. The supervisor splits a batch by the helper's frame and byte limits, calls
//! it once per chunk and concatenates the vectors in request order, so the engine sees one answer
//! per text whichever way the batch was cut.

use std::sync::Arc;

use basemind_engine::config::NerConfig;
use basemind_engine::embed_seam::Embedder;
#[cfg(feature = "intelligence")]
use basemind_engine::embeddings::{RerankControl, Reranker};
use basemind_engine::ner_seam::{NerEntity, NerExtractor};
use basemind_engine::token_seam::Tokenizer;

use super::supervisor::Supervisor;
#[cfg(feature = "intelligence")]
use crate::scan_retrieval::RetrievalError;

/// A `semantic` helper as an [`Embedder`].
pub struct SemanticHelperProxy {
    supervisor: Arc<Supervisor>,
    component: String,
    engine: String,
}

impl SemanticHelperProxy {
    /// Embed through `component`'s helper, expecting `engine`'s vectors.
    #[must_use]
    pub fn new(supervisor: Arc<Supervisor>, component: impl Into<String>, engine: impl Into<String>) -> Self {
        Self {
            supervisor,
            component: component.into(),
            engine: engine.into(),
        }
    }

    /// The component id this proxy serves.
    #[must_use]
    pub fn component(&self) -> &str {
        &self.component
    }

    /// The engine the vectors come from.
    #[must_use]
    pub fn engine(&self) -> &str {
        &self.engine
    }
}

/// A `semantic` helper as the engine's [`Reranker`] for one preset: the cross-encoder stage a
/// search asks for instead of loading the model in process (#854).
#[cfg(feature = "intelligence")]
pub struct RerankHelperProxy {
    supervisor: Arc<Supervisor>,
    component: String,
    engine: String,
    preset: String,
}

#[cfg(feature = "intelligence")]
impl RerankHelperProxy {
    /// Score through `component`'s helper with `preset`, expecting `engine`'s scores.
    #[must_use]
    pub fn new(
        supervisor: Arc<Supervisor>,
        component: impl Into<String>,
        engine: impl Into<String>,
        preset: impl Into<String>,
    ) -> Self {
        Self {
            supervisor,
            component: component.into(),
            engine: engine.into(),
            preset: preset.into(),
        }
    }
}

#[cfg(feature = "intelligence")]
impl std::fmt::Debug for RerankHelperProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RerankHelperProxy")
            .field("component", &self.component)
            .field("engine", &self.engine)
            .field("preset", &self.preset)
            .finish()
    }
}

#[cfg(feature = "intelligence")]
impl Reranker for RerankHelperProxy {
    fn rerank(
        &self,
        query: &str,
        docs: &[&str],
        top: usize,
        control: &RerankControl<'_>,
    ) -> Result<Vec<(usize, f32)>, RetrievalError> {
        control.check()?;
        let reply = self
            .supervisor
            .rerank(&self.component, &self.engine, &self.preset, query, docs, top)
            .map_err(|error| {
                RetrievalError::Embed(Box::new(std::io::Error::other(format!("the reranker failed: {error}"))))
            })?;
        // The helper cannot be interrupted mid-call, so the cancellation is rechecked once it
        // answers: a caller that gave up does not get its scores used.
        control.check()?;
        let mut hits: Vec<(usize, f32)> = reply
            .hits
            .into_iter()
            .filter_map(|hit| {
                let index = usize::try_from(hit.index).ok()?;
                (index < docs.len()).then_some((index, hit.score))
            })
            .collect();
        hits.truncate(top);
        Ok(hits)
    }
}

impl Embedder for SemanticHelperProxy {
    fn embed_batch(&self, model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let reply = self
            .supervisor
            .embed(&self.component, &self.engine, model, texts)
            .map_err(|error| error.to_string())?;
        if reply.vectors.len() != texts.len() {
            return Err(format!(
                "component `{}` answered {} vectors for {} texts",
                self.component,
                reply.vectors.len(),
                texts.len()
            ));
        }
        Ok(reply.vectors)
    }
}

impl NerExtractor for SemanticHelperProxy {
    fn extract_entities(&self, text: &str, config: &NerConfig) -> Result<Vec<NerEntity>, String> {
        let reply = self
            .supervisor
            .ner(
                &self.component,
                &self.engine,
                config.model.as_deref(),
                &config.categories,
                &config.custom_labels,
                text,
            )
            .map_err(|error| error.to_string())?;
        Ok(reply
            .entities
            .into_iter()
            .map(|entity| NerEntity {
                text: entity.text,
                category: entity.category,
                start: entity.start,
                end: entity.end,
                confidence: entity.confidence,
            })
            .collect())
    }
}

impl Tokenizer for SemanticHelperProxy {
    fn count_batch(&self, texts: &[&str]) -> Result<Vec<u64>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.supervisor
            .tokenize(&self.component, &self.engine, texts)
            .map_err(|error| error.to_string())
    }
}
