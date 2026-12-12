//! The embedding half of the supervisor: one batch per call, split by the helper's limits, and a
//! failed chunk that degrades the whole batch rather than a member (#857, ADR-0063).
//!
//! A child module of [`super`], so it reaches the session's fields and the batch planner the
//! resolve and extraction paths use without widening either: all three share one supervisor, one
//! child per component, and one restart budget.
//!
//! An embedding batch has no per-text outcome to degrade: a host that lost one vector cannot pair
//! its chunks with coordinates, so a chunk that fails is reported and the caller embeds the batch
//! in process. That is cheaper and safer than a partial answer.

use std::sync::Arc;

use basemind_component_protocol::{EmbedBatch, EmbedBatchResult, Response, decode_response};

use super::{Session, Supervisor, plan_sizes};
use crate::components::host::HostError;

/// One component's answer to an embedding batch, in request order. A component-wide failure is an
/// error, never a partial answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EmbedReply {
    /// The model the vectors came from.
    pub model: String,
    /// The length of every vector.
    pub dimensions: u32,
    /// One vector per input text, in request order.
    pub vectors: Vec<Vec<f32>>,
}

impl Supervisor {
    /// Embed `texts` through `component`'s helper for `engine` with the preset `model`.
    ///
    /// The texts travel in the request header, so a batch is bounded by the file and byte caps the
    /// resolve path uses: a text over the byte cap fails the whole batch by name, and a large batch
    /// is split into several calls whose answers are concatenated in order.
    ///
    /// # Errors
    ///
    /// A component-wide failure (no install, a budget spent, a dead child) or a chunk the helper did
    /// not answer. The caller embeds that batch in process and records the reason.
    pub fn embed(
        self: &Arc<Self>,
        component: &str,
        engine: &str,
        model: &str,
        texts: &[&str],
    ) -> Result<EmbedReply, HostError> {
        let session = self.session(component)?;
        let sizes: Vec<usize> = texts.iter().map(|text| text.len()).collect();
        let (chunks, oversized) = plan_sizes(&sizes, &session.limits);
        if let Some(index) = oversized.first() {
            return Err(HostError::Refused(format!(
                "text {} is {} bytes, over the {} byte batch budget",
                index + 1,
                sizes[*index],
                session.limits.max_batch_bytes
            )));
        }
        let mut reply = EmbedReply {
            model: model.to_owned(),
            dimensions: 0,
            vectors: Vec::with_capacity(texts.len()),
        };
        for chunk in chunks {
            let answer = session.embed_chunk(engine, model, texts, &chunk)?;
            if answer.model != model {
                return Err(HostError::Refused(format!(
                    "component `{}` answered model `{}` for a batch of `{model}`",
                    session.component, answer.model
                )));
            }
            if reply.dimensions == 0 {
                reply.dimensions = answer.dimensions;
            } else if reply.dimensions != answer.dimensions {
                return Err(HostError::Refused(format!(
                    "component `{}` answered {} dimensions after {}",
                    session.component, answer.dimensions, reply.dimensions
                )));
            }
            reply.vectors.extend(answer.vectors);
        }
        if reply.vectors.len() != texts.len() {
            return Err(HostError::Refused(format!(
                "component `{}` answered {} vectors for {} texts",
                session.component,
                reply.vectors.len(),
                texts.len()
            )));
        }
        Ok(reply)
    }
}

impl Session {
    /// One embedding call for `chunk`, spawning the child if needed.
    ///
    /// A crashed call is not retried: the supervisor drops the child and the next call respawns it,
    /// while this batch falls back to the in-process embedder. Retrying a whole model batch would
    /// pay the model load again for an answer the fallback already has.
    fn embed_chunk(
        &self,
        engine: &str,
        model: &str,
        texts: &[&str],
        chunk: &[usize],
    ) -> Result<EmbedBatchResult, HostError> {
        let batch = EmbedBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            model: model.to_owned(),
            texts: chunk.iter().map(|index| texts[*index].to_owned()).collect(),
        };
        match decode_response(&self.call_request(&basemind_component_protocol::Request::Embed(batch), Vec::new())?)? {
            Response::Embedded(answer) => Ok(answer),
            other => Err(HostError::Refused(format!(
                "component `{}` answered an embedding with {other:?}",
                self.component
            ))),
        }
    }
}
