//! The `documents` component and the core's own extractor agree on what the formats they share say.
//!
//! The component answers text; the core cuts it. So the contract has two halves, and each has its
//! own assertion: the text is byte-identical to the core's own extraction, and a plain-text document
//! — the one format the core cuts from the file itself — comes out chunk-for-chunk identical
//! whichever side extracted it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use basemind_component_documents::{Format, extract as component_extract};

use crate::backpressure::DocPhase;
use crate::extract::ExtractError;
use crate::extract::doc::{ComponentDoc, DocConfig, FileMapDoc, extract_doc, extract_with_component};
use crate::extract::doc_seam::{DocumentExtractor, DocumentInput, DocumentOutcome, DocumentText};

/// The component behind the seam, calling the library the binary calls.
struct Component;

impl DocumentExtractor for Component {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|file| match component_extract(file.path, file.mime_type, file.bytes) {
                Ok(extracted) => DocumentOutcome::Extracted(DocumentText {
                    text: extracted.text,
                    pages: extracted.pages,
                    ocr_pages: extracted.ocr_pages,
                    warnings: extracted.warnings,
                }),
                Err(reason) => DocumentOutcome::Failed(reason),
            })
            .collect()
    }
}

/// A helper that records whether it was asked: a pass that has spent its document budget defers the
/// document instead of starting any extraction for it.
#[derive(Default)]
struct Unasked {
    asked: std::sync::atomic::AtomicBool,
}

impl DocumentExtractor for Unasked {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        self.asked.store(true, std::sync::atomic::Ordering::Relaxed);
        files
            .iter()
            .map(|_| {
                DocumentOutcome::Extracted(DocumentText {
                    text: "answered anyway\n".to_owned(),
                    pages: 0,
                    ocr_pages: 0,
                    warnings: Vec::new(),
                })
            })
            .collect()
    }
}

/// The three fixtures, shared with the component's own tests rather than copied.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../basemind-component-documents/tests/fixtures")
}

/// Every covered fixture with the MIME type the core's detector reports for it.
fn covered() -> [(&'static str, &'static str); 3] {
    [
        ("guide.md", "text/markdown"),
        ("notes.txt", "text/plain"),
        ("analysis.ipynb", "application/x-ipynb+json"),
    ]
}

/// Extraction only: no vectors, so the comparison is of text and chunk boundaries.
fn config() -> DocConfig {
    DocConfig {
        embed: false,
        embedding_preset: None,
        ..DocConfig::default()
    }
}

/// Extract `name` through the seam and return the document it built.
fn through_component(name: &str, mime_type: &str) -> FileMapDoc {
    let path = fixtures().join(name);
    let ComponentDoc::Extracted(doc) =
        extract_with_component(&path, name, mime_type, &config(), &Component).expect("the helper answers")
    else {
        panic!("{name}: the component did not extract the fixture");
    };
    *doc
}

#[test]
fn the_component_extracts_the_same_text_as_the_core() {
    for (name, mime_type) in covered() {
        let path = fixtures().join(name);
        let bytes = std::fs::read(&path).expect("a fixture");
        let component = component_extract(name, mime_type, &bytes).expect("the component extracts");
        let core = extract_doc(&path, Some(mime_type), &config()).expect("the core extracts");
        assert_eq!(component.text, core.content, "{name}: the extracted text differs");
        assert_eq!(component.pages, 0, "{name}: none of these formats is paged");
        assert_eq!(component.ocr_pages, 0, "{name}: no OCR tier is linked");
        assert_eq!(
            component.warnings, core.processing_warnings,
            "{name}: the warnings differ"
        );
    }
}

/// The plain-text format is cut from the file by both sides, so the chunks must match exactly: same
/// texts, same byte spans, same line ranges.
#[test]
fn a_plain_text_document_is_chunked_identically_whichever_side_extracted_it() {
    let path = fixtures().join("notes.txt");
    let core = extract_doc(&path, Some("text/plain"), &config()).expect("the core extracts");
    let component = through_component("notes.txt", "text/plain");
    assert_eq!(component.content, core.content);
    assert_eq!(component.chunks, core.chunks, "the chunks differ");
    assert!(core.chunks.len() > 1, "the fixture is longer than one chunk");
}

/// A Markdown or notebook document is cut linearly from the text the component answered: every
/// chunk's span is ordered and lies inside what it indexes. (The core's built-in path cuts these
/// where xberg's splitter says, which is the splitter the component replaces; the next slice moves
/// that cut too. A rewritten document's spans index the source file rather than the rendered text,
/// exactly as the built-in path records them, so the bound is the larger of the two.)
#[test]
fn a_component_document_is_chunked_from_the_text_it_answered() {
    for (name, mime_type) in covered() {
        if Format::of(name) == Some(Format::Text) {
            continue;
        }
        let doc = through_component(name, mime_type);
        assert!(!doc.chunks.is_empty(), "{name}: no chunks");
        let source_len = std::fs::read(fixtures().join(name)).expect("a fixture").len();
        let bound = source_len.max(doc.content.len());
        let mut previous_end = 0;
        for chunk in &doc.chunks {
            let start = usize::try_from(chunk.byte_start).expect("a u32");
            let end = usize::try_from(chunk.byte_end).expect("a u32");
            assert!(start <= end, "{name}: a chunk ends before it starts");
            assert!(end <= bound, "{name}: a chunk runs past the text and its source");
            assert!(start >= previous_end, "{name}: the chunks are not in order");
            previous_end = end;
        }
        assert!(doc.processing_warnings.is_empty(), "{name}: the fixtures extract whole");
    }
}

/// Enrichment is not the helper's: it answers text, and the core runs the same post-processors the
/// built-in path runs, over that text. A blob therefore stores the same keywords, summary and
/// language facts whichever path produced its text — the fields `docs_search`'s keyword and entity
/// filters read.
#[test]
fn the_helper_path_stores_the_same_enrichment_as_the_built_in_path() {
    let enriched = DocConfig {
        embed: false,
        embedding_preset: None,
        keywords: crate::config::KeywordsConfig {
            enabled: true,
            ..crate::config::KeywordsConfig::default()
        },
        summarization: crate::config::SummarizationConfig {
            enabled: true,
            max_tokens: Some(64),
            ..crate::config::SummarizationConfig::default()
        },
        ..DocConfig::default()
    };
    let path = fixtures().join("notes.txt");
    let core = extract_doc(&path, Some("text/plain"), &enriched).expect("the core extracts");
    let ComponentDoc::Extracted(component) =
        extract_with_component(&path, "notes.txt", "text/plain", &enriched, &Component).expect("the helper answers")
    else {
        panic!("the component did not extract the fixture");
    };
    assert!(
        !core.keywords.is_empty(),
        "the fixture is long enough for the keyword post-processor to run"
    );
    assert_eq!(component.keywords, core.keywords, "the keyword rows differ");
    assert_eq!(component.entities, core.entities, "the entity rows differ");
    assert_eq!(component.summary, core.summary, "the summary differs");
    assert_eq!(
        component.detected_languages, core.detected_languages,
        "the detected languages differ"
    );
    assert_eq!(
        component.language_confidences, core.language_confidences,
        "the language confidences differ"
    );
}

/// The document phase's clock covers a helper-only pass: with the budget spent, admission denies the
/// document before the helper is read, and the pass defers it rather than starting a fallback.
#[test]
fn a_spent_document_phase_defers_a_document_before_the_helper_is_asked() {
    let path = fixtures().join("notes.txt");
    let spent = DocConfig {
        embed: false,
        phase: Some(Arc::new(DocPhase::with_budget(Duration::ZERO))),
        ..DocConfig::default()
    };
    let helper = Unasked::default();
    let error = match extract_with_component(&path, "notes.txt", "text/plain", &spent, &helper) {
        Err(error) => error,
        Ok(_) => panic!("a spent phase defers the document"),
    };
    assert!(
        matches!(error, ExtractError::DocDeferred(_)),
        "a spent phase defers rather than failing: {error}"
    );
    assert!(
        !helper.asked.load(std::sync::atomic::Ordering::Relaxed),
        "a deferred document is not sent to the helper"
    );
}

/// An answer that arrives past `[documents] extraction_timeout_secs` is not used: the document is
/// degraded — the pass falls back and counts it — because the helper cannot be interrupted mid-call
/// and the answer is no longer worth the budget it spent.
#[test]
fn an_answer_past_the_document_timeout_degrades_the_document() {
    /// A helper whose answer takes a moment, so any elapsed time is past a zero budget.
    struct Slow;

    impl DocumentExtractor for Slow {
        fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
            std::thread::sleep(Duration::from_millis(2));
            let _ = files;
            vec![DocumentOutcome::Extracted(DocumentText {
                text: "typed by the helper\n".to_owned(),
                pages: 0,
                ocr_pages: 0,
                warnings: Vec::new(),
            })]
        }
    }

    let path = fixtures().join("notes.txt");
    let overdue = DocConfig {
        embed: false,
        extraction_timeout_secs: 0,
        ..DocConfig::default()
    };
    let ComponentDoc::Failed(reason) = extract_with_component(&path, "notes.txt", "text/plain", &overdue, &Slow)
        .expect("a late answer is a failed document, not a deferred one")
    else {
        panic!("an answer past the document timeout must not be stored");
    };
    assert!(
        reason.contains("the documents helper answered after"),
        "the answer is refused for taking too long, not by a later check: {reason}"
    );
}

/// The chunker is picked by the same rule on both paths: a `.txt` that is not its own UTF-8 text —
/// a BOM-prefixed UTF-16 file, say — is cut linearly from xberg's decoded text by both, so the two
/// paths agree chunk for chunk, and the blob says the linear chunker produced them.
#[test]
fn a_utf16_text_document_is_chunked_the_same_way_by_both_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("utf16.txt");
    let source = "# Notes\n\nFirst paragraph.\n\nSecond paragraph, longer than a line.\n";
    let mut bytes = vec![0xFF, 0xFE];
    for unit in source.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&path, &bytes).expect("write the fixture");

    let plain = DocConfig {
        embed: false,
        embedding_preset: None,
        ..DocConfig::default()
    };
    let core = extract_doc(&path, Some("text/plain"), &plain).expect("the core extracts");
    let ComponentDoc::Extracted(component) =
        extract_with_component(&path, "utf16.txt", "text/plain", &plain, &Component).expect("the helper answers")
    else {
        panic!("the component does not cover a UTF-16 text file");
    };
    assert_eq!(component.content, core.content, "the decoded text differs");
    assert_eq!(
        component.chunks, core.chunks,
        "a file that is not its own UTF-8 text is cut linearly by both paths"
    );
    assert!(
        component.linear_chunked,
        "the helper path records the chunker it actually used"
    );
}

/// A `.txt` that is its own UTF-8 text is cut from the file by both paths, so the blob records the
/// prose chunker rather than the linear one.
#[test]
fn a_utf8_text_document_records_the_prose_chunker() {
    let doc = through_component("notes.txt", "text/plain");
    assert!(
        !doc.linear_chunked,
        "a UTF-8 text file is chunked by the source chunker, not linearly"
    );
}
