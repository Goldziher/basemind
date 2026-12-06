//! The LanceDB backend's contract: its default namespaces map to the directories the engine has
//! always used, a query never creates one, and the in-memory backend and this one return the same
//! hits in the same order for the same vectors.

use super::{LanceBackend, LancePaths};
use crate::lance::docs::group_store_dir_of;
use crate::lance::{code_store_dir_of, store_dir};
use crate::vector_backend::{Collection, Filter, ModelId, RowBatch, RowKey, VectorBackend, VectorNamespace, VectorRow};
use crate::vector_backend_memory::MemoryBackend as MemoryBackendShim;
use crate::workspace_id::GroupId;

fn group(root: &std::path::Path) -> GroupId {
    GroupId::from_root(root)
}

fn namespace(group: &GroupId, model: &str, dim: u16) -> VectorNamespace {
    VectorNamespace {
        partition: group.as_str().to_string(),
        model: ModelId(model.to_string()),
        dim,
    }
}

fn row(key: &str, parent: &str, vector: [f32; 4]) -> VectorRow {
    VectorRow {
        parent: Some(parent.to_string()),
        updated_at: Some(7),
        visibility: Some("group".to_string()),
        owner: Some(String::new()),
        ..VectorRow::new(key, vector.to_vec())
    }
}

fn keys(hits: &[crate::vector_backend::VectorHit]) -> Vec<String> {
    hits.iter().map(|hit| hit.key.0.clone()).collect()
}

/// The backend's default namespace resolves to the same three directories the engine writes
/// today: `code-lance/`, `lance/` and `memory.lance/`, one store per model and dimension.
#[test]
fn default_namespaces_map_to_todays_directories() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let backend = LanceBackend::for_group(group.clone(), "balanced");
    let ns = namespace(&group, "balanced", 768);

    let paths = backend.paths(&ns).expect("the default namespace");

    let data = crate::data_root::DataRoot::current();
    assert_eq!(
        paths,
        LancePaths {
            code: data
                .group_index_dir_of(&group)
                .join(crate::store_layout::GROUP_CODE_LANCE_DIR),
            docs: data
                .group_index_dir_of(&group)
                .join(crate::store_layout::GROUP_LANCE_DIR),
            memory: data.memory_vectors_dir_of(&group),
        }
    );
    assert_eq!(
        store_dir(&paths.code, "balanced", 768),
        code_store_dir_of(&group, "balanced", 768)
    );
    assert_eq!(
        store_dir(&paths.docs, "balanced", 768),
        group_store_dir_of(&group, "balanced", 768)
    );
}

#[test]
fn a_namespace_of_another_group_or_model_is_refused() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let backend = LanceBackend::for_group(group.clone(), "balanced");

    let same = namespace(&group, "balanced", 4);
    assert!(backend.paths(&same).is_ok(), "the same group");

    let mut stranger = namespace(&group, "balanced", 4);
    stranger.partition = "someone-else".to_string();
    assert!(backend.paths(&stranger).is_err());

    let mut model = namespace(&group, "balanced", 4);
    model.model = ModelId("another-model".to_string());
    assert!(backend.paths(&model).is_err());
}

#[test]
fn the_default_namespace_reads_rows_an_engine_write_left_there() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    // The legacy writer: the store at the path `code_store_dir_of` names, exactly as a scan opens
    // it. The backend's default namespace must be that same directory.
    let legacy = crate::lance::LanceStore::open(&code_store_dir_of(&group, "fixed", 4), 4, "fixed").expect("open");
    legacy
        .replace_code_chunks_many(vec![(
            "content".to_string(),
            vec![crate::lance::CodeRow {
                content_hash: "content".to_string(),
                chunk_id: "content:0".to_string(),
                symbol: String::new(),
                kind: String::new(),
                lang: String::new(),
                line_start: 0,
                line_end: 0,
                byte_start: 0,
                byte_end: 0,
                text: "retry".to_string(),
                embedding: vec![1.0, 0.0, 0.0, 0.0],
            }],
        )])
        .expect("write");
    drop(legacy);

    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let filter = Filter {
        parents: Some([RowKey("content".to_string())].into_iter().collect()),
        ..Filter::default()
    };
    let hits = backend
        .nearest(&ns, Collection::Code, &[1.0, 0.0, 0.0, 0.0], &filter, 1)
        .expect("read the legacy store");

    assert_eq!(keys(&hits), ["content:0"]);
}

#[test]
fn a_query_never_creates_a_store() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let ns = namespace(&group, "fixed", 4);
    let paths = backend.paths(&ns).unwrap();

    for collection in [Collection::Code, Collection::Documents, Collection::Memory] {
        let hits = backend
            .nearest(&ns, collection, &[1.0, 0.0, 0.0, 0.0], &Filter::default(), 5)
            .unwrap();
        assert!(hits.is_empty(), "{collection:?} of a store that does not exist");
    }
    assert!(!store_dir(&paths.code, "fixed", 4).exists());
    assert!(!store_dir(&paths.docs, "fixed", 4).exists());
    assert!(!store_dir(&paths.memory, "fixed", 4).exists());
}

#[test]
fn the_in_memory_and_lance_backends_rank_the_same_rows_the_same_way() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let lance = LanceBackend::for_group(group.clone(), "fixed");
    let memory = MemoryBackendShim::new();
    let rows = RowBatch(vec![
        row("chunk-a", "content-a", [1.0, 0.01, 0.0, 0.0]),
        row("chunk-b", "content-a", [0.8, 0.6, 0.0, 0.0]),
        row("chunk-c", "content-b", [0.0, 1.0, 0.0, 0.0]),
    ]);
    lance.upsert(&ns, Collection::Code, rows.clone()).unwrap();
    memory.upsert(&ns, Collection::Code, rows).unwrap();
    let filter = Filter {
        parents: Some([RowKey("content-a".to_string())].into_iter().collect()),
        ..Filter::default()
    };

    let lance_hits = lance
        .nearest(&ns, Collection::Code, &[1.0, 0.0, 0.0, 0.0], &filter, 2)
        .unwrap();
    let memory_hits = memory
        .nearest(&ns, Collection::Code, &[1.0, 0.0, 0.0, 0.0], &filter, 2)
        .unwrap();

    assert_eq!(keys(&lance_hits), ["chunk-a", "chunk-b"]);
    assert_eq!(keys(&lance_hits), keys(&memory_hits));
}

#[test]
fn the_memory_collection_ranks_and_filters_the_same_way_in_both_backends() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let lance = LanceBackend::for_group(group.clone(), "fixed");
    let memory = MemoryBackendShim::new();
    let mut rows = RowBatch(vec![
        row("note-a", "scope", [1.0, 0.0, 0.0, 0.0]),
        row("note-b", "scope", [0.0, 1.0, 0.0, 0.0]),
        row("note-c", "another-scope", [1.0, 0.0, 0.0, 0.0]),
    ]);
    for row in &mut rows.0 {
        row.tags = vec!["ops".to_string()];
    }
    lance.upsert(&ns, Collection::Memory, rows.clone()).unwrap();
    memory.upsert(&ns, Collection::Memory, rows).unwrap();
    let filter = Filter {
        scope: Some("scope".to_string()),
        visibility: Some("group".to_string()),
        owner: Some(String::new()),
        tags: vec!["ops".to_string()],
        ..Filter::default()
    };

    let lance_hits = lance
        .nearest(&ns, Collection::Memory, &[1.0, 0.0, 0.0, 0.0], &filter, 2)
        .unwrap();
    let memory_hits = memory
        .nearest(&ns, Collection::Memory, &[1.0, 0.0, 0.0, 0.0], &filter, 2)
        .unwrap();

    assert_eq!(keys(&lance_hits), ["note-a", "note-b"]);
    assert_eq!(keys(&lance_hits), keys(&memory_hits));
    assert_eq!(lance_hits[0].updated_at, Some(7));
}

/// A memory note is located by its (scope, visibility, owner) namespace, which the `delete` filter
/// carries: the key alone would be ambiguous across scopes.
#[test]
fn a_memory_row_is_deleted_by_the_namespace_its_filter_names() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let rows = RowBatch(vec![
        row("note-a", "scope", [1.0, 0.0, 0.0, 0.0]),
        row("note-b", "scope", [0.0, 1.0, 0.0, 0.0]),
        row("note-elsewhere", "another-scope", [1.0, 0.0, 0.0, 0.0]),
    ]);
    backend.upsert(&ns, Collection::Memory, rows).unwrap();
    let filter = Filter {
        scope: Some("scope".to_string()),
        visibility: Some("group".to_string()),
        owner: Some(String::new()),
        ..Filter::default()
    };

    backend
        .delete(&ns, Collection::Memory, &[RowKey("note-a".to_string())], &filter)
        .expect("delete one note");

    let hits = backend
        .nearest(&ns, Collection::Memory, &[1.0, 0.0, 0.0, 0.0], &filter, 5)
        .unwrap();
    assert_eq!(keys(&hits), ["note-b"], "only the named note went");
}
