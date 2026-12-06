//! A host-built retrieval stack answers the three searches with no LanceDB directory created, and
//! the two backends rank the same rows the same way.

use std::sync::Arc;

use crate::config::ConfigV1;
use crate::engine::types::memory::{MemoryPutParams, MemorySearchAnswer, MemorySearchToolParams};
use crate::engine::types::search::{CodeSearchParams, DocsSearchParams};
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::scan_retrieval::{Embedder, EmbedderSpec, Retrieval, RetrievalError};
use crate::scanner::{EmbedMode, ScanSource};
use crate::store::Store;
use crate::vector_backend::{Collection, VectorBackend, VectorCapabilities};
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

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("lib.rs"), BODY_A).expect("write code");
    std::fs::write(root.path().join("other.rs"), BODY_B).expect("write other code");
    std::fs::write(root.path().join("guide.txt"), GUIDE).expect("write document");
    root
}

fn config() -> ConfigV1 {
    let mut config = ConfigV1::with_defaults();
    config.code_search.embed = true;
    // The document lane extracts and the host embedder vectors it; the local document embedder is
    // not needed.
    config.documents.embed = false;
    config
}

fn host() -> (tempfile::TempDir, Workspace, Arc<MemoryBackend>) {
    crate::store::init_isolated_cache();
    let root = fixture();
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
            .present(&ns, Collection::Code, &[crate::vector_backend::RowKey(top.chunk_id.clone())])
            .expect("present")
            .len()
            == 1,
        "the chunk id is a row the backend holds"
    );

    let docs = workspace
        .docs_search(docs(serde_json::json!({"query": "upload guide"})), &|| false)
        .expect("docs_search answers");
    let doc = docs.page.hits.first().expect("the document lane answers");
    assert_eq!(doc.path, "guide.txt");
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
    let memory_root = fixture();
    let memory_retrieval = Retrieval::none()
        .embedder(Arc::new(Fixed))
        .backend(Arc::new(MemoryBackend::new()));
    let memory = scan_into(memory_root.path(), &memory_retrieval, &config());

    let lance_root = fixture();
    let group = crate::workspace_id::GroupId::from_root(lance_root.path());
    let lance_retrieval = Retrieval::none()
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
