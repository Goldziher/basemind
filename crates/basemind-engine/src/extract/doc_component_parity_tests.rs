//! The `documents` component and the core's own extractor agree on what the formats they share say.
//!
//! The component answers text; the core cuts it. So the contract has two halves, and each has its
//! own assertion: the text is byte-identical to the core's own extraction, and a plain-text document
//! — the one format the core cuts from the file itself — comes out chunk-for-chunk identical
//! whichever side extracted it.

use std::path::{Path, PathBuf};

use basemind_component_documents::{Format, extract as component_extract};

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
    let ComponentDoc::Extracted(doc) = extract_with_component(&path, name, mime_type, &config(), &Component) else {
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
