//! The ungated half of the document tier: a helper's answer becomes the blob's document without
//! the extraction stack (#855, ADR-0064).
//!
//! These tests compile in both builds. The ones that call [`extract_with_component`] exercise the
//! seam arms — extracted, declined, failed — and the timeout, with no xberg anywhere in the graph;
//! the record tests pin what the answer turns into.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::extract::doc_component::{ComponentDoc, extract_with_component};
use crate::extract::doc_record::{DocConfig, from_extracted};
use crate::extract::doc_seam::{
    DocumentChunk, DocumentEntity, DocumentExtractor, DocumentInput, DocumentKeyword, DocumentLanguage,
    DocumentOutcome, ExtractedDocument,
};

/// A document with one chunk and every enrichment field filled, as a helper answers it.
fn answer(text: &str) -> ExtractedDocument {
    ExtractedDocument {
        text: text.to_owned(),
        chunks: vec![DocumentChunk {
            text: text.to_owned(),
            source: Some("heading".to_owned()),
            byte_start: 0,
            byte_end: u32::try_from(text.len()).expect("a small answer"),
            line_start: Some(1),
            line_end: Some(1),
            section: vec!["Notes".to_owned()],
            page_start: None,
            page_end: None,
        }],
        keywords: vec![DocumentKeyword {
            term: "notes".to_owned(),
            score: 0.25,
            algorithm: "yake".to_owned(),
        }],
        entities: vec![DocumentEntity {
            text: "Notes".to_owned(),
            category: "location".to_owned(),
            count: 1,
        }],
        summary: Some("a short note".to_owned()),
        detected_languages: vec!["eng".to_owned()],
        languages: vec![DocumentLanguage {
            language: "eng".to_owned(),
            confidence: 0.9,
        }],
        pages: 0,
        ocr_pages: 0,
        warnings: vec!["html: depth".to_owned()],
    }
}

/// A helper that answers `outcome` for every file.
struct Answers(DocumentOutcome);

impl DocumentExtractor for Answers {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files.iter().map(|_| self.0.clone()).collect()
    }
}

fn fixture(name: &str, contents: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(name);
    std::fs::write(&path, contents).expect("write the fixture");
    (dir, path)
}

/// The configuration that enables every enrichment the fake answer carries: the pass-through test
/// compares what the helper answered with what was stored, so the two must agree on the switches.
fn config() -> DocConfig {
    let mut config = DocConfig {
        embed: false,
        ..DocConfig::default()
    };
    config.keywords.enabled = true;
    config.summarization.enabled = true;
    config.ner.enabled = true;
    config
}

/// The answer's chunks and enrichment are stored as they arrived: the core copies, it does not
/// re-derive, because a slim build has no chunker or enricher to re-derive them with.
#[test]
fn the_answer_is_stored_as_it_arrived() {
    let (_dir, path) = fixture("notes.txt", "Notes\n");
    let doc = from_extracted(&path, "text/plain", &config(), answer("Notes\n"));
    assert_eq!(doc.content, "Notes\n");
    assert_eq!(doc.chunks.len(), 1);
    assert_eq!(doc.chunks[0].text, "Notes\n");
    assert_eq!(doc.chunks[0].kind, "heading");
    assert_eq!(doc.chunks[0].section, vec!["Notes".to_string()]);
    assert_eq!(doc.chunks[0].line_start, Some(1));
    assert_eq!(doc.keywords.len(), 1);
    assert_eq!(doc.keywords[0].text, "notes");
    assert_eq!(doc.keywords[0].algorithm, "yake");
    assert_eq!(doc.entities.len(), 1);
    assert_eq!(doc.entities[0].text, "Notes");
    // The wire carries no byte span; the core places the mention in the text it stored.
    assert_eq!((doc.entities[0].start, doc.entities[0].end), (0, 5));
    assert_eq!(
        doc.summary.as_ref().map(|summary| summary.text.as_str()),
        Some("a short note")
    );
    assert_eq!(doc.detected_languages, vec!["eng".to_string()]);
    assert_eq!(doc.language_confidences.len(), 1);
    assert_eq!(doc.processing_warnings, vec!["html: depth".to_string()]);
    assert!(
        !doc.linear_chunked,
        "a text file is its own extraction, so the built-in path would not cut it linearly"
    );
}

/// A decoded document (one that is not its own UTF-8 text) is recorded as linearly chunked, which is
/// what the scan's `docs_degraded` reporting reads.
#[test]
fn a_document_that_is_not_its_own_text_is_recorded_as_linear() {
    let (_dir, path) = fixture("utf16.txt", "\u{feff}");
    std::fs::write(&path, [0xFF, 0xFE, b'N', 0, b'L', 0]).expect("write the fixture");
    let doc = from_extracted(&path, "text/plain", &config(), answer("NL\n"));
    assert!(doc.linear_chunked, "a UTF-16 text file is cut linearly");
}

/// The extracted arm: the helper's answer is what the pass gets, and it is not a failure.
#[test]
fn the_extracted_arm_answers_the_helpers_document() {
    let (_dir, path) = fixture("notes.txt", "Notes\n");
    let ComponentDoc::Extracted(doc) = extract_with_component(
        &path,
        "notes.txt",
        "text/plain",
        &config(),
        &Answers(DocumentOutcome::Extracted(answer("Notes\n"))),
    )
    .expect("an answer is not an error") else {
        panic!("the extracted arm answers the document");
    };
    assert_eq!(doc.content, "Notes\n");
    assert_eq!(doc.chunks.len(), 1);
}

#[test]
fn the_declined_arm_falls_back_to_the_built_in_extractor() {
    let (_dir, path) = fixture("notes.txt", "Notes\n");
    let outcome = extract_with_component(
        &path,
        "notes.txt",
        "text/plain",
        &config(),
        &Answers(DocumentOutcome::Declined("not covered".to_owned())),
    )
    .expect("a decline is not an error");
    assert!(matches!(outcome, ComponentDoc::NotUsed));
}

#[test]
fn the_failed_arm_reports_the_helpers_reason() {
    let (_dir, path) = fixture("notes.txt", "Notes\n");
    let outcome = extract_with_component(
        &path,
        "notes.txt",
        "text/plain",
        &config(),
        &Answers(DocumentOutcome::Failed("could not read it".to_owned())),
    )
    .expect("a failure is not an error");
    match outcome {
        ComponentDoc::Failed(reason) => assert_eq!(reason, "could not read it"),
        _ => panic!("the failed arm reports the reason"),
    }
}

/// An answer past `[documents] extraction_timeout_secs` is not stored: the helper cannot be
/// interrupted, and the document is degraded so the built-in extractor answers it.
#[test]
fn an_answer_past_the_timeout_is_degraded() {
    struct Slow;

    impl DocumentExtractor for Slow {
        fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
            std::thread::sleep(Duration::from_millis(2));
            files
                .iter()
                .map(|_| DocumentOutcome::Extracted(answer("late\n")))
                .collect()
        }
    }

    let (_dir, path) = fixture("notes.txt", "Notes\n");
    let overdue = DocConfig {
        embed: false,
        extraction_timeout_secs: 0,
        ..DocConfig::default()
    };
    let ComponentDoc::Failed(reason) = extract_with_component(&path, "notes.txt", "text/plain", &overdue, &Slow)
        .expect("a late answer is a failed document")
    else {
        panic!("a late answer must not be stored");
    };
    assert!(reason.contains("the documents helper answered after"), "{reason}");
}

/// A helper that answers for a missing file still cannot make the pass fail: the missing file is a
/// failed document.
#[test]
fn a_missing_file_is_a_failed_document() {
    let path = Path::new("does-not-exist.txt");
    let outcome = extract_with_component(
        path,
        "does-not-exist.txt",
        "text/plain",
        &config(),
        &Answers(DocumentOutcome::Extracted(answer("unused\n"))),
    )
    .expect("a missing file is not an error");
    match outcome {
        ComponentDoc::Failed(reason) => assert!(reason.contains("does-not-exist.txt"), "{reason}"),
        _ => panic!("a missing file is a failed document"),
    }
}

/// The effective configuration is the authority: enrichment the repository switched off is dropped
/// even when a helper (configured before the change, or unconfigured) answered with it.
#[test]
fn enrichment_the_configuration_disables_is_not_stored() {
    let (_dir, path) = fixture("notes.txt", "Notes\n");
    let mut config = DocConfig {
        embed: false,
        ..DocConfig::default()
    };
    config.keywords.enabled = false;
    config.summarization.enabled = false;
    config.ner.enabled = false;
    let doc = from_extracted(&path, "text/plain", &config, answer("Notes\n"));
    assert!(doc.keywords.is_empty(), "{:?}", doc.keywords);
    assert!(doc.entities.is_empty(), "{:?}", doc.entities);
    assert_eq!(doc.summary, None);
    assert_eq!(doc.chunks.len(), 1, "the text is still stored and chunked");
}
