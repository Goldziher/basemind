//! The rerank half of the supervisor: one query and its fused documents per call (#854, ADR-0063).
//!
//! A child module of [`super`], so it reaches the session's limits and configuration the embedding
//! path uses. One call is one batch: a cross-encoder scores `(query, document)` pairs, and a
//! failure is the whole stage's failure — the caller falls back to the in-process reranker, so a
//! partial answer would silently change a ranking.

use std::sync::Arc;

use basemind_component_protocol::{RerankBatch, RerankHit, Response, decode_response};

use super::{HostError, Session, Supervisor};

/// One component's answer to a rerank batch: the scored documents, best first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RerankReply {
    /// The preset the scores came from.
    pub model: String,
    /// The scored documents, best first; at most the requested `top`.
    pub hits: Vec<RerankHit>,
}

impl Supervisor {
    /// Score `documents` against `query` through `component`'s helper for `engine` with the preset
    /// `model`, keeping at most `top` of them.
    ///
    /// # Errors
    ///
    /// Why the helper could not answer: it is unavailable, the batch is over the helper's byte
    /// budget, or it refused the request. The caller reranks in process.
    pub fn rerank(
        self: &Arc<Self>,
        component: &str,
        engine: &str,
        model: &str,
        query: &str,
        documents: &[&str],
        top: usize,
    ) -> Result<RerankReply, HostError> {
        let session = self.session(component)?;
        let bytes = query.len() + documents.iter().map(|document| document.len()).sum::<usize>();
        if bytes > session.limits.max_batch_bytes {
            return Err(HostError::Refused(format!(
                "a rerank batch of {bytes} bytes is over the {} byte budget",
                session.limits.max_batch_bytes
            )));
        }
        session.rerank(engine, model, query, documents, top)
    }
}

impl Session {
    /// One rerank request through the child.
    fn rerank(
        &self,
        engine: &str,
        model: &str,
        query: &str,
        documents: &[&str],
        top: usize,
    ) -> Result<RerankReply, HostError> {
        let batch = RerankBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            model: model.to_owned(),
            query: query.to_owned(),
            documents: documents.iter().map(|document| (*document).to_owned()).collect(),
            top: u32::try_from(top).unwrap_or(u32::MAX),
        };
        match decode_response(&self.call_request(&basemind_component_protocol::Request::Rerank(batch), Vec::new())?)? {
            Response::Reranked(answer) => {
                if answer.model != model {
                    return Err(HostError::Refused(format!(
                        "component `{}` answered preset `{}` for a batch of `{model}`",
                        self.component, answer.model
                    )));
                }
                Ok(RerankReply {
                    model: answer.model,
                    hits: answer.hits,
                })
            }
            other => Err(HostError::Refused(format!(
                "component `{}` answered a rerank with {other:?}",
                self.component
            ))),
        }
    }
}
