//! The document half of the supervisor: one extraction batch per call, split by the helper's
//! limits, and each document retried alone once if the batch crashed the child (#855, ADR-0063).
//!
//! A child module of [`super`], so it reaches the session's fields and the batch planner the resolve
//! path uses without widening either: extraction and resolution share one supervisor, one child per
//! component, and one restart budget.

use std::sync::Arc;

use basemind_component_protocol::{ExtractBatch, ExtractBatchResult, ExtractOutcome, Response, decode_response};

use super::{Session, Supervisor, plan_sizes};
use crate::components::host::HostError;

/// One document of a batch.
pub struct DocumentInput<'a> {
    /// Repository-relative path with forward slashes.
    pub path: String,
    /// The MIME type the host's detector reported.
    pub mime_type: &'a str,
    /// The file's bytes.
    pub source: &'a [u8],
}

/// One component's answer to an extraction pass's documents, in request order. A component-wide
/// failure is a `Failed` item per document, never a lost scan.
#[derive(Debug, Clone, Default)]
pub struct ExtractReply {
    /// One outcome per input document, in request order.
    pub items: Vec<ExtractOutcome>,
}

impl Supervisor {
    /// Extract `inputs` through `component`'s helper for `engine`.
    ///
    /// Never fails: a component-wide failure (no install, a budget spent, a dead child) is a `Failed`
    /// outcome for every document, so the caller falls back to its built-in extractor for those
    /// documents and records the reason.
    pub fn extract(self: &Arc<Self>, component: &str, engine: &str, inputs: &[DocumentInput<'_>]) -> ExtractReply {
        let session = match self.session(component) {
            Ok(session) => session,
            Err(error) => return failed_extract(inputs.len(), &error),
        };
        let sizes: Vec<usize> = inputs.iter().map(|input| input.source.len()).collect();
        let (chunks, oversized) = plan_sizes(&sizes, &session.limits);
        let mut slots: Vec<Option<ExtractOutcome>> = vec![None; inputs.len()];
        for index in oversized {
            slots[index] = Some(ExtractOutcome::Failed(format!(
                "{} exceeds the {} byte batch budget",
                inputs[index].path, session.limits.max_batch_bytes
            )));
        }
        for chunk in session.extract_chunks(engine, inputs, &chunks) {
            for (index, item) in chunk {
                slots[index] = Some(item);
            }
        }
        ExtractReply {
            items: slots
                .into_iter()
                .map(|item| {
                    item.unwrap_or_else(|| ExtractOutcome::Failed("no helper outcome for this document".to_owned()))
                })
                .collect(),
        }
    }
}

impl Session {
    /// One extraction call per chunk, in order.
    fn extract_chunks(
        &self,
        engine: &str,
        inputs: &[DocumentInput<'_>],
        chunks: &[Vec<usize>],
    ) -> Vec<Vec<(usize, ExtractOutcome)>> {
        chunks
            .iter()
            .map(|chunk| self.extract_chunk(engine, inputs, chunk))
            .collect()
    }

    /// One extraction call for `chunk`, spawning the child if needed; a crashed batch retries each
    /// document alone once, exactly as a crashed resolve batch does.
    fn extract_chunk(
        &self,
        engine: &str,
        inputs: &[DocumentInput<'_>],
        chunk: &[usize],
    ) -> Vec<(usize, ExtractOutcome)> {
        match self.invoke_extract(engine, inputs, chunk) {
            Ok(reply) if reply.items.len() == chunk.len() => chunk.iter().copied().zip(reply.items).collect(),
            Ok(reply) => {
                let reason = format!(
                    "helper returned {} outcomes for {} documents",
                    reply.items.len(),
                    chunk.len()
                );
                chunk
                    .iter()
                    .map(|index| (*index, ExtractOutcome::Failed(reason.clone())))
                    .collect()
            }
            Err(error) if error.is_crash() => chunk
                .iter()
                .map(|index| {
                    let item = match self.invoke_extract(engine, inputs, &[*index]) {
                        Ok(reply) if reply.items.len() == 1 => reply
                            .items
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| ExtractOutcome::Failed("helper returned no outcome".to_owned())),
                        Ok(_) => ExtractOutcome::Failed("helper returned no outcome".to_owned()),
                        Err(error) => ExtractOutcome::Failed(error.degrade().to_owned()),
                    };
                    (*index, item)
                })
                .collect(),
            Err(error) => {
                let reason = error.degrade().to_owned();
                chunk
                    .iter()
                    .map(|index| (*index, ExtractOutcome::Failed(reason.clone())))
                    .collect()
            }
        }
    }

    /// One extraction call for `chunk`, spawning the child if needed.
    fn invoke_extract(
        &self,
        engine: &str,
        inputs: &[DocumentInput<'_>],
        chunk: &[usize],
    ) -> Result<ExtractBatchResult, HostError> {
        let body = encode_document_body(inputs, chunk);
        let batch = ExtractBatch {
            config_id: self.configure.as_ref().map_or(0, |configure| configure.config_id),
            engine: engine.to_owned(),
            files: document_batch_files(inputs, chunk),
        };
        let bytes = self.call_request(&basemind_component_protocol::Request::Extract(batch), body)?;
        match decode_response(&bytes)? {
            Response::Extracted(reply) => Ok(reply),
            other => Err(HostError::Refused(format!(
                "component `{}` answered an extraction with {other:?}",
                self.component
            ))),
        }
    }
}

/// The `files` rows for an extraction `chunk`, in request order.
fn document_batch_files(inputs: &[DocumentInput<'_>], chunk: &[usize]) -> Vec<basemind_component_protocol::BatchFile> {
    let mut start = 0u32;
    chunk
        .iter()
        .map(|index| {
            let input = &inputs[*index];
            let len = u32::try_from(input.source.len()).unwrap_or(u32::MAX);
            let file = basemind_component_protocol::BatchFile {
                path: input.path.clone(),
                // On an extraction batch the shared `BatchFile` carries the document's MIME type in
                // its `language` field (see `ExtractBatch`).
                language: input.mime_type.to_owned(),
                digest: hex::encode(blake3::hash(input.source).as_bytes()),
                start,
                len,
            };
            start = start.saturating_add(len);
            file
        })
        .collect()
}

/// The request body of an extraction chunk: the documents' bytes back to back, in `chunk` order.
fn encode_document_body(inputs: &[DocumentInput<'_>], chunk: &[usize]) -> Vec<u8> {
    let bytes = chunk.iter().map(|index| inputs[*index].source.len()).sum();
    let mut body = Vec::with_capacity(bytes);
    for index in chunk {
        body.extend_from_slice(inputs[*index].source);
    }
    body
}

/// Every document failed with `error`'s degradation reason.
fn failed_extract(count: usize, error: &HostError) -> ExtractReply {
    let reason = error.degrade().to_owned();
    ExtractReply {
        items: (0..count).map(|_| ExtractOutcome::Failed(reason.clone())).collect(),
    }
}
