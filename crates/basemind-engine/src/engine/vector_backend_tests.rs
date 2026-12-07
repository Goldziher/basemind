//! A host-built retrieval stack answers the three searches with no LanceDB directory created, and
//! the two backends rank the same rows the same way.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::ConfigV1;
use crate::engine::types::memory::{
    MemoryDeleteParams, MemoryPutParams, MemorySearchAnswer, MemorySearchToolParams, Visibility,
};
use crate::engine::types::search::{CodeSearchParams, DocsSearchParams};
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::scan_retrieval::{Embedder, EmbedderSpec, Retrieval, RetrievalError};
use crate::scanner::{EmbedMode, ScanSource};
use crate::store::Store;
use crate::vector_backend::{Collection, RowKey, VectorBackend, VectorCapabilities, VectorNamespace};
use crate::vector_backend_memory::MemoryBackend;

const BODY_A: &str = "/// Retry a failed upload with exponential backoff.\npub fn retry_upload(attempts: u32) -> u32 {\n    \
                      attempts * 2\n}\n";
const BODY_B: &str = "/// An unrelated helper.\npub fn unrelated() -> u32 {\n    7\n}\n";
const GUIDE: &str = "# Upload guide\n\nRetry a failed upload before giving up.\n";

/// A deterministic embedder: a text with "retry"/"upload"/"guide" lands near a query that has the
/// same words, so both backends rank the matching row first.
struct Fixed;

impl Embedder for Fixed {
    fn dim(&self, _spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        Ok(4)
    }

    fn model_id(&self, _spec: &EmbedderSpec<'_>) -> String {
        "fixed".to_string()
    }

    fn embed_batch(&self, _spec: &EmbedderSpec<'_>, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        Ok(texts
            .iter()
            .map(|text| {
                let text = text.to_ascii_lowercase();
                vec![
                    f32::from(text.contains("retry")),
                    f32::from(text.contains("guide")),
                    f32::from(text.contains("upload")),
                    0.25,
                ]
            })
            .collect())
    }
}

/// `Fixed`, plus how many times the scan asked it to embed and how many texts it saw. The host
/// code-row writer must read the sidecar's vectors, never embed the chunks a second time.
#[derive(Default)]
struct Counting {
    calls: AtomicUsize,
    texts: AtomicUsize,
}

impl Embedder for Counting {
    fn dim(&self, spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        Fixed.dim(spec)
    }

    fn model_id(&self, spec: &EmbedderSpec<'_>) -> String {
        Fixed.model_id(spec)
    }

    fn embed_batch(&self, spec: &EmbedderSpec<'_>, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.texts.fetch_add(texts.len(), Ordering::Relaxed);
        Fixed.embed_batch(spec, texts)
    }
}

/// A fixture whose content carries `tag`: the blob store is content-addressed and shared by every
/// test in this process, so identical bytes would let one test's blob and digest settle another's.
fn fixture(tag: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("lib.rs"), format!("{BODY_A}// {tag}\n")).expect("write code");
    std::fs::write(root.path().join("other.rs"), format!("{BODY_B}// {tag}\n")).expect("write other code");
    std::fs::write(root.path().join("guide.md"), format!("{GUIDE}\n{tag}\n")).expect("write document");
    root
}

fn config() -> ConfigV1 {
    let mut config = ConfigV1::with_defaults();
    config.code_search.embed = true;
    // The host lane extracts without the local model and vectors at flush.
    config.documents.embed = true;
    config
}

fn host() -> (tempfile::TempDir, Workspace, Arc<MemoryBackend>) {
    crate::store::init_isolated_cache();
    let root = fixture("host");
    let backend = Arc::new(MemoryBackend::new().with_capabilities(VectorCapabilities {
        lexical: true,
        host_collected: false,
    }));
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed)).backend(backend.clone());
    let workspace = scan_into(root.path(), &retrieval, &config());
    (root, workspace, backend)
}

/// Scan `root` through `retrieval` and serve the store with it.
fn scan_into(root: &std::path::Path, retrieval: &Retrieval, config: &ConfigV1) -> Workspace {
    let mut store = Store::open(root, crate::store::VIEW_WORKING).expect("open store");
    crate::scanner::scan(
        root,
        &mut store,
        config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval.clone(),
    )
    .expect("scan");
    serve(store, root, config, retrieval)
}

fn serve(store: Store, root: &std::path::Path, config: &ConfigV1, retrieval: &Retrieval) -> Workspace {
    let workspace = Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(config.clone()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        OpenOptions {
            read_only: true,
            ..OpenOptions::default()
        },
    );
    workspace.set_retrieval(retrieval.clone());
    workspace
}

fn code(params: serde_json::Value) -> CodeSearchParams {
    serde_json::from_value(params).expect("code_search params")
}

fn docs(params: serde_json::Value) -> DocsSearchParams {
    serde_json::from_value(params).expect("docs_search params")
}

fn doc_key_of(store: &Store, path: &str) -> String {
    let entry = store
        .lookup_doc(path)
        .unwrap_or_else(|| panic!("{path} is not tracked"));
    crate::lance::docs::doc_key(&entry.hash_hex, &entry.config_digest)
}

fn backend_with(capabilities: VectorCapabilities) -> Arc<MemoryBackend> {
    Arc::new(MemoryBackend::new().with_capabilities(capabilities))
}

/// The document keys whose chunks the backend holds.
fn documents_held(backend: &MemoryBackend, ns: &VectorNamespace) -> std::collections::HashSet<String> {
    backend
        .rows(ns, Collection::Documents)
        .into_iter()
        .filter_map(|row| row.parent)
        .collect()
}

#[test]
fn a_host_backend_answers_every_search_without_creating_a_lance_directory() {
    let (root, workspace, backend) = host();
    let group = crate::workspace_id::GroupId::from_root(root.path());
    let ns = workspace.vector_namespace().expect("namespace");

    // The scan wrote its code chunks to the host backend under the same namespace a search reads.
    let code = workspace
        .code_search(
            code(serde_json::json!({"query": "retry upload", "lane": "semantic"})),
            &|| false,
        )
        .expect("code_search answers");
    assert!(
        code.ranking.lanes_unavailable.is_empty(),
        "the semantic lane ran: {:?}",
        code.ranking.lanes_unavailable
    );
    assert_eq!(code.ranking.lanes_ran, ["vector"]);
    let top = code.ranking.hits.first().expect("the scan's code rows answer");
    assert!(top.chunk_id.contains(':'), "a real chunk id: {}", top.chunk_id);
    assert_eq!(top.path, "lib.rs");
    assert!(
        backend
            .present(&ns, Collection::Code, &[RowKey(top.chunk_id.clone())])
            .expect("present")
            .len()
            == 1,
        "the chunk id is a row the backend holds"
    );

    let docs = workspace
        .docs_search(docs(serde_json::json!({"query": "upload guide"})), &|| false)
        .expect("docs_search answers");
    let doc = docs.page.hits.first().expect("the document lane answers");
    assert_eq!(doc.path, "guide.md");
    assert!(doc.text.to_ascii_lowercase().contains("upload"));
    assert!(
        docs.page.lanes_unavailable.is_empty(),
        "both document lanes ran: {:?}",
        docs.page.lanes_unavailable
    );

    workspace
        .memory_put(MemoryPutParams {
            key: "upload-notes".to_string(),
            value: "retry a failed upload".to_string(),
            tags: None,
            embed: true,
            visibility: Default::default(),
        })
        .expect("memory save");
    let MemorySearchAnswer::Search(found) = workspace
        .memory_search(serde_json::from_value(serde_json::json!({"query": "upload"})).expect("memory params"))
        .expect("memory_search answers")
    else {
        panic!("a query answers with hits");
    };
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].key, "upload-notes");

    let data = crate::data_root::DataRoot::current();
    assert!(
        !data
            .group_index_dir_of(&group)
            .join(crate::store_layout::GROUP_CODE_LANCE_DIR)
            .exists(),
        "no code-lance directory"
    );
    assert!(
        !data
            .group_index_dir_of(&group)
            .join(crate::store_layout::GROUP_LANCE_DIR)
            .exists(),
        "no lance directory"
    );
    assert!(
        !data.memory_vectors_dir_of(&group).exists(),
        "no memory.lance directory"
    );
}

/// The host lane settles its document debts and rewrites the entry so a second pass neither
/// extracts nor re-embeds the document again.
#[test]
fn a_host_backend_settles_its_documents_and_the_second_pass_reuses_the_blob() {
    crate::store::init_isolated_cache();
    let root = fixture("twice");
    let config = config();
    let backend = backend_with(VectorCapabilities {
        lexical: true,
        host_collected: false,
    });
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed)).backend(backend.clone());
    let mut store = Store::open(root.path(), crate::store::VIEW_WORKING).expect("open store");
    let first = crate::scanner::scan(
        root.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval.clone(),
    )
    .expect("first scan");
    assert!(
        store.pending_vectors.docs().is_empty(),
        "the first scan settles its document rows"
    );
    assert!(first.stats.docs_indexed > 0, "the document was extracted");

    let writes_before = backend.upserted().len();
    let second = crate::scanner::scan(
        root.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval.clone(),
    )
    .expect("second scan");
    let document_writes: Vec<_> = backend.upserted()[writes_before..]
        .iter()
        .filter(|(collection, _)| *collection == Collection::Documents)
        .cloned()
        .collect();
    assert!(
        document_writes.is_empty(),
        "present names a document by its parent: the unchanged pass rewrites no row"
    );
    assert!(
        store.pending_vectors.docs().is_empty(),
        "nothing stays owed after the second scan"
    );
    assert_eq!(
        second.stats.docs_indexed, second.stats.reused_doc_extraction,
        "the second pass does not extract the document again"
    );
    let workspace = serve(store, root.path(), &config, &retrieval);
    let docs = workspace
        .docs_search(docs(serde_json::json!({"query": "upload guide"})), &|| false)
        .expect("docs_search answers after the second scan");
    assert!(!docs.page.hits.is_empty(), "the reused rows still answer");
}

/// A host embedder whose dimension the first scan cannot name must not hide the document forever.
/// The entry records the attempt (so the file is not re-extracted every pass), and the next scan —
/// with a working embedder — writes its rows from the stored blob.
#[test]
fn a_document_whose_first_host_embedding_failed_is_written_by_the_next_scan() {
    struct Broken;

    impl Embedder for Broken {
        fn dim(&self, _spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
            Err(RetrievalError::ModelUnavailable("no host model".to_string()))
        }

        fn model_id(&self, _spec: &EmbedderSpec<'_>) -> String {
            "broken".to_string()
        }

        fn embed_batch(&self, _spec: &EmbedderSpec<'_>, _texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
            Err(RetrievalError::ModelUnavailable("no host model".to_string()))
        }
    }

    crate::store::init_isolated_cache();
    let root = fixture("recover");
    let config = config();
    let backend = backend_with(VectorCapabilities {
        lexical: true,
        host_collected: false,
    });
    let mut store = Store::open(root.path(), crate::store::VIEW_WORKING).expect("open store");
    let broken = Retrieval::none().embedder(Arc::new(Broken)).backend(backend.clone());
    crate::scanner::scan(
        root.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        broken,
    )
    .expect("first scan");
    let ns = crate::scan_retrieval::backend_vectors::host_namespace(&store, &config, &Fixed, None).expect("namespace");
    let key = doc_key_of(&store, "guide.md");
    assert!(
        !documents_held(&backend, &ns).contains(&key),
        "the first pass could not vector the document"
    );

    let working = Retrieval::none().embedder(Arc::new(Fixed)).backend(backend.clone());
    let second = crate::scanner::scan(
        root.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        working.clone(),
    )
    .expect("second scan");
    assert!(
        documents_held(&backend, &ns).contains(&key),
        "the second pass writes the owed document's rows"
    );
    assert_eq!(
        second.stats.docs_indexed, second.stats.reused_doc_extraction,
        "the second pass recovered from the stored blob, without re-extracting"
    );
    let entry = store.lookup_doc("guide.md").expect("tracked");
    assert!(
        entry.embedded && entry.embed_attempted,
        "the recovered document is recorded as settled: a later scan reuses it and pays nothing"
    );
    let workspace = serve(store, root.path(), &config, &working);
    let docs = workspace
        .docs_search(docs(serde_json::json!({"query": "upload guide"})), &|| false)
        .expect("docs_search answers after recovery");
    assert!(!docs.page.hits.is_empty(), "the recovered rows answer");
}

/// A partition set after `backend()` still names the namespace the scan writes: the builder order
/// must not split the writes from the searches.
#[test]
fn a_partition_set_after_the_backend_names_the_namespace_the_scan_writes() {
    crate::store::init_isolated_cache();
    let root = fixture("partition");
    let backend = Arc::new(MemoryBackend::new().with_capabilities(VectorCapabilities {
        lexical: true,
        host_collected: false,
    }));
    let retrieval = Retrieval::none()
        .embedder(Arc::new(Fixed))
        .backend(backend.clone())
        .partition("host-partition".to_string());
    let workspace = scan_into(root.path(), &retrieval, &config());
    let ns = workspace.vector_namespace().expect("namespace");
    assert_eq!(ns.partition, "host-partition");
    assert!(
        !backend.rows(&ns, Collection::Code).is_empty(),
        "the scan's code rows landed in the partition it names"
    );
}

/// Deleting a note and clearing the group reach the host backend: the local purge walks
/// `memory.lance/` directories that a host does not have.
#[test]
fn a_host_backend_drops_a_deleted_note_and_clears_the_group() {
    let (_root, workspace, backend) = host();
    let ns = workspace.vector_namespace().expect("namespace");
    for key in ["kept", "gone"] {
        workspace
            .memory_put(MemoryPutParams {
                key: key.to_string(),
                value: "retry a failed upload".to_string(),
                tags: None,
                embed: true,
                visibility: Visibility::Group,
            })
            .expect("save");
    }
    let rows = || backend.rows(&ns, Collection::Memory).len();
    assert_eq!(rows(), 2, "both notes wrote a row");

    workspace
        .memory_delete_note(MemoryDeleteParams {
            key: "gone".to_string(),
            visibility: Visibility::Group,
        })
        .expect("delete");
    assert_eq!(rows(), 1, "the deleted note's row went");

    workspace.memory_clear_group().expect("clear");
    assert_eq!(rows(), 0, "the clear removed every row");
}

/// With `[documents] embed = false` the host writes no document rows, and `docs_search` names the
/// vector lane unavailable instead of returning an empty answer that reads as "no match".
#[test]
fn embeddings_off_writes_no_document_rows_and_docs_search_names_the_lane() {
    crate::store::init_isolated_cache();
    let root = fixture("off");
    let mut config = config();
    config.documents.embed = false;
    let backend = backend_with(VectorCapabilities {
        lexical: true,
        host_collected: false,
    });
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed)).backend(backend.clone());
    let workspace = scan_into(root.path(), &retrieval, &config);
    let ns = workspace.vector_namespace().expect("namespace");
    let key = doc_key_of(&workspace.store_read(), "guide.md");
    assert!(
        !documents_held(&backend, &ns).contains(&key),
        "no document rows with embeddings off"
    );
    let docs = workspace
        .docs_search(docs(serde_json::json!({"query": "upload guide"})), &|| false)
        .expect("docs_search answers");
    assert!(
        docs.page.lanes_unavailable.iter().any(|lane| lane.lane == "vector"),
        "the vector lane is named: {:?}",
        docs.page.lanes_unavailable
    );
}

/// An excluded document and one over the chunk cap are settled without rows; an eligible one is
/// written and its debt is settled.
#[test]
fn excluded_and_over_cap_documents_get_no_host_rows() {
    crate::store::init_isolated_cache();
    let root = fixture("gates");
    std::fs::create_dir_all(root.path().join("docs")).expect("docs dir");
    std::fs::write(
        root.path().join("docs/excluded.md"),
        "# Excluded\n\nA different document that must not be embedded.\n",
    )
    .expect("excluded doc");
    let big = "Retry a failed upload before giving up. ".repeat(80);
    std::fs::write(root.path().join("big.txt"), format!("{big}gates")).expect("big doc");
    let mut config = config();
    config.documents.embed_exclude = vec!["docs/**".to_string()];
    config.documents.max_chunks_per_document = 1;
    config.documents.max_characters = 100;
    let backend = backend_with(VectorCapabilities {
        lexical: true,
        host_collected: false,
    });
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed)).backend(backend.clone());
    let workspace = scan_into(root.path(), &retrieval, &config);
    let store = workspace.store_read();
    let ns = workspace.vector_namespace().expect("namespace");
    let held = documents_held(&backend, &ns);
    for path in ["docs/excluded.md", "big.txt"] {
        let key = doc_key_of(&store, path);
        assert!(!held.contains(&key), "{path} must have no host rows");
    }
    let guide = doc_key_of(&store, "guide.md");
    assert!(held.contains(&guide), "the eligible document's rows are written");
    assert!(store.pending_vectors.docs().is_empty(), "all debts settled");
}

#[test]
fn the_memory_answer_round_trips_through_the_host_backend() {
    let (_root, workspace, _backend) = host();
    workspace
        .memory_put(MemoryPutParams {
            key: "note".to_string(),
            value: "a note about retrying uploads".to_string(),
            tags: Some(vec!["ops".to_string()]),
            embed: true,
            visibility: Default::default(),
        })
        .expect("save");
    let params: MemorySearchToolParams =
        serde_json::from_value(serde_json::json!({"query": "retrying uploads", "tags": ["ops"]})).expect("params");

    let MemorySearchAnswer::Search(found) = workspace.memory_search(params).expect("search") else {
        panic!("a query answers with hits");
    };

    assert_eq!(found.hits.len(), 1, "the note round-trips through the backend");
    assert_eq!(found.hits[0].key, "note");
}

/// The in-memory and LanceDB backends rank the same scan's rows the same way for a fixed-vector
/// embedder, across all three searches.
#[test]
fn both_backends_rank_the_same_hits_in_the_same_order() {
    crate::store::init_isolated_cache();
    let memory_root = fixture("parity");
    let memory_retrieval = Retrieval::none()
        .embedder(Arc::new(Fixed))
        .backend(Arc::new(MemoryBackend::new()));
    let memory = scan_into(memory_root.path(), &memory_retrieval, &config());

    let lance_root = fixture("parity");
    let group = crate::workspace_id::GroupId::from_root(lance_root.path());
    let lance_retrieval =
        Retrieval::none()
            .embedder(Arc::new(Fixed))
            .backend(Arc::new(crate::lance::backend::LanceBackend::for_group(
                group.clone(),
                "fixed",
            )));
    let lance = scan_into(lance_root.path(), &lance_retrieval, &config());

    let query = serde_json::json!({"query": "retry upload", "lane": "semantic"});
    let memory_code = memory.code_search(code(query.clone()), &|| false).expect("memory");
    let lance_code = lance.code_search(code(query), &|| false).expect("lance");
    let memory_ids: Vec<&str> = memory_code.ranking.hits.iter().map(|h| h.chunk_id.as_str()).collect();
    let lance_ids: Vec<&str> = lance_code.ranking.hits.iter().map(|h| h.chunk_id.as_str()).collect();
    assert!(!memory_ids.is_empty(), "the memory backend ranks rows");
    assert_eq!(memory_ids, lance_ids, "code hits in the same order");

    let docs_query = serde_json::json!({"query": "upload guide"});
    let memory_docs = memory.docs_search(docs(docs_query.clone()), &|| false).expect("memory");
    let lance_docs = lance.docs_search(docs(docs_query), &|| false).expect("lance");
    let memory_docs: Vec<(&str, u32)> = memory_docs
        .page
        .hits
        .iter()
        .map(|hit| (hit.chunk.doc.as_str(), hit.chunk.ord))
        .collect();
    let lance_docs: Vec<(&str, u32)> = lance_docs
        .page
        .hits
        .iter()
        .map(|hit| (hit.chunk.doc.as_str(), hit.chunk.ord))
        .collect();
    assert!(!memory_docs.is_empty(), "the document lane ranks rows");
    assert_eq!(memory_docs, lance_docs, "document hits in the same order");

    for workspace in [&memory, &lance] {
        workspace
            .memory_put(MemoryPutParams {
                key: "note".to_string(),
                value: "retry a failed upload".to_string(),
                tags: None,
                embed: true,
                visibility: Default::default(),
            })
            .expect("save");
    }
    let memory_search: MemorySearchToolParams =
        serde_json::from_value(serde_json::json!({"query": "upload"})).expect("params");
    let lance_search: MemorySearchToolParams =
        serde_json::from_value(serde_json::json!({"query": "upload"})).expect("params");
    let MemorySearchAnswer::Search(memory_found) = memory.memory_search(memory_search).expect("memory") else {
        panic!("memory hits");
    };
    let MemorySearchAnswer::Search(lance_found) = lance.memory_search(lance_search).expect("lance") else {
        panic!("lance hits");
    };
    assert_eq!(
        memory_found.hits.iter().map(|hit| hit.key.as_str()).collect::<Vec<_>>(),
        lance_found.hits.iter().map(|hit| hit.key.as_str()).collect::<Vec<_>>(),
        "memory hits in the same order"
    );
}

/// The scan embeds each code chunk once, through the host embedder, and the host writer copies the
/// sidecar's vectors instead of embedding the texts a second time.
#[test]
fn the_host_code_writer_reuses_the_sidecar_vectors() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("lib.rs"), format!("{BODY_A}// counting\n")).expect("write code");
    std::fs::write(root.path().join("other.rs"), format!("{BODY_B}// counting\n")).expect("write other code");
    let mut config = config();
    config.documents.enabled = false;
    let counting = Arc::new(Counting::default());
    let backend = backend_with(VectorCapabilities {
        lexical: true,
        host_collected: false,
    });
    let retrieval = Retrieval::none().embedder(counting.clone()).backend(backend.clone());
    let mut store = Store::open(root.path(), crate::store::VIEW_WORKING).expect("open store");
    crate::scanner::scan(
        root.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        retrieval.clone(),
    )
    .expect("scan");

    let mut expected_texts = 0usize;
    let mut vectors: std::collections::HashMap<String, Vec<f32>> = std::collections::HashMap::new();
    for entry in store.index.files.values() {
        let Some(blob) = store.read_chunks_by_hex(&entry.hash_hex).expect("sidecar") else {
            continue;
        };
        expected_texts += blob.chunks.len();
        assert!(
            blob.embedding_dim > 0 && blob.embeddings.len() == blob.chunks.len(),
            "sidecar vectors: dim {} embeddings {} chunks {}",
            blob.embedding_dim,
            blob.embeddings.len(),
            blob.chunks.len()
        );
        for (chunk, vector) in blob.chunks.iter().zip(blob.embeddings.iter()) {
            vectors.insert(chunk.chunk_id.clone(), vector.clone());
        }
    }
    assert!(expected_texts > 0, "the fixture produced chunks");
    assert_eq!(
        counting.texts.load(Ordering::Relaxed),
        expected_texts,
        "each chunk is embedded once, during extraction only"
    );

    let workspace = serve(store, root.path(), &config, &retrieval);
    let ns = workspace.vector_namespace().expect("namespace");
    let rows = backend.rows(&ns, Collection::Code);
    assert_eq!(rows.len(), vectors.len(), "one row per chunk");
    for row in rows {
        assert_eq!(
            row.vector,
            *vectors.get(&row.key.0).expect("the row's sidecar vector"),
            "the row carries the cache's vector, not a second embedding"
        );
    }
}

/// The note keys a `memory_search` answers with, under `visibility`.
fn memory_hits(workspace: &Workspace, query: &str, visibility: Visibility) -> Vec<String> {
    let params: MemorySearchToolParams = serde_json::from_value(serde_json::json!({
        "query": query,
        "visibility": visibility,
    }))
    .expect("memory params");
    let MemorySearchAnswer::Search(found) = workspace.memory_search(params).expect("memory_search answers") else {
        panic!("a query answers with hits");
    };
    found.hits.into_iter().map(|hit| hit.key).collect()
}

fn memory_upserts(backend: &MemoryBackend) -> Vec<RowKey> {
    backend
        .upserted()
        .into_iter()
        .filter(|(collection, _)| *collection == Collection::Memory)
        .map(|(_, key)| key)
        .collect()
}

/// A memory row is keyed by its note's whole identity, so a group note and an individual note of
/// the same key are two rows, and removing one leaves the other.
#[test]
fn a_group_and_an_individual_note_of_one_key_are_two_rows() {
    let (_root, workspace, backend) = host();
    for visibility in [Visibility::Group, Visibility::Individual] {
        workspace
            .memory_put(MemoryPutParams {
                key: "n1".to_string(),
                value: "retry a failed upload".to_string(),
                tags: None,
                embed: true,
                visibility,
            })
            .expect("save");
    }
    let ns = workspace.vector_namespace().expect("namespace");
    let group = crate::vector_backend::memory_row_key(&workspace.scope, "group", "", "n1");
    let individual =
        crate::vector_backend::memory_row_key(&workspace.scope, "individual", &workspace.memory_owner, "n1");
    assert_ne!(group, individual);
    assert_eq!(
        backend
            .present(&ns, Collection::Memory, std::slice::from_ref(&group))
            .expect("present")
            .len(),
        1,
        "the group row"
    );
    assert_eq!(
        backend
            .present(&ns, Collection::Memory, std::slice::from_ref(&individual))
            .expect("present")
            .len(),
        1,
        "the individual row"
    );
    for visibility in [Visibility::Group, Visibility::Individual] {
        assert_eq!(
            memory_hits(&workspace, "retry upload", visibility),
            ["n1"],
            "{visibility:?} finds its own note"
        );
    }

    crate::engine::memory::vectors::delete_vector_row(
        &workspace,
        Visibility::Individual,
        &workspace.memory_owner,
        "n1",
    );

    assert!(
        backend
            .present(&ns, Collection::Memory, &[individual])
            .expect("present")
            .is_empty(),
        "the individual row went"
    );
    assert_eq!(
        backend
            .present(&ns, Collection::Memory, &[group])
            .expect("present")
            .len(),
        1,
        "the group row stayed"
    );
}

/// A note saved with `embed: false` has no row, and the next search reconciles it; a re-saved note
/// is embedded again, and a search that finds the namespace level writes nothing.
#[test]
fn a_note_saved_without_an_embedding_is_found_by_the_next_search() {
    let (_root, workspace, backend) = host();
    let ns = workspace.vector_namespace().expect("namespace");
    let save = |value: &str| {
        workspace
            .memory_put(MemoryPutParams {
                key: "owed".to_string(),
                value: value.to_string(),
                tags: None,
                embed: false,
                visibility: Visibility::Group,
            })
            .expect("save")
    };

    let first = save("retry a failed upload");
    assert!(memory_upserts(&backend).is_empty(), "embed: false wrote no row");
    assert_eq!(memory_hits(&workspace, "retry upload", Visibility::Group), ["owed"]);
    let rows = backend.rows(&ns, Collection::Memory);
    assert_eq!(rows.len(), 1, "the search wrote the note's row");
    assert_eq!(rows[0].updated_at, Some(first.updated_at));

    let second = save("retry a failed upload before giving up");
    assert!(second.updated_at > first.updated_at, "the re-save is a later write");
    assert_eq!(memory_hits(&workspace, "retry upload", Visibility::Group), ["owed"]);
    let rows = backend.rows(&ns, Collection::Memory);
    assert_eq!(
        rows[0].updated_at,
        Some(second.updated_at),
        "the re-saved note was embedded again"
    );
    assert_eq!(memory_upserts(&backend).len(), 2, "one write per reconciliation");

    let steady = memory_upserts(&backend).len();
    assert_eq!(memory_hits(&workspace, "retry upload", Visibility::Group), ["owed"]);
    assert_eq!(
        memory_upserts(&backend).len(),
        steady,
        "a level namespace writes nothing on the next search"
    );
}

/// The backfill asks the host's model once for its page of owed notes, not once per note: two notes
/// owed at once are one batch, plus the search's own query embedding.
#[test]
fn the_backfill_embeds_its_owed_notes_in_one_batch() {
    crate::store::init_isolated_cache();
    let root = fixture("batch");
    let counting = Arc::new(Counting::default());
    let retrieval =
        Retrieval::none()
            .embedder(counting.clone())
            .backend(Arc::new(MemoryBackend::new().with_capabilities(VectorCapabilities {
                lexical: true,
                host_collected: false,
            })));
    let workspace = scan_into(root.path(), &retrieval, &config());
    let calls = counting.calls.load(Ordering::Relaxed);
    let texts = counting.texts.load(Ordering::Relaxed);
    for (key, value) in [("a", "retry a failed upload"), ("b", "retry the upload once more")] {
        workspace
            .memory_put(MemoryPutParams {
                key: key.to_string(),
                value: value.to_string(),
                tags: None,
                embed: false,
                visibility: Visibility::Group,
            })
            .expect("save");
    }

    let hits = memory_hits(&workspace, "retry upload", Visibility::Group);
    assert_eq!(hits.len(), 2, "both owed notes were embedded and found");
    assert_eq!(
        counting.calls.load(Ordering::Relaxed) - calls,
        2,
        "one call embeds the query, one the page of owed notes"
    );
    assert_eq!(
        counting.texts.load(Ordering::Relaxed) - texts,
        3,
        "two notes in one batch, plus the query"
    );
}
