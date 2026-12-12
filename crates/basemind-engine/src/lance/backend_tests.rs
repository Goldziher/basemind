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

/// The note keys a memory ranking names, decoding each row's identity.
fn note_keys(hits: &[crate::vector_backend::VectorHit]) -> Vec<String> {
    hits.iter()
        .map(|hit| crate::vector_backend::memory_note_key(&hit.key).to_string())
        .collect()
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

/// A backend built over explicit directories — the shape a component is handed, one dataset path
/// per operation (ADR-0065) — opens exactly the directory it was told, appending no
/// `<model>-<dim>-<hash>`, and checks a namespace's model and dimension instead of a group it was
/// never told.
#[test]
fn an_explicit_directory_backend_opens_what_it_was_told() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    // The directory the core computes today for the group's code store, which is the one the wire
    // names: the backend must open it, not a directory derived from it again.
    let dir = code_store_dir_of(&group, "fixed", 4);
    LanceBackend::for_group(group.clone(), "fixed")
        .upsert(
            &ns,
            Collection::Code,
            RowBatch(vec![row("chunk-a", "content-a", [1.0, 0.0, 0.0, 0.0])]),
        )
        .expect("the engine's write");

    let explicit = LanceBackend::at(LancePaths::one(&dir), "fixed", 4);
    assert_eq!(explicit.paths_of(), LancePaths::one(&dir), "nothing is appended");
    let hits = explicit
        .nearest(&ns, Collection::Code, &[1.0, 0.0, 0.0, 0.0], &Filter::default(), 5)
        .expect("the directory the engine wrote");
    assert_eq!(keys(&hits), ["chunk-a"]);

    // The partition names a group this backend was never told, and the directory is the identity:
    // a host hands a component one path and no repository identity beside it.
    let mut elsewhere = namespace(&group, "fixed", 4);
    elsewhere.partition = "somewhere-else".to_string();
    assert!(explicit.paths(&elsewhere).is_ok());

    let mut model = elsewhere.clone();
    model.model = ModelId("another-model".to_string());
    assert!(explicit.paths(&model).is_err(), "the model is checked");

    let mut dim = elsewhere.clone();
    dim.dim = 8;
    assert!(explicit.paths(&dim).is_err(), "the dimension is checked");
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

    assert_eq!(note_keys(&lance_hits), ["note-a", "note-b"]);
    assert_eq!(note_keys(&lance_hits), note_keys(&memory_hits));
    assert_eq!(
        lance_hits[0].key,
        crate::vector_backend::memory_row_key("scope", "group", "", "note-a"),
        "a memory hit is named by the row's whole identity"
    );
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
    assert_eq!(note_keys(&hits), ["note-b"], "only the named note went");
}

/// A code upsert replaces the rows of its own chunk ids, not every chunk of the content: upserting
/// one chunk of a content leaves the others in place.
#[test]
fn a_code_upsert_replaces_only_its_own_chunk_rows() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let chunk = |key: &str, vector: [f32; 4]| VectorRow {
        parent: Some("content".to_string()),
        ..VectorRow::new(key, vector.to_vec())
    };
    backend
        .upsert(
            &ns,
            Collection::Code,
            RowBatch(vec![
                chunk("content:0", [1.0, 0.0, 0.0, 0.0]),
                chunk("content:1", [0.0, 1.0, 0.0, 0.0]),
            ]),
        )
        .expect("the first write");
    backend
        .upsert(
            &ns,
            Collection::Code,
            RowBatch(vec![chunk("content:0", [0.0, 0.0, 1.0, 0.0])]),
        )
        .expect("the second write");
    let filter = Filter {
        parents: Some([RowKey("content".to_string())].into_iter().collect()),
        ..Filter::default()
    };

    let old = backend
        .nearest(&ns, Collection::Code, &[0.0, 1.0, 0.0, 0.0], &filter, 5)
        .unwrap();
    let updated = backend
        .nearest(&ns, Collection::Code, &[0.0, 0.0, 1.0, 0.0], &filter, 5)
        .unwrap();

    assert_eq!(keys(&old), ["content:1", "content:0"], "row 1 kept its old vector");
    assert_eq!(keys(&updated), ["content:0", "content:1"], "row 0 took the new one");
}

/// A document upsert replaces the `(doc_key, chunk_ord)` rows in its batch, not every chunk of the
/// document.
#[test]
fn a_document_upsert_replaces_only_its_own_chunk_rows() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let chunk = |ord: u32, vector: [f32; 4]| VectorRow {
        parent: Some("doc".to_string()),
        ordinal: ord,
        ..VectorRow::new(format!("doc\u{1}{ord}"), vector.to_vec())
    };
    backend
        .upsert(
            &ns,
            Collection::Documents,
            RowBatch(vec![chunk(0, [1.0, 0.0, 0.0, 0.0]), chunk(1, [0.0, 1.0, 0.0, 0.0])]),
        )
        .expect("the first write");
    backend
        .upsert(
            &ns,
            Collection::Documents,
            RowBatch(vec![chunk(0, [0.0, 0.0, 1.0, 0.0])]),
        )
        .expect("the second write");
    let filter = Filter {
        parents: Some([RowKey("doc".to_string())].into_iter().collect()),
        ..Filter::default()
    };

    let old = backend
        .nearest(&ns, Collection::Documents, &[0.0, 1.0, 0.0, 0.0], &filter, 5)
        .unwrap();
    let updated = backend
        .nearest(&ns, Collection::Documents, &[0.0, 0.0, 1.0, 0.0], &filter, 5)
        .unwrap();

    assert_eq!(keys(&old), ["doc\u{1}1", "doc\u{1}0"], "chunk 1 kept its old vector");
    assert_eq!(keys(&updated), ["doc\u{1}0", "doc\u{1}1"], "chunk 0 took the new one");
    // A batch naming fewer chunks than the document holds is a row-level update: the metadata row
    // (its title, keywords and chunk count) is not rewritten from the batch.
    let store = crate::lance::docs::DocStore::shared_existing(&group_store_dir_of(&group, "fixed", 4), 4, "fixed")
        .expect("open the store")
        .expect("the store exists");
    let meta = store.documents(&["doc".to_string()]).expect("document metadata");
    assert_eq!(meta.len(), 1);
    assert_eq!(
        meta[0].n_chunks, 2,
        "a partial batch leaves the document's chunk count alone"
    );
}

/// A wrong-dimension row is refused before the write starts, so the rows already stored survive.
#[test]
fn a_wrong_dimension_upsert_leaves_the_rows_already_written() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    backend
        .upsert(
            &ns,
            Collection::Code,
            RowBatch(vec![VectorRow {
                parent: Some("content".to_string()),
                ..VectorRow::new("content:0", vec![1.0, 0.0, 0.0, 0.0])
            }]),
        )
        .expect("the first write");

    let refused = backend.upsert(
        &ns,
        Collection::Code,
        RowBatch(vec![VectorRow {
            parent: Some("content".to_string()),
            ..VectorRow::new("content:0", vec![1.0])
        }]),
    );

    assert!(
        matches!(refused, Err(crate::scan_retrieval::RetrievalError::Store(_))),
        "a wrong dimension is a store error: {refused:?}"
    );
    let filter = Filter {
        parents: Some([RowKey("content".to_string())].into_iter().collect()),
        ..Filter::default()
    };
    let hits = backend
        .nearest(&ns, Collection::Code, &[1.0, 0.0, 0.0, 0.0], &filter, 5)
        .unwrap();
    assert_eq!(keys(&hits), ["content:0"], "the written row survived");
}

/// A memory delete locates its namespace from the row's whole identity: a delete with no filter (a
/// sweep) must still find the row, and must not touch a same-key note of another scope.
#[test]
fn a_memory_delete_without_a_filter_finds_the_namespace_in_the_key() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let identity = |scope: &str| crate::vector_backend::memory_row_key(scope, "group", "", "note-a");
    let row = |scope: &str, vector: [f32; 4]| VectorRow {
        parent: Some(scope.to_string()),
        updated_at: Some(7),
        visibility: Some("group".to_string()),
        owner: Some(String::new()),
        ..VectorRow::new(identity(scope).0, vector.to_vec())
    };
    backend
        .upsert(
            &ns,
            Collection::Memory,
            RowBatch(vec![
                row("scope", [1.0, 0.0, 0.0, 0.0]),
                row("another-scope", [0.0, 1.0, 0.0, 0.0]),
            ]),
        )
        .unwrap();

    backend
        .delete(&ns, Collection::Memory, &[identity("scope")], &Filter::default())
        .expect("delete without a filter");

    let filter = Filter {
        scope: Some("scope".to_string()),
        visibility: Some("group".to_string()),
        owner: Some(String::new()),
        ..Filter::default()
    };
    assert!(
        backend
            .nearest(&ns, Collection::Memory, &[1.0, 0.0, 0.0, 0.0], &filter, 5)
            .unwrap()
            .is_empty(),
        "the row named by the identity is gone"
    );
    let other = Filter {
        scope: Some("another-scope".to_string()),
        ..filter
    };
    assert_eq!(
        backend
            .nearest(&ns, Collection::Memory, &[0.0, 1.0, 0.0, 0.0], &other, 5)
            .unwrap()
            .len(),
        1,
        "the same-key note of another scope stays"
    );
}

/// A memory clear honours every field the filter sets: naming one visibility must not widen to the
/// whole scope and delete another tier's rows.
#[test]
fn a_memory_clear_honours_every_field_the_filter_sets() {
    crate::store::init_isolated_cache();
    let root = tempfile::tempdir().expect("tempdir");
    let group = group(root.path());
    let ns = namespace(&group, "fixed", 4);
    let backend = LanceBackend::for_group(group.clone(), "fixed");
    let row = |visibility: &str, owner: &str, vector: [f32; 4]| VectorRow {
        parent: Some("scope".to_string()),
        updated_at: Some(7),
        visibility: Some(visibility.to_string()),
        owner: Some(owner.to_string()),
        ..VectorRow::new(
            crate::vector_backend::memory_row_key("scope", visibility, owner, "n1").0,
            vector.to_vec(),
        )
    };
    backend
        .upsert(
            &ns,
            Collection::Memory,
            RowBatch(vec![
                row("group", "", [1.0, 0.0, 0.0, 0.0]),
                row("individual", "alice", [0.0, 1.0, 0.0, 0.0]),
            ]),
        )
        .unwrap();

    backend
        .clear(
            &ns,
            Collection::Memory,
            &Filter {
                scope: Some("scope".to_string()),
                visibility: Some("group".to_string()),
                ..Filter::default()
            },
        )
        .expect("clear the group tier");

    let individual = Filter {
        scope: Some("scope".to_string()),
        visibility: Some("individual".to_string()),
        owner: Some("alice".to_string()),
        ..Filter::default()
    };
    assert_eq!(
        backend
            .nearest(&ns, Collection::Memory, &[0.0, 1.0, 0.0, 0.0], &individual, 5)
            .unwrap()
            .len(),
        1,
        "the individual tier's row survived a clear that named the group tier"
    );
}
