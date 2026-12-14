//! Documents store the entities a `semantic` NER seam answers, in a build without the in-core
//! `documents-ner` tier too (#854).
#![cfg(not(feature = "documents-ner"))]

use std::sync::Arc;

use crate::config::{NerBackend, NerConfig};
use crate::extract::doc_seam::{
    DocumentChunk, DocumentExtractor, DocumentInput, DocumentOutcome, ExtractedDocument,
};
use crate::ner_seam::{NerEntity, NerExtractor};
use crate::scan_retrieval::Retrieval;
use crate::scanner::EmbedMode;
use crate::store::{Store, VIEW_WORKING};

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

struct Documents;

impl DocumentExtractor for Documents {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|_| {
                let text = "Ada Lovelace works at Acme.\n";
                DocumentOutcome::Extracted(ExtractedDocument {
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
                    ..ExtractedDocument::default()
                })
            })
            .collect()
    }
}

struct Entities;

impl NerExtractor for Entities {
    fn extract_entities(&self, text: &str, _config: &NerConfig) -> Result<Vec<NerEntity>, String> {
        let start = u32::try_from(text.find("Ada Lovelace").expect("the fixture has the mention")).expect("a u32");
        Ok(vec![NerEntity {
            text: "Ada Lovelace".to_owned(),
            category: "person".to_owned(),
            start,
            end: start + 12,
            confidence: Some(0.8),
        }])
    }
}

#[test]
fn a_scan_stores_the_entities_the_ner_seam_answers() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("basemind.toml"), "[scan]\n").expect("write config");
    std::fs::write(root.join("note.txt"), b"Ada Lovelace works at Acme.\n").expect("write note");
    let mut config = crate::config::ConfigV1::with_defaults();
    config.documents.enabled = true;
    config.documents.embed = false;
    config.documents.ner = NerConfig {
        enabled: true,
        backend: NerBackend::Onnx,
        ..NerConfig::default()
    };
    let mut store = Store::open(root, VIEW_WORKING)
        .expect("open")
        .with_document_extractor(Arc::new(Documents))
        .with_ner_extractor(Arc::new(Entities));
    crate::scanner::scan(
        root,
        &mut store,
        &config,
        crate::scanner::ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval(),
    )
    .expect("scan");
    let entry = store.lookup_doc("note.txt").expect("note indexed");
    let doc = store
        .read_doc_blob_by_hex::<crate::extract::doc_record::FileMapDoc>(&entry.hash_hex, |doc| {
            doc.schema_ver
        })
        .expect("read blob")
        .expect("blob written");
    assert_eq!(doc.entities.len(), 1, "{:?}", doc.entities);
    assert_eq!(doc.entities[0].text, "Ada Lovelace");
    assert_eq!(doc.entities[0].category, "person");
    assert_eq!((doc.entities[0].start, doc.entities[0].end), (0, 12));
}
