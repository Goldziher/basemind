//! The documents component as the engine's [`DocumentExtractor`]: the seam the document pass asks
//! before the extractor compiled into the core (#855, ADR-0063).
//!
//! One call is one batch. The pass hands every file it means to extract in a single call, and the
//! supervisor splits it into the helper's frame and time limits; the documents component answers
//! exactly one outcome per file, so the results pair up by position.

use std::sync::Arc;

use basemind_component_protocol::ExtractOutcome;
use basemind_engine::extract::doc_seam::{
    DocumentChunk, DocumentEntity, DocumentExtractor, DocumentInput, DocumentKeyword, DocumentLanguage,
    DocumentOutcome, ExtractedDocument,
};

use super::supervisor::{DocumentInput as HelperInput, Supervisor};

/// A documents helper as a [`DocumentExtractor`].
pub struct DocumentHelperProxy {
    supervisor: Arc<Supervisor>,
    component: String,
    engine: String,
    version: Option<String>,
}

impl DocumentHelperProxy {
    /// Extract through `component`'s helper, expecting `engine`'s text.
    #[must_use]
    pub fn new(supervisor: Arc<Supervisor>, component: impl Into<String>, engine: impl Into<String>) -> Self {
        Self {
            supervisor,
            component: component.into(),
            engine: engine.into(),
            version: None,
        }
    }

    /// The locked component version, named in the engine tag the document digest carries.
    #[must_use]
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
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

    fn engine_tag(&self) -> Option<String> {
        self.version
            .as_ref()
            .map(|version| format!("{}@{version}", self.component))
    }
}

/// One wire outcome as the engine's: the document, a decline, or the reason it failed.
fn outcome(outcome: ExtractOutcome) -> DocumentOutcome {
    match outcome {
        ExtractOutcome::Extracted(document) => DocumentOutcome::Extracted(ExtractedDocument {
            text: document.text,
            chunks: document
                .chunks
                .into_iter()
                .map(|chunk| DocumentChunk {
                    text: chunk.text,
                    source: chunk.source,
                    byte_start: chunk.byte_start,
                    byte_end: chunk.byte_end,
                    line_start: chunk.line_start,
                    line_end: chunk.line_end,
                    section: chunk.section,
                    page_start: chunk.page_start,
                    page_end: chunk.page_end,
                })
                .collect(),
            keywords: document
                .keywords
                .into_iter()
                .map(|keyword| DocumentKeyword {
                    term: keyword.term,
                    score: keyword.score,
                    algorithm: keyword.algorithm,
                })
                .collect(),
            entities: document
                .entities
                .into_iter()
                .map(|entity| DocumentEntity {
                    text: entity.text,
                    category: entity.category,
                    count: entity.count,
                })
                .collect(),
            summary: document.summary,
            detected_languages: document.detected_languages,
            languages: document
                .languages
                .into_iter()
                .map(|language| DocumentLanguage {
                    language: language.language,
                    confidence: language.confidence,
                })
                .collect(),
            pages: document.pages,
            ocr_pages: document.ocr_pages,
            warnings: document.warnings,
        }),
        ExtractOutcome::Declined(reason) => DocumentOutcome::Declined(reason),
        ExtractOutcome::Failed(reason) => DocumentOutcome::Failed(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extracted_outcome_carries_its_chunks_and_warnings() {
        assert_eq!(
            outcome(ExtractOutcome::Extracted(
                basemind_component_protocol::ExtractedDocument {
                    text: "hi".to_owned(),
                    chunks: vec![basemind_component_protocol::ExtractedChunk {
                        text: "hi".to_owned(),
                        source: Some("heading".to_owned()),
                        byte_start: 0,
                        byte_end: 2,
                        line_start: Some(1),
                        line_end: Some(1),
                        section: Vec::new(),
                        page_start: None,
                        page_end: None,
                    }],
                    keywords: Vec::new(),
                    entities: Vec::new(),
                    summary: None,
                    detected_languages: Vec::new(),
                    languages: Vec::new(),
                    pages: 3,
                    ocr_pages: 1,
                    warnings: vec!["html: depth".to_owned()],
                }
            )),
            DocumentOutcome::Extracted(ExtractedDocument {
                text: "hi".to_owned(),
                detected_languages: Vec::new(),
                chunks: vec![DocumentChunk {
                    text: "hi".to_owned(),
                    source: Some("heading".to_owned()),
                    byte_start: 0,
                    byte_end: 2,
                    line_start: Some(1),
                    line_end: Some(1),
                    section: Vec::new(),
                    page_start: None,
                    page_end: None,
                }],
                keywords: Vec::new(),
                entities: Vec::new(),
                summary: None,
                languages: Vec::new(),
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
