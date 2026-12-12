//! The document pass's component path (#855, ADR-0063, ADR-0064).
//!
//! An installed `documents` helper answers the whole document — text, chunks and enrichment — so this
//! module stores what it answered and computes nothing with xberg. It compiles without the
//! `documents` feature: the borrowing of a helper's answer is the half of the tier that a slim core
//! keeps, and the built-in extractor (`super::doc`) is the half it leaves out.
//!
//! The pass's budgets still apply here: the scan's document-phase budget is admitted before the
//! helper is asked, and an answer past `[documents] extraction_timeout_secs` is not used.
//!
//! A build without the document feature compiles this module on purpose: it is the seam the scan
//! will call once the document pass is ungated (#855 slice C).
#![cfg_attr(not(feature = "documents"), allow(dead_code))]

use std::path::Path;
use std::time::{Duration, Instant};

use super::ExtractError;
use super::doc_record::{DocConfig, FileMapDoc, admit_to_phase, from_extracted};
use super::doc_seam::{DocumentExtractor, DocumentInput, DocumentOutcome};

/// What the document pass made of a helper's answer.
pub(crate) enum ComponentDoc {
    /// No helper is installed, or it does not cover this document: the built-in extractor answers.
    NotUsed,
    /// The helper answered; the core stored its chunks and enrichment.
    Extracted(Box<FileMapDoc>),
    /// The helper tried and failed. The reason is what the pass logs and counts as a degraded
    /// document before falling back to the built-in extractor.
    Failed(String),
}

/// Extract `path` through an installed document helper and store the answer as the blob's document.
///
/// # Errors
///
/// [`ExtractError::DocDeferred`] when the scan's document-phase budget is spent. The document is then
/// deferred to the next scan, and no extractor — the helper's or the built-in one — is started for it.
pub(crate) fn extract_with_component(
    path: &Path,
    rel: &str,
    mime_type: &str,
    config: &DocConfig,
    extractor: &dyn DocumentExtractor,
) -> Result<ComponentDoc, ExtractError> {
    // The phase clock belongs to the pass, not to one extractor: without this an all-helper pass never
    // starts it, and a mixed pass keeps asking the helper after the budget is spent.
    if let Some(phase) = &config.phase {
        admit_to_phase(path, phase)?;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return Ok(ComponentDoc::Failed(format!("{rel}: {error}"))),
    };
    let timeout = Duration::from_secs(config.extraction_timeout_secs);
    let started = Instant::now();
    let outcomes = extractor.extract(&[DocumentInput {
        path: rel,
        mime_type,
        bytes: &bytes,
    }]);
    let elapsed = started.elapsed();
    let [outcome] = outcomes.as_slice() else {
        return Ok(ComponentDoc::Failed(format!(
            "{rel}: the documents helper answered {} outcomes for one file",
            outcomes.len()
        )));
    };
    match outcome {
        DocumentOutcome::Declined(_) => Ok(ComponentDoc::NotUsed),
        DocumentOutcome::Failed(reason) => Ok(ComponentDoc::Failed(reason.clone())),
        DocumentOutcome::Extracted(extracted) => {
            // ~keep alef fixes a session's per-call deadline when the session opens, so a helper call
            // ~keep cannot be interrupted: `[documents] extraction_timeout_secs` cannot shorten a call
            // ~keep already in flight, and the component's own `[components.limits] deadline_secs` is
            // ~keep what bounds it. An answer that arrives past the document's budget is therefore not
            // ~keep used: the document is degraded and falls back, exactly as a built-in extraction that
            // ~keep overruns is abandoned.
            if elapsed > timeout {
                tracing::warn!(
                    rel,
                    elapsed_ms = elapsed.as_millis(),
                    timeout_secs = timeout.as_secs(),
                    "the documents helper answered past [documents] extraction_timeout_secs; \
                     degrading the document and using the built-in extraction"
                );
                return Ok(ComponentDoc::Failed(format!(
                    "{rel}: the documents helper answered after {}ms, over the {}s document timeout",
                    elapsed.as_millis(),
                    timeout.as_secs()
                )));
            }
            let doc = from_extracted(path, mime_type, config, extracted.clone());
            Ok(ComponentDoc::Extracted(Box::new(doc)))
        }
    }
}

#[cfg(test)]
#[path = "doc_component_tests.rs"]
mod tests;
