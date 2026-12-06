//! A host-built retrieval stack answers the three searches with no LanceDB directory created.

use std::sync::Arc;

use crate::config::ConfigV1;
use crate::engine::types::memory::{MemoryPutParams, MemorySearchAnswer, MemorySearchToolParams};
use crate::engine::types::search::{CodeSearchParams, DocsSearchParams};
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::scan_retrieval::{Embedder, EmbedderSpec, Retrieval, RetrievalError};
use crate::scanner::{EmbedMode, ScanSource};
use crate::store::Store;
use crate::vector_backend::{Collection, VectorBackend, VectorCapabilities, VectorRow};
use crate::vector_backend_memory::MemoryBackend;

/// Every text embeds to the same unit vector, so a query ranks every stored row by its own vector.
struct Fixed;

impl Embedder for Fixed {
    fn dim(&self, _spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        Ok(4)
    }

    fn model_id(&self, _spec: &EmbedderSpec<'_>) -> String {
        "fixed".to_string()
    }

    fn embed_batch(&self, _spec: &EmbedderSpec<'_>, texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect())
    }
}

const BODY: &str = "/// Retry a failed upload with exponential backoff.\npub fn retry_upload(attempts: u32) -> u32 {\n    \
                    attempts * 2\n}\n";

/// A scanned fixture, a workspace over it, and the host's memory backend, which the scan and the
/// searches all go through.
fn workspace() -> (tempfile::TempDir, Workspace, Arc<MemoryBackend>) {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("lib.rs"), BODY).expect("write fixture");
    let mut config = ConfigV1::with_defaults();
    config.code_search.embed = true;
    let backend = Arc::new(MemoryBackend::new().with_capabilities(VectorCapabilities {
        lexical: false,
        host_collected: false,
    }));
    let retrieval = Retrieval::none().embedder(Arc::new(Fixed)).backend(backend.clone());
    let mut store = Store::open(root.path(), crate::store::VIEW_WORKING).expect("open store");
    crate::scanner::scan(
        root.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        retrieval.clone(),
    )
    .expect("scan");
    let workspace = Workspace::new(
        store,
        root.path().to_path_buf(),
        Arc::new(config),
        None,
        Arc::new(crate::git_cache::GitCache::open(root.path(), 1, false).expect("git cache")),
        None,
        OpenOptions {
            read_only: true,
            ..OpenOptions::default()
        },
    );
    workspace.set_retrieval(retrieval);
    (root, workspace, backend)
}

fn code(params: serde_json::Value) -> CodeSearchParams {
    serde_json::from_value(params).expect("code_search params")
}

fn docs(params: serde_json::Value) -> DocsSearchParams {
    serde_json::from_value(params).expect("docs_search params")
}

#[test]
fn a_host_backend_answers_every_search_without_creating_a_lance_directory() {
    let (root, workspace, backend) = workspace();
    let group = crate::workspace_id::GroupId::from_root(root.path());
    let ns = workspace.vector_namespace().expect("namespace");

    // The vector lane runs through the host backend: seed one row and it is the hit hydration
    // cannot resolve (no sidecar), which is the honest "the host owns the rows" answer.
    backend
        .upsert(
            &ns,
            Collection::Code,
            crate::vector_backend::RowBatch(vec![VectorRow::new("unknown-chunk", vec![1.0, 0.0, 0.0, 0.0])]),
        )
        .expect("seed row");

    let code = workspace
        .code_search(
            code(serde_json::json!({"query": "retry upload", "lane": "hybrid"})),
            &|| false,
        )
        .expect("code_search answers");
    assert!(!code.ranking.hits.is_empty(), "the keyword lane answers from the index");

    let docs = workspace
        .docs_search(docs(serde_json::json!({"query": "guide"})), &|| false)
        .expect("docs_search answers");
    assert!(
        !docs.page.lanes_unavailable.is_empty(),
        "no document lane can run on a host backend, and it is reported"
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
    let (_root, workspace, _backend) = workspace();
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
