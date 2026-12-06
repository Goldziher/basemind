//! The scan's side of a host backend: it owns its rows, so a sweep never deletes a key the engine
//! did not see die — and never deletes at all when the host collects.

use std::sync::Arc;

use super::backend_vectors::BackendVectors;
use crate::config::ConfigV1;
use crate::scan_retrieval::{Embedder, EmbedderSpec, RetrievalError, VectorStore};
use crate::store::Store;
use crate::vector_backend::{
    Collection, Filter, ModelId, RowBatch, RowKey, VectorBackend, VectorCapabilities, VectorNamespace, VectorRow,
};
use crate::vector_backend_memory::MemoryBackend;

/// A zero-dimension embedder: the sweep only needs the namespace identity here.
struct Dim;

impl Embedder for Dim {
    fn dim(&self, _spec: &EmbedderSpec<'_>) -> Result<u16, RetrievalError> {
        Ok(0)
    }

    fn model_id(&self, spec: &EmbedderSpec<'_>) -> String {
        spec.preset.to_string()
    }

    fn embed_batch(&self, _spec: &EmbedderSpec<'_>, _texts: &[&str]) -> Result<Vec<Vec<f32>>, RetrievalError> {
        Ok(Vec::new())
    }
}

fn backend(host_collected: bool) -> Arc<MemoryBackend> {
    Arc::new(MemoryBackend::new().with_capabilities(VectorCapabilities {
        lexical: true,
        host_collected,
    }))
}

fn namespace(store: &Store) -> VectorNamespace {
    VectorNamespace {
        partition: store.identity.group.as_str().to_string(),
        model: ModelId("balanced".to_string()),
        dim: 0,
    }
}

fn seeded() -> (tempfile::TempDir, Store) {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let mut store = Store::open(root.path(), crate::store::VIEW_WORKING).expect("open store");
    store.upsert(
        "src/a.rs",
        crate::store::FileEntry {
            hash_hex: "hash-a".to_string(),
            language: "rust".to_string(),
            size_bytes: 1,
            mtime: 0,
            extract_epoch: crate::extract::EXTRACT_EPOCH,
            content_key: None,
            lines: 1,
            git_oid: None,
            chunk_stamp: None,
        },
    );
    (root, store)
}

fn seed_row(backend: &MemoryBackend, store: &Store) {
    let ns = namespace(store);
    backend
        .upsert(
            &ns,
            Collection::Code,
            RowBatch(vec![VectorRow::new("hash-a", Vec::new())]),
        )
        .expect("seed");
}

/// The caller's partition names the namespace the scan writes to, not the repository group.
#[test]
fn a_caller_partition_sets_the_scan_namespace() {
    let (_root, store) = seeded();
    let ns = super::backend_vectors::host_namespace(
        &store,
        &ConfigV1::with_defaults(),
        &Dim,
        Some("tenant"),
    )
    .expect("namespace");
    assert_eq!(ns.partition, "tenant");
}

#[test]
fn a_host_collected_backend_is_never_asked_to_delete_what_the_scan_saw_die() {
    let (_root, mut store) = seeded();
    let host = backend(true);
    seed_row(&host, &store);
    let ns = namespace(&store);
    let vectors = BackendVectors::new(host.clone(), Arc::new(Dim), None);

    assert!(vectors.delete_code_rows(&mut store, &ConfigV1::with_defaults(), &["src/a.rs".to_string()]));

    assert!(host.deleted().is_empty(), "the scan must not call delete");
    assert_eq!(
        host.present(&ns, Collection::Code, &[RowKey("hash-a".to_string())])
            .unwrap()
            .len(),
        1,
        "the host's row is untouched"
    );
}

#[test]
fn an_engine_collected_backend_deletes_exactly_the_dead_keys() {
    let (_root, mut store) = seeded();
    let engine = backend(false);
    seed_row(&engine, &store);
    let ns = namespace(&store);
    let vectors = BackendVectors::new(engine.clone(), Arc::new(Dim), None);

    assert!(vectors.delete_code_rows(&mut store, &ConfigV1::with_defaults(), &["src/a.rs".to_string()]));

    assert_eq!(engine.deleted(), [(Collection::Code, RowKey("hash-a".to_string()))]);
    assert!(
        engine
            .present(&ns, Collection::Code, &[RowKey("hash-a".to_string())])
            .unwrap()
            .is_empty()
    );
    assert!(
        engine
            .nearest(&ns, Collection::Code, &[], &Filter::default(), 5)
            .unwrap()
            .is_empty()
    );
}
