//! The `semantic` component as the engine's [`Embedder`]: the seam the retrieval tier asks before
//! the embedder compiled into the core (#857, ADR-0063).
//!
//! One call is one batch. The supervisor splits a batch by the helper's frame and byte limits, calls
//! it once per chunk and concatenates the vectors in request order, so the engine sees one answer
//! per text whichever way the batch was cut.

use std::sync::Arc;

use basemind_engine::embed_seam::Embedder;

use super::supervisor::Supervisor;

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
