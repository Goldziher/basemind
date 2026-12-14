//! The document pass's component seam: an installed extractor is asked first, its text is what the
//! blob holds, and one document's failure degrades that document without stopping the pass.

use std::path::Path;
use std::sync::Mutex;

use crate::config::{DocumentsConfig, ResourcesConfig};
use crate::extract::doc::DocBlobs;
use crate::extract::doc_seam::{DocumentChunk, DocumentExtractor, DocumentInput, DocumentOutcome, ExtractedDocument};
use crate::hashing;
use crate::scanner::EmbedMode;
use crate::scanner_docs::extract_and_persist_doc;
use crate::scanner_file::read_working_tree;
use crate::scanner_filter::Filters;
use crate::store::Store;

/// A document with one chunk, as a helper answers it.
fn stub(text: &str) -> ExtractedDocument {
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
                    _ => DocumentOutcome::Extracted(stub("typed by the helper\n")),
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
    // ~keep Every fixture in this file has distinct bytes. The blob store is content-addressed under a
    // ~keep process-global isolated cache, and cargo runs these tests in parallel: two files with the
    // ~keep same bytes are one blob, written and read by two tests at once.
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
    std::fs::write(dir.path().join("notes.txt"), b"the built-in text, unhelped\n").expect("write");
    let store = Store::open(dir.path(), crate::store::VIEW_WORKING).expect("open");
    assert!(store.document_extractor().is_none(), "no host installed in a unit test");
    let documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let filters = filters_for(documents.clone());
    let (content, degraded) = extract(dir.path(), &store, "notes.txt", &documents, &filters);
    assert_eq!(content, "the built-in text, unhelped\n");
    assert!(!degraded);
}

/// A drive begins the helper's pass once, so a verify that failed before the component was installed
/// is attempted again by the next pass rather than reported missing for the store's life.
#[test]
fn a_drive_begins_the_helpers_pass() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Passes(std::sync::Arc<AtomicUsize>);

    impl DocumentExtractor for Passes {
        fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
            files
                .iter()
                .map(|_| DocumentOutcome::Declined("not this fake's question".to_owned()))
                .collect()
        }

        fn begin_pass(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let mut config = crate::config::ConfigV1::with_defaults();
    config.documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let filters = Filters::build(&config, Vec::new(), crate::scanner_vectors::test_retrieval()).expect("filters");
    let passes = std::sync::Arc::new(AtomicUsize::new(0));
    let mut store = Store::open(root, crate::store::VIEW_WORKING)
        .expect("open")
        .with_document_extractor(std::sync::Arc::new(Passes(std::sync::Arc::clone(&passes))));
    let source = crate::scanner::ScanSource::WorkingTree;
    let scope = crate::scanner_flush::derive_scope(root, &source);
    let cancel = crate::scanner::ScanCancel::new();
    let drive = crate::scanner_drive::ScanDrive {
        root,
        filters: &filters,
        source: &source,
        config: &config,
        scope: &scope,
        embed: EmbedMode::Deferred,
        cancel: &cancel,
        warmer: None,
    };
    let mut stats = crate::scanner::ScanStats::default();
    let mut observer = crate::scanner_drive::CollectObserver::new();
    crate::scanner_drive::drive_scan(&drive, &[], &mut store, &mut stats, &mut observer).expect("a drive");

    assert_eq!(
        passes.load(Ordering::Relaxed),
        1,
        "the drive starts the helper's pass, so a failed verify is not remembered for the store's life"
    );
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

