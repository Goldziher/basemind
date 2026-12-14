//! The installed documents helper's `<component>@<version>` tag is part of the document digest, so
//! installing or updating the helper re-extracts the documents it covers (#855).

use crate::extract::doc_seam::{DocumentChunk, DocumentExtractor, DocumentInput, DocumentOutcome, ExtractedDocument};
use crate::scanner::EmbedMode;
use crate::scan_retrieval::Retrieval;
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

/// A fake documents helper that names its component and locked version.
struct Tagged;

fn stub() -> ExtractedDocument {
    let text = "tagged by the helper\n";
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

impl DocumentExtractor for Tagged {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|_| DocumentOutcome::Extracted(stub()))
            .collect()
    }

    fn engine_tag(&self) -> Option<String> {
        Some("documents@0.36.0".to_owned())
    }
}

/// The tag is stamped on a full scan and an incremental one.
#[test]
fn a_component_tag_is_stamped_in_the_document_digest() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("basemind.toml"), "[scan]\n").expect("write config");
    std::fs::write(root.join("note.txt"), b"written before the first pass\n").expect("write note");
    let mut config = crate::config::ConfigV1::with_defaults();
    config.documents.enabled = true;
    config.documents.embed = false;
    let mut store = Store::open(root, VIEW_WORKING)
        .expect("open")
        .with_document_extractor(std::sync::Arc::new(Tagged));
    crate::scanner::scan(
        root,
        &mut store,
        &config,
        crate::scanner::ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval(),
    )
    .expect("full scan");
    let entry = store.lookup_doc("note.txt").expect("note indexed");
    assert!(
        entry.config_digest.ends_with("/component=documents@0.36.0"),
        "{}",
        entry.config_digest
    );

    std::fs::write(root.join("second.txt"), b"written before the second pass\n").expect("write second");
    let second = root.join("second.txt");
    crate::scanner::scan_paths(
        root,
        &mut store,
        &config,
        &[second],
        EmbedMode::Inline,
        retrieval(),
    )
    .expect("incremental scan");
    let entry = store.lookup_doc("second.txt").expect("second indexed");
    assert!(
        entry.config_digest.ends_with("/component=documents@0.36.0"),
        "{}",
        entry.config_digest
    );
}
