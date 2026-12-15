//! A documents helper that fails one document (a crash in the extraction stack, including OCR)
//! costs that document only, and the scan completes with its siblings indexed (#855).

use crate::extract::doc_seam::{DocumentChunk, DocumentExtractor, DocumentInput, DocumentOutcome, ExtractedDocument};
use crate::scan_retrieval::Retrieval;
use crate::scanner::EmbedMode;
use crate::store::{Store, VIEW_WORKING};

/// This build's document lane; `Retrieval::none()` still stores the doc entry in the component lane.
fn retrieval() -> Retrieval {
    #[cfg(feature = "intelligence")]
    {
        crate::scanner_vectors::test_retrieval()
    }
    #[cfg(not(feature = "intelligence"))]
    {
        Retrieval::none()
    }
}

struct Failing;

fn stub() -> ExtractedDocument {
    let text = "extracted by the helper\n";
    ExtractedDocument {
        chunks: vec![DocumentChunk {
            text: text.to_owned(),
            source: None,
            byte_start: 0,
            byte_end: u32::try_from(text.len()).expect("a stub fits a u32"),
            line_start: Some(1),
            line_end: Some(1),
            section: Vec::new(),
            page_start: None,
            page_end: None,
        }],
        text: text.to_owned(),
        keywords: Vec::new(),
        entities: Vec::new(),
        summary: None,
        detected_languages: Vec::new(),
        languages: Vec::new(),
        pages: 0,
        ocr_pages: 0,
        warnings: Vec::new(),
    }
}

impl DocumentExtractor for Failing {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|file| {
                if file.path == "broken.txt" {
                    DocumentOutcome::Failed("the helper crashed on this document".to_owned())
                } else {
                    DocumentOutcome::Extracted(stub())
                }
            })
            .collect()
    }
}

#[test]
fn a_failed_document_does_not_stop_the_scan_or_its_siblings() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("basemind.toml"), "[scan]\n").expect("write config");
    std::fs::write(root.join("good.txt"), b"the good document\n").expect("write good");
    std::fs::write(root.join("broken.txt"), b"the document the helper fails on\n").expect("write broken");
    let mut config = crate::config::ConfigV1::with_defaults();
    config.documents.enabled = true;
    config.documents.embed = false;
    let mut store = Store::open(root, VIEW_WORKING)
        .expect("open")
        .with_document_extractor(std::sync::Arc::new(Failing));
    let report = crate::scanner::scan(
        root,
        &mut store,
        &config,
        crate::scanner::ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval(),
    )
    .expect("a failing document must not fail the scan");
    assert!(
        store.lookup_doc("good.txt").is_some(),
        "the sibling document is indexed"
    );
    #[cfg(not(all(feature = "documents", feature = "intelligence")))]
    {
        assert!(
            store.lookup_doc("broken.txt").is_none(),
            "the component lane has no built-in extractor to fall back to"
        );
        assert_eq!(report.stats.extract_failed, 1, "{:?}", report.stats);
    }
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    {
        assert!(
            store.lookup_doc("broken.txt").is_some(),
            "the in-core build falls back to its built-in extractor"
        );
        assert!(report.stats.docs_degraded >= 1, "{:?}", report.stats);
    }
}
