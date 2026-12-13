//! The ungated document lane (ADR-0064, #855): a scan with a `documents` component installed
//! indexes documents without the document tier, and `docs_search` answers them by keyword.
//!
//! These run only in a build without `documents`: there the gated lane is absent and this one is the
//! only path, so a pass here proves the slim core reads documents at all.

#![cfg(not(feature = "documents"))]

use std::path::Path;
use std::sync::Arc;

use crate::config::{ConfigV1, DocumentsConfig};
use crate::engine::types::search::DocsSearchParams;
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::extract::doc_record::FileMapDoc;
use crate::extract::doc_seam::{DocumentChunk, DocumentExtractor, DocumentInput, DocumentOutcome, ExtractedDocument};
use crate::scanner::{EmbedMode, ScanSource};
use crate::store::{Store, VIEW_WORKING};

/// A document as the fake helper answers it: one chunk carrying `text`.
fn answer(text: &str) -> ExtractedDocument {
    ExtractedDocument {
        chunks: vec![DocumentChunk {
            text: text.to_owned(),
            source: None,
            byte_start: 0,
            byte_end: u32::try_from(text.len()).expect("a stub fits a u32"),
            line_start: Some(1),
            line_end: Some(1),
            section: vec!["Guide".to_string()],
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

/// A helper that types every document it is shown: the scan must be the thing that decided the file
/// was a document, not the fake.
struct Typed;

impl DocumentExtractor for Typed {
    fn extract(&self, files: &[DocumentInput<'_>]) -> Vec<DocumentOutcome> {
        files
            .iter()
            .map(|_| DocumentOutcome::Extracted(answer("The zephyr protocol is the transport.\n")))
            .collect()
    }
}

/// A workspace over `store`, as the engine's own tests build one.
fn workspace(store: Store, root: &Path) -> Workspace {
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(ConfigV1::with_defaults()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

/// A `docs_search` of `query`, with the defaults the tool applies.
fn params(query: &str) -> DocsSearchParams {
    DocsSearchParams {
        query: query.to_string(),
        mime_type: None,
        format: None,
        path: None,
        keywords: None,
        entity: None,
        limit: None,
        cursor: None,
        max_tokens: None,
        per_doc: None,
        context: None,
    }
}

/// An installed helper is enough: the walk recognises `guide.md` as a document, the helper's chunks
/// are stored as the blob and a `DocEntry`, and the keyword lane finds the document by a term in one.
#[test]
fn a_scan_with_an_installed_extractor_indexes_a_document_and_finds_it_by_keyword() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("guide.md"), b"# Guide\n\nThe zephyr protocol.\n").expect("write");
    let mut config = ConfigV1::with_defaults();
    config.documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let mut store = Store::open(dir.path(), VIEW_WORKING)
        .expect("open")
        .with_document_extractor(Arc::new(Typed));
    let report = crate::scanner::scan(
        dir.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::retrieval_wiring::backend(),
    )
    .expect("scan");

    assert_eq!(report.stats.docs_indexed, 1, "the helper's document is indexed");
    let entry = store.lookup_doc("guide.md").cloned().expect("a DocEntry");
    assert!(
        store.doc_blob_present(&entry.hash_hex),
        "the lane writes the .doc.msgpack blob the entry names"
    );
    let doc = store
        .read_doc_blob_by_hex(&entry.hash_hex, |doc: &FileMapDoc| doc.schema_ver)
        .expect("read the blob")
        .expect("the blob decodes");
    assert_eq!(doc.mime_type, "text/markdown", "the ungated detector typed the file");
    assert!(
        doc.chunks.iter().any(|chunk| chunk.text.contains("zephyr")),
        "the helper's chunks are what the blob holds"
    );

    let ws = workspace(store, dir.path());
    let answer = ws
        .docs_search(params("zephyr"), &|| false)
        .expect("docs_search answers");
    let hit = answer.page.hits.first().expect("the indexed document is found");
    assert_eq!(hit.path, "guide.md");
    assert!(hit.text.contains("zephyr"), "{}", hit.text);
    assert_eq!(answer.page.lanes_ran, vec!["lexical".to_string()]);
    assert_eq!(
        answer.page.lanes_unavailable.first().map(|lane| lane.lane.as_str()),
        Some("vector"),
        "the semantic lane is named as unavailable"
    );
    let notice = answer.page.notice.as_deref().unwrap_or_default();
    assert!(
        notice.contains("semantic ranking"),
        "the answer says what semantic ranking needs: {notice}"
    );
}

/// With no helper installed nothing is admitted, and the tool still answers: an empty page with the
/// keyword-only notice, never a "feature missing" error.
#[test]
fn without_an_extractor_docs_search_answers_a_notice_and_no_documents() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("main.rs"), "pub fn main() {}\n").expect("write");
    let mut config = ConfigV1::with_defaults();
    config.documents = DocumentsConfig {
        embed: false,
        ..DocumentsConfig::default()
    };
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    let report = crate::scanner::scan(
        dir.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::retrieval_wiring::backend(),
    )
    .expect("scan");
    assert_eq!(report.stats.docs_indexed, 0, "no helper, no document");
    assert!(store.index.doc_files.is_empty());

    let ws = workspace(store, dir.path());
    let answer = ws
        .docs_search(params("zephyr"), &|| false)
        .expect("docs_search answers without the document tier");
    assert!(answer.page.hits.is_empty());
    assert!(
        answer
            .page
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("keyword only")),
        "{:?}",
        answer.page.notice
    );
}

/// A filter whose extractor is off can never match, so it is refused with the setting to change —
/// exactly as the gated lane refuses it. An empty page would read as "no such documents".
#[test]
fn a_filter_that_can_never_match_is_refused() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    let ws = workspace(store, dir.path());

    let keywords = ws
        .docs_search(
            DocsSearchParams {
                keywords: Some("zephyr".to_string()),
                ..params("anything")
            },
            &|| false,
        )
        .expect_err("a keywords filter with extraction off is refused");
    assert!(
        keywords.to_string().contains("[documents.keywords] enabled = true"),
        "the refusal names the setting: {keywords}"
    );

    let entity = ws
        .docs_search(
            DocsSearchParams {
                entity: Some("PERSON".to_string()),
                ..params("anything")
            },
            &|| false,
        )
        .expect_err("an entity filter with extraction off is refused");
    assert!(
        entity.to_string().contains("[documents.ner] enabled = true"),
        "the refusal names the setting: {entity}"
    );
}
