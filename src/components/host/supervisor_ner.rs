//! The named-entity recognition half of the supervisor: one document text per call (#854,
//! ADR-0063).
//!
//! A child module of [`super`], so it reaches the session's limits and configuration the embedding
//! path uses. One call is one text: a failed answer is the whole call's failure, so the caller
//! keeps the built-in entities (or none) instead of a partial list.

use std::sync::Arc;

use basemind_component_protocol::{NerBatch, NerEntity, Response, decode_response};

use super::{HostError, Session, Supervisor};

/// One component's answer to a NER batch: the located entities.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NerReply {
    /// The model override the helper echoed back.
    pub model: Option<String>,
    /// The entities found, in the backend's order.
    pub entities: Vec<NerEntity>,
}

impl Supervisor {
    /// Extract entities from `text` through `component`'s helper for `engine`.
    ///
    /// # Errors
    ///
    /// Why the helper could not answer: it is unavailable, the text is over the helper's byte
    /// budget, or it refused the request. The caller keeps its built-in result.
    pub fn ner(
        self: &Arc<Self>,
        component: &str,
        engine: &str,
        model: Option<&str>,
        categories: &[String],
        custom_labels: &[String],
        text: &str,
    ) -> Result<NerReply, HostError> {
        let session = self.session(component)?;
        if text.len() > session.limits.max_batch_bytes {
            return Err(HostError::Refused(format!(
                "a NER text of {} bytes is over the {} byte budget",
                text.len(),
                session.limits.max_batch_bytes
            )));
        }
        session.ner(engine, model, categories, custom_labels, text)
    }
}

impl Session {
    /// One NER request through the child.
    fn ner(
        &self,
        engine: &str,
        model: Option<&str>,
        categories: &[String],
        custom_labels: &[String],
        text: &str,
    ) -> Result<NerReply, HostError> {
        let expected_model = model.map(str::to_owned);
        let batch = NerBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            model: expected_model.clone(),
            categories: categories.to_vec(),
            custom_labels: custom_labels.to_vec(),
            text: text.to_owned(),
        };
        match decode_response(&self.call_request(&basemind_component_protocol::Request::Ner(batch), Vec::new())?)? {
            Response::Nered(answer) => {
                if answer.model != expected_model {
                    return Err(HostError::Refused(format!(
                        "component `{}` answered model {:?} for a batch of {:?}",
                        self.component, answer.model, expected_model
                    )));
                }
                Ok(NerReply {
                    model: answer.model,
                    entities: answer.entities,
                })
            }
            other => Err(HostError::Refused(format!(
                "component `{}` answered a NER call with {other:?}",
                self.component
            ))),
        }
    }
}
