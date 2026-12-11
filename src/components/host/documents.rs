//! The documents component as the engine's [`DocumentExtractor`]: the seam the document pass asks
//! before the extractor compiled into the core (#855, ADR-0063).
//!
//! One call is one batch. The pass hands every file it means to extract in a single call, and the
//! supervisor splits it into the helper's frame and time limits; the documents component answers
//! exactly one outcome per file, so the results pair up by position.

use std::sync::Arc;

use basemind_component_protocol::ExtractOutcome;
use basemind_engine::extract::doc_seam::{DocumentExtractor, DocumentInput, DocumentOutcome, DocumentText};

use super::supervisor::{DocumentInput as HelperInput, Supervisor};

/// A documents helper as a [`DocumentExtractor`].
pub struct DocumentHelperProxy {
    supervisor: Arc<Supervisor>,
    component: String,
    engine: String,
}

impl DocumentHelperProxy {
    /// Extract through `component`'s helper, expecting `engine`'s text.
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

    /// The engine that text comes from.
    #[must_use]
    pub fn engine(&self) -> &str {
        &self.engine
    }
}

impl DocumentExtractor for DocumentHelperProxy {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        let inputs: Vec<HelperInput<'_>> = files
            .iter()
            .map(|file| HelperInput {
                path: file.path.to_owned(),
                mime_type: file.mime_type,
                source: file.bytes,
            })
            .collect();
        self.supervisor
            .extract(&self.component, &self.engine, &inputs)
            .items
            .into_iter()
            .map(outcome)
            .collect()
    }

    fn begin_pass(&self) {
        // The store outlives one pass under the watcher and the daemon: the supervisor's per-pass
        // install failures go with it, or a component installed since would be reported missing for
        // as long as the store stays open.
        self.supervisor.begin_pass();
    }
}

/// One wire outcome as the engine's: the text, a decline, or the reason it failed.
fn outcome(outcome: ExtractOutcome) -> DocumentOutcome {
    match outcome {
        ExtractOutcome::Extracted {
            text,
            pages,
            ocr_pages,
            warnings,
        } => DocumentOutcome::Extracted(DocumentText {
            text,
            pages,
            ocr_pages,
            warnings,
        }),
        ExtractOutcome::Declined(reason) => DocumentOutcome::Declined(reason),
        ExtractOutcome::Failed(reason) => DocumentOutcome::Failed(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extracted_outcome_carries_its_counts_and_warnings() {
        assert_eq!(
            outcome(ExtractOutcome::Extracted {
                text: "hi".to_owned(),
                pages: 3,
                ocr_pages: 1,
                warnings: vec!["html: depth".to_owned()],
            }),
            DocumentOutcome::Extracted(DocumentText {
                text: "hi".to_owned(),
                pages: 3,
                ocr_pages: 1,
                warnings: vec!["html: depth".to_owned()],
            })
        );
        assert_eq!(
            outcome(ExtractOutcome::Declined("not covered".to_owned())),
            DocumentOutcome::Declined("not covered".to_owned())
        );
        assert_eq!(
            outcome(ExtractOutcome::Failed("broken".to_owned())),
            DocumentOutcome::Failed("broken".to_owned())
        );
    }
}
