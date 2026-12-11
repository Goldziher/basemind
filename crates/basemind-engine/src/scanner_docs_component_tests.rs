//! The document pass's component seam: an installed extractor is asked first, its text is what the
//! blob holds, and one document's failure degrades that document without stopping the pass.

use std::path::Path;
use std::sync::Mutex;

use crate::config::{DocumentsConfig, ResourcesConfig};
use crate::extract::doc::DocBlobs;
use crate::extract::doc_seam::{DocumentExtractor, DocumentInput, DocumentOutcome, DocumentText};
use crate::hashing;
use crate::scanner::EmbedMode;
use crate::scanner_docs::extract_and_persist_doc;
use crate::scanner_file::read_working_tree;
use crate::scanner_filter::Filters;
use crate::store::Store;

/// The answer a fake gives for one path, and what it was asked.
#[derive(Default)]
struct Fake {
    seen: Mutex<Vec<String>>,
}

impl DocumentExtractor for Fake {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|file| {
                self.seen.lock().expect("the fake's log").push(file.path.to_owned());
                match file.path {
                    "declined.txt" => DocumentOutcome::Declined("the fake does not cover it".to_owned()),
                    "bad.txt" => DocumentOutcome::Failed("the fake could not read it".to_owned()),
                    _ => DocumentOutcome::Extracted(DocumentText {
                        text: "typed by the helper\n".to_owned(),
                        pages: 0,
                        ocr_pages: 0,
                        warnings: Vec::new(),
                    }),
                }
            })
            .collect()
    }
}

fn filters_for(documents: DocumentsConfig) -> Filters {
    let mut config = crate::config::default_for_root(Path::new("."));
    config.documents = documents;
    Filters::build(&config, Vec::new(), crate::scanner_vectors::test_retrieval()).expect("build filters")
}

/// Extract one file through `store`, returning its persisted content and the batch's degradation
/// flag.
fn extract(dir: &Path, store: &Store, rel: &str, documents: &DocumentsConfig, filters: &Filters) -> (String, bool) {
    let abs = dir.join(rel);
    let (bytes, size, mtime) = read_working_tree(dir, rel, 1 << 20, false).expect("read the fixture");
    let hash = hashing::hash_bytes(&bytes);
    let hex_buf = hashing::hex_buf(&hash);
    let hex = hashing::hex_str(&hex_buf);
    let batch = extract_and_persist_doc(
        store,
        rel,
        &abs,
        &hash,
        (size, mtime),
        "text/plain",
        documents,
        &ResourcesConfig::default(),
        filters,
        EmbedMode::Inline,
    )
    .expect("the document extracts")
    .expect("a document batch");
    let doc = store
        .read_doc_by_hex(hex)
        .expect("read the blob")
        .expect("the blob was written");
    (doc.content, batch.degraded)
}

#[test]
fn an_installed_extractor_answers_first_and_a_failure_degrades_only_its_document() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("good.txt"), b"built in\n").expect("write good");
    std::fs::write(dir.path().join("bad.txt"), b"the built-in text\n").expect("write bad");
    std::fs::write(dir.path().join("declined.txt"), b"declined by the helper\n").expect("write declined");
    let store = Store::open(dir.path(), crate::store::VIEW_WORKING)
        .expect("open")
        .with_document_extractor(std::sync::Arc::new(Fake::default()));
    let documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let filters = filters_for(documents.clone());

    let (content, degraded) = extract(dir.path(), &store, "good.txt", &documents, &filters);
    assert_eq!(
        content, "typed by the helper\n",
        "the helper's text is what the blob holds"
    );
    assert!(!degraded, "an extracted document is not degraded");

    let (content, degraded) = extract(dir.path(), &store, "bad.txt", &documents, &filters);
    assert_eq!(
        content, "the built-in text\n",
        "a failed document falls back to the built-in extractor"
    );
    assert!(degraded, "a failed document counts under docs_degraded");

    let (content, degraded) = extract(dir.path(), &store, "declined.txt", &documents, &filters);
    assert_eq!(
        content, "declined by the helper\n",
        "a decline runs the built-in extractor"
    );
    assert!(!degraded, "a decline is the fallback it asked for, not a failure");
}

#[test]
fn without_an_extractor_the_built_in_path_answers() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("notes.txt"), b"the built-in text\n").expect("write");
    let store = Store::open(dir.path(), crate::store::VIEW_WORKING).expect("open");
    assert!(store.document_extractor().is_none(), "no host installed in a unit test");
    let documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let filters = filters_for(documents.clone());
    let (content, degraded) = extract(dir.path(), &store, "notes.txt", &documents, &filters);
    assert_eq!(content, "the built-in text\n");
    assert!(!degraded);
}

/// The fake saw each path exactly once, so the assertions above prove the seam was consulted rather
/// than the built-in extractor coincidentally agreeing.
#[test]
fn the_seam_was_asked_for_every_document() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("good.txt"), b"one\n").expect("write");
    std::fs::write(dir.path().join("bad.txt"), b"two\n").expect("write");
    let fake = std::sync::Arc::new(Fake::default());
    let store = Store::open(dir.path(), crate::store::VIEW_WORKING)
        .expect("open")
        .with_document_extractor(fake.clone());
    let documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let filters = filters_for(documents.clone());
    extract(dir.path(), &store, "good.txt", &documents, &filters);
    extract(dir.path(), &store, "bad.txt", &documents, &filters);
    assert_eq!(
        *fake.seen.lock().expect("the fake's log"),
        vec!["good.txt".to_string(), "bad.txt".to_string()]
    );
}
