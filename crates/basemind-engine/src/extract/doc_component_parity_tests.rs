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
use crate::extract::doc_seam::{
    DocumentChunk, DocumentEntity, DocumentExtractor, DocumentInput, DocumentKeyword, DocumentLanguage,
    DocumentOutcome, ExtractedDocument,
};

/// The component behind the seam, calling the library the binary calls.
struct Component;

impl DocumentExtractor for Component {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|file| match component_extract(file.path, file.mime_type, file.bytes) {
                Ok(extracted) => DocumentOutcome::Extracted(ExtractedDocument {
                    text: extracted.text,
                    chunks: extracted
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
                    keywords: extracted
                        .keywords
                        .into_iter()
                        .map(|keyword| DocumentKeyword {
                            term: keyword.term,
                            score: keyword.score,
                            algorithm: keyword.algorithm,
                        })
                        .collect(),
                    entities: extracted
                        .entities
                        .into_iter()
                        .map(|entity| DocumentEntity {
                            text: entity.text,
                            category: entity.category,
                            count: entity.count,
                        })
                        .collect(),
                    summary: extracted.summary,
                    detected_languages: extracted.detected_languages,
                    languages: extracted
                        .languages
                        .into_iter()
                        .map(|language| DocumentLanguage {
                            language: language.language,
                            confidence: language.confidence,
                        })
                        .collect(),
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
                let text = "answered anyway\n".to_owned();
                DocumentOutcome::Extracted(ExtractedDocument {
                    chunks: vec![DocumentChunk {
                        text: text.clone(),
                        source: None,
                        byte_start: 0,
                        byte_end: u32::try_from(text.len()).unwrap_or(u32::MAX),
                        line_start: Some(1),
                        line_end: Some(1),
                        section: Vec::new(),
                        page_start: None,
                        page_end: None,
                    }],
                    text,
                    keywords: Vec::new(),
                    entities: Vec::new(),
                    summary: None,
                    detected_languages: Vec::new(),
                    languages: Vec::new(),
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

/// Every covered fixture with the MIME type the core's detector reports for it: the component's
/// own three, the two text formats no corpus carries, and the corpus's binary documents.
fn covered() -> Vec<(PathBuf, &'static str)> {
    let fixtures = fixtures();
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/eval/docs/corpus");
    let mut cases: Vec<(PathBuf, &'static str)> = [
        ("guide.md", "text/markdown"),
        ("notes.txt", "text/plain"),
        ("analysis.ipynb", "application/x-ipynb+json"),
        ("feed.xml", "application/xml"),
        ("release.mdx", "text/mdx"),
    ]
    .into_iter()
    .map(|(name, mime)| (fixtures.join(name), mime))
    .collect();
    for (relative, mime) in [
        (
            "game/club-handbook.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        ("game/scoring-reference.html", "text/html"),
        ("game/tournament-reminder.eml", "message/rfc822"),
        ("game/rulebook-appendix.pdf", "application/pdf"),
        ("satellite/mission-overview.pdf", "application/pdf"),
        ("utility/flood-response.pdf", "application/pdf"),
    ] {
        cases.push((corpus.join(relative), mime));
    }
    cases
}

/// Extraction only: no vectors, so the comparison is of text and chunk boundaries.
fn config() -> DocConfig {
    DocConfig {
        embed: false,
        embedding_preset: None,
        ..DocConfig::default()
    }
}

/// Whether the core keeps page ranges for `mime`, which the helper's answer must match.
fn paged(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    mime == "application/pdf"
        || mime.contains("officedocument")
        || mime.contains("opendocument")
        || mime.contains("msword")
        || mime.contains("ms-excel")
        || mime.contains("ms-powerpoint")
        || mime == "application/rtf"
        || mime == "text/rtf"
}

/// Extract `path` through the seam and return the document it built.
fn through_component(path: &Path, mime_type: &str) -> FileMapDoc {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let ComponentDoc::Extracted(doc) =
        extract_with_component(path, name, mime_type, &config(), &Component).expect("the helper answers")
    else {
        panic!("{name}: the component did not extract the fixture");
    };
    *doc
}

#[test]
fn the_component_extracts_the_same_text_as_the_core() {
    for (path, mime_type) in covered() {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let bytes = std::fs::read(&path).expect("a fixture");
        let component = component_extract(name, mime_type, &bytes).expect("the component extracts");
        let core = extract_doc(&path, Some(mime_type), &config()).expect("the core extracts");
        assert_eq!(component.text, core.content, "{name}: the extracted text differs");
        if paged(mime_type) {
            assert!(component.pages >= 1, "{name}: a paged format reports its pages");
        } else {
            assert_eq!(component.pages, 0, "{name}: only PDF and Office are paged");
        }
        assert_eq!(component.ocr_pages, 0, "{name}: no OCR tier is linked");
        assert_eq!(
            component.warnings, core.processing_warnings,
            "{name}: the warnings differ"
        );
    }
}

/// Every covered format comes out chunk for chunk identical: the helper cuts the text with the
/// core's rules, so a document scanned through a helper stores the blob the built-in path would
/// have written (ADR-0064's parity gate).
#[test]
fn the_helper_and_the_built_in_path_cut_the_same_chunks() {
    for (path, mime_type) in covered() {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let core = extract_doc(&path, Some(mime_type), &config()).expect("the core extracts");
        let component = through_component(&path, mime_type);
        assert_eq!(component.content, core.content, "{name}: the text differs");
        assert_eq!(component.chunks, core.chunks, "{name}: the chunks differ");
        assert_eq!(
            component.linear_chunked, core.linear_chunked,
            "{name}: the recorded chunker differs"
        );
    }
}

/// The plain-text format is cut from the file by both sides, so the chunks must match exactly: same
/// texts, same byte spans, same line ranges.
#[test]
fn a_plain_text_document_is_chunked_identically_whichever_side_extracted_it() {
    let path = fixtures().join("notes.txt");
    let core = extract_doc(&path, Some("text/plain"), &config()).expect("the core extracts");
    let component = through_component(&fixtures().join("notes.txt"), "text/plain");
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
    for (path, mime_type) in covered() {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        if Format::of(name) == Format::Text {
            continue;
        }
        let doc = through_component(&path, mime_type);
        assert!(!doc.chunks.is_empty(), "{name}: no chunks");
        let source_len = std::fs::read(&path).expect("a fixture").len();
        let bound = source_len.max(doc.content.len());
        let mut previous_start = 0;
        for chunk in &doc.chunks {
            let start = usize::try_from(chunk.byte_start).expect("a u32");
            let end = usize::try_from(chunk.byte_end).expect("a u32");
            assert!(start <= end, "{name}: a chunk ends before it starts");
            assert!(end <= bound, "{name}: a chunk runs past the text and its source");
            assert!(start >= previous_start, "{name}: the chunks are not in order");
            previous_start = start;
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
            ..crate::config::SummarizationConfig::default()
        },
        ..DocConfig::default()
    };
    let text = extract_doc(&fixtures().join("notes.txt"), Some("text/plain"), &enriched).expect("the core extracts");
    assert!(
        !text.keywords.is_empty(),
        "the fixture is long enough for the keyword post-processor to run"
    );
    for (path, mime_type) in covered() {
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let core = extract_doc(&path, Some(mime_type), &enriched).expect("the core extracts");
        let ComponentDoc::Extracted(component) =
            extract_with_component(&path, name, mime_type, &enriched, &Component).expect("the helper answers")
        else {
            panic!("the component did not extract {name}");
        };
        assert_eq!(component.keywords, core.keywords, "{name}: the keyword rows differ");
        assert_eq!(component.entities, core.entities, "{name}: the entity rows differ");
        match (&component.summary, &core.summary) {
            (Some(component), Some(core)) => {
                assert_eq!(component.text, core.text, "{name}: the summary differs");
                assert_eq!(
                    component.strategy, core.strategy,
                    "{name}: the summary strategy differs"
                );
            }
            (None, None) => {}
            _ => panic!("{name}: one path summarised the fixture and the other did not"),
        }
        assert_eq!(
            component.detected_languages, core.detected_languages,
            "{name}: the detected languages differ"
        );
        // The helper protocol carries the language and confidence but omits the script and proportion.
        assert!(
            component
                .language_confidences
                .iter()
                .map(|language| (&language.language, language.confidence))
                .eq(core
                    .language_confidences
                    .iter()
                    .map(|language| (&language.language, language.confidence))),
            "{name}: the language confidences differ: {:?} vs {:?}",
            component.language_confidences,
            core.language_confidences,
        );
    }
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

/// A document that waited in the admission queues while its pass was preempted (a client wants the
/// store) is deferred before the helper is asked, so the pass stops after the documents in flight.
#[test]
fn a_cancelled_scan_defers_a_document_before_the_helper_is_asked() {
    let path = fixtures().join("notes.txt");
    let cancel = crate::scanner::ScanCancel::new();
    let phase = Arc::new(DocPhase::default());
    phase.begin_cancellable(Duration::from_secs(600), &cancel);
    cancel.cancel();
    let config = DocConfig {
        embed: false,
        phase: Some(phase),
        ..DocConfig::default()
    };
    let helper = Unasked::default();
    let error = match extract_with_component(&path, "notes.txt", "text/plain", &config, &helper) {
        Err(error) => error,
        Ok(_) => panic!("a cancelled scan defers the document"),
    };
    assert!(
        matches!(&error, ExtractError::DocDeferred(reason) if reason.contains("cancelled")),
        "the deferral names the cancel, not the budget: {error}"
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
            let text = "typed by the helper\n".to_owned();
            vec![DocumentOutcome::Extracted(ExtractedDocument {
                chunks: vec![DocumentChunk {
                    text: text.clone(),
                    source: None,
                    byte_start: 0,
                    byte_end: u32::try_from(text.len()).unwrap_or(u32::MAX),
                    line_start: Some(1),
                    line_end: Some(1),
                    section: Vec::new(),
                    page_start: None,
                    page_end: None,
                }],
                text,
                keywords: Vec::new(),
                entities: Vec::new(),
                summary: None,
                detected_languages: Vec::new(),
                languages: Vec::new(),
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
    let doc = through_component(&fixtures().join("notes.txt"), "text/plain");
    assert!(
        !doc.linear_chunked,
        "a UTF-8 text file is chunked by the source chunker, not linearly"
    );
}

/// ADR-0064's parity gate for the stores: the blob the ungated lane writes in a `slim` core is
/// byte-identical to the one the gated lane writes, for every fixture the component answers. Both
/// lanes run here (this build compiles both) over the same configuration, so a difference is a
/// difference the reader would see after switching builds.
#[test]
fn the_ungated_lane_and_the_document_lane_write_the_same_blob() {
    use crate::config::ConfigV1;

    for (fixture, mime_type) in covered() {
        let name = fixture.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        crate::store::init_isolated_cache();
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::copy(&fixture, dir.path().join(name)).expect("copy the fixture");
        let mut config = ConfigV1::with_defaults();
        config.documents = crate::config::DocumentsConfig {
            embed: false,
            ..crate::config::DocumentsConfig::default()
        };
        let filters =
            crate::scanner_filter::Filters::build(&config, Vec::new(), crate::scanner_vectors::test_retrieval())
                .expect("filters");
        let store = crate::store::Store::open(dir.path(), crate::store::VIEW_WORKING)
            .expect("open")
            .with_document_extractor(Arc::new(Component));
        let abs = dir.path().join(name);

        // The ungated lane, as a `slim` core runs it.
        let result = crate::scanner_docs_component::process_doc(
            dir.path(),
            name,
            &filters,
            &store,
            &config,
            crate::scanner::EmbedMode::Deferred,
        );
        // A format the scanner has no language for (XML here) never reaches either lane: the module
        // skips it before a document is admitted, exactly as it skips any other non-code file. The
        // extraction parity above still compares the helper with the core for it.
        if matches!(result.status, crate::scanner::FileStatus::SkippedNoLang) {
            continue;
        }
        assert!(
            matches!(result.status, crate::scanner::FileStatus::DocIndexed { .. }),
            "{name}: the ungated lane indexed the fixture, got {:?}",
            result.status
        );
        // The drive applies the result's buffered entry; the lane hands it over rather than writing
        // it, so this test reads it from the result.
        let entry = result.doc_upsert.clone().expect("the ungated lane's DocEntry");
        let ungated = std::fs::read(store.blob_path_doc_hex(&entry.hash_hex)).expect("the ungated blob");

        // Read it again as the gated lane: the same content, through `extract_and_persist_doc`, with
        // the cached blob removed so this is a fresh extraction rather than the reuse branch.
        std::fs::remove_file(store.blob_path_doc_hex(&entry.hash_hex)).expect("remove the blob");
        let (bytes, size, mtime) =
            crate::scanner_file::read_working_tree(dir.path(), name, 1 << 20, false).expect("read the fixture");
        let hash = crate::hashing::hash_bytes(&bytes);
        let hex = crate::hashing::hex(&hash);
        crate::scanner_docs::extract_and_persist_doc(
            &store,
            name,
            &abs,
            &hash,
            (size, mtime),
            mime_type,
            &config.documents,
            &config.resources,
            &filters,
            crate::scanner::EmbedMode::Deferred,
        )
        .expect("the document lane extracts")
        .expect("a document batch");
        let gated = std::fs::read(store.blob_path_doc_hex(&hex)).expect("the gated blob");

        assert_eq!(
            ungated, gated,
            "{name}: the two lanes wrote different .doc.msgpack blobs"
        );
    }
}
