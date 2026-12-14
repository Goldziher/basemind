//! The tokenizer half of the supervisor: one batch of texts per call, split by the helper's byte
//! limits, and a chunk that fails degrades the whole batch (#854, ADR-0063).
//!
//! A child module of [`super`], so it reaches the session's limits and configuration the embedding
//! path uses. A failed batch is reported and the caller falls back to its in-process counter or the
//! `bytes / 4` heuristic; a partial list cannot be paired with the request texts.

use std::sync::Arc;

use basemind_component_protocol::{Response, TokenizeBatch, decode_response};

use super::{HostError, Session, Supervisor, plan_sizes};

impl Supervisor {
    /// Count the o200k tokens of `texts` through `component`'s helper for `engine`.
    ///
    /// The texts travel in the request header, so a batch is bounded by the same file and byte
    /// caps the resolve path uses and a large batch is split into several calls whose answers are
    /// concatenated in order.
    ///
    /// # Errors
    ///
    /// A component-wide failure (no install, a budget spent, a dead child), an oversized text, or a
    /// chunk the helper did not answer.
    pub fn tokenize(self: &Arc<Self>, component: &str, engine: &str, texts: &[&str]) -> Result<Vec<u64>, HostError> {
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
        let mut counts = Vec::with_capacity(texts.len());
        for chunk in chunks {
            counts.extend(session.tokenize_chunk(engine, texts, &chunk)?);
        }
        if counts.len() != texts.len() {
            return Err(HostError::Refused(format!(
                "component `{}` answered {} token counts for {} texts",
                session.component,
                counts.len(),
                texts.len()
            )));
        }
        Ok(counts)
    }
}

impl Session {
    /// One tokenizer call for `chunk`, spawning the child if needed.
    fn tokenize_chunk(&self, engine: &str, texts: &[&str], chunk: &[usize]) -> Result<Vec<u64>, HostError> {
        let batch = TokenizeBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            texts: chunk.iter().map(|index| texts[*index].to_owned()).collect(),
        };
        match decode_response(&self.call_request(&basemind_component_protocol::Request::Tokenize(batch), Vec::new())?)?
        {
            Response::Tokenized(answer) => Ok(answer.counts),
            other => Err(HostError::Refused(format!(
                "component `{}` answered a tokenize call with {other:?}",
                self.component
            ))),
        }
    }
}
