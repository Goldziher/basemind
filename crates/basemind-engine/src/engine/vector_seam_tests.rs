//! A workspace whose host owns the vector store writes its scan's rows there (ADR-0065).
//!
//! The seam is process-global, so this module installs one factory and serves exactly the
//! workspace root it was built for; every other root keeps this build's own store.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::ConfigV1;
use crate::embed_seam::Embedder as SeamEmbedder;
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::scanner::EmbedMode;
use crate::store::Store;
use crate::vector_backend::{Collection, VectorBackend, VectorCapabilities};
use crate::vector_backend_memory::MemoryBackend;
use crate::vector_seam::{self, VectorHostRequest};
use crate::workspace_id::GroupId;

const BODY: &str = "/// Retry a failed upload with exponential backoff.\npub fn retry_upload(attempts: u32) -> u32 {\n    \
                    attempts * 2\n}\n";
const GUIDE: &str = "# Upload guide\n\nRetry a failed upload before giving up.\n";

/// The vectors a `semantic` helper answers: as wide as the preset its model names, with the text's
/// words setting the first two positions, so the rows it writes rank for a matching query.
struct FixedHelper {
    dim: usize,
}

impl SeamEmbedder for FixedHelper {
    fn embed_batch(&self, _model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        Ok(texts
            .iter()
            .map(|text| {
                let lower = text.to_ascii_lowercase();
                let mut vector = vec![0.0f32; self.dim];
                vector[0] = f32::from(lower.contains("retry"));
                vector[1] = f32::from(lower.contains("upload"));
                vector
            })
            .collect())
    }
}

/// A repository root carrying one code file and one document, and the config that marks it a
/// workspace root the scan may open read-write.
fn fixture(tag: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("basemind.toml"), "").expect("workspace marker");
    std::fs::write(root.path().join("lib.rs"), format!("{BODY}// {tag}\n")).expect("write code");
    std::fs::write(root.path().join("guide.md"), format!("{GUIDE}\n{tag}\n")).expect("write document");
    root
}

fn config() -> ConfigV1 {
    let mut config = ConfigV1::with_defaults();
    config.code_search.embed = true;
    config.documents.embed = true;
    config
}

/// Install the host factory for `root`: it answers with `backend` for that root and no other.
fn install_for(root: &std::path::Path, backend: Arc<MemoryBackend>) -> Arc<AtomicUsize> {
    let served = root.to_path_buf();
    let asked = Arc::new(AtomicUsize::new(0));
    let watched = Arc::clone(&asked);
    vector_seam::install_host(Arc::new(move |request: &VectorHostRequest<'_>| {
        if request.root != served {
            return None;
        }
        watched.fetch_add(1, Ordering::Relaxed);
        Some(Arc::clone(&backend) as Arc<dyn VectorBackend>)
    }));
    asked
}

/// Open `root` writable and serve it with this build's retrieval stack, as `basemind serve` does.
fn open(root: &std::path::Path, config: &ConfigV1, helper: Arc<FixedHelper>) -> Workspace {
    let store = Store::open(root, crate::store::VIEW_WORKING)
        .expect("open store")
        .with_embedder(helper);
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(config.clone()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        OpenOptions::default(),
    )
}

/// The defect this slice fixes: the searches read the helper's store, so the scan must write there
/// too. The rows are in the host backend, the namespace comes from the preset table rather than a
/// loaded model, and the searches that follow read the same store.
#[test]
fn a_scan_writes_its_rows_to_the_vector_store_its_host_names() {
    crate::store::init_isolated_cache();
    let root = fixture("seam");
    let config = config();
    let dim = crate::embeddings::preset_dimension(&config.documents.embedding_preset).expect("preset dimension");
    let backend = Arc::new(MemoryBackend::new().with_capabilities(VectorCapabilities {
        lexical: true,
        host_collected: false,
    }));
    let asked = install_for(root.path(), Arc::clone(&backend));
    let workspace = open(root.path(), &config, Arc::new(FixedHelper { dim: usize::from(dim) }));

    workspace.rescan(None, EmbedMode::Inline, false).expect("the scan runs");

    // The namespace is the host's, computed without loading this build's model.
    let ns = workspace.vector_namespace().expect("namespace");
    assert_eq!(ns.partition, workspace.identity.group.as_str());
    assert_eq!(
        ns.model.0,
        crate::embeddings::model_key(&config.documents.embedding_preset).as_ref(),
        "the model the preset table names"
    );
    assert_eq!(ns.dim, dim);
    assert!(
        workspace.embedder.get().is_none(),
        "naming the namespace loaded no model"
    );
    assert!(!workspace.uses_local_backend(), "the scan bound the host's backend");
    assert!(
        !workspace.uses_local_documents(),
        "a `code-search` build takes its document lane to the host too"
    );

    let collections: Vec<Collection> = backend.upserted().iter().map(|(collection, _)| *collection).collect();
    assert!(
        collections.contains(&Collection::Code),
        "the scan's code rows went to the host: {collections:?}"
    );
    assert!(
        collections.contains(&Collection::Documents),
        "the scan's document rows went to the host: {collections:?}"
    );
    let code = backend.rows(&ns, Collection::Code);
    assert!(
        !code.is_empty(),
        "the code rows are readable under the search's namespace"
    );
    assert_eq!(
        code.len(),
        collections
            .iter()
            .filter(|collection| **collection == Collection::Code)
            .count(),
        "one row per chunk, none overwritten"
    );
    let documents: std::collections::HashSet<String> = backend
        .rows(&ns, Collection::Documents)
        .into_iter()
        .filter_map(|row| row.parent)
        .collect();
    assert_eq!(documents.len(), 1, "the one document's rows are under its key");

    // The searches read where the scan wrote: the semantic lane ranks the file from the helper.
    let found = workspace
        .code_search(
            serde_json::from_value(serde_json::json!({"query": "retry upload", "lane": "semantic"}))
                .expect("code_search params"),
            &|| false,
        )
        .expect("code_search answers");
    assert!(
        found.ranking.lanes_unavailable.is_empty(),
        "the semantic lane ran: {:?}",
        found.ranking.lanes_unavailable
    );
    assert_eq!(found.ranking.hits.first().map(|hit| hit.path.as_str()), Some("lib.rs"));

    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the factory answers once for the workspace"
    );

    // The writers that hold no workspace — the daemon's pool and the CLI embedding worker — take
    // the same binding, so their passes land in the store the searches read.
    let writer = crate::retrieval_wiring::backend_for(root.path(), &workspace.identity.group);
    assert!(
        !writer.uses_local_backend(),
        "a writer with no workspace takes the host's store"
    );
    let elsewhere =
        crate::retrieval_wiring::backend_for(std::path::Path::new("/no/such/root"), &workspace.identity.group);
    assert!(
        elsewhere.uses_local_backend(),
        "a root the factory does not serve keeps this build's store"
    );
    assert_eq!(
        asked.load(Ordering::Relaxed),
        2,
        "one answer for the workspace, one for the writer, none for a root the factory refuses"
    );

    // Nothing was written to this build's own stores.
    let data = crate::data_root::DataRoot::current();
    let group: &GroupId = &workspace.identity.group;
    assert!(
        !data
            .group_index_dir_of(group)
            .join(crate::store_layout::GROUP_CODE_LANCE_DIR)
            .exists(),
        "no code-lance directory"
    );
    assert!(
        !data
            .group_index_dir_of(group)
            .join(crate::store_layout::GROUP_LANCE_DIR)
            .exists(),
        "no lance directory"
    );
}
