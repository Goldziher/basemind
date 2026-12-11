//! The component's vector operations against the engine's own store code (ADR-0065, #854).
//!
//! Parity is the gate for this slice, and it is asserted the only way that proves anything: the
//! same fixture is written twice — once through [`LanceBackend`], the engine's lane, and once
//! through the component's `VectorUpsert` — and the two directories are then asked the same
//! questions. Stats, hit keys, hit order, distances on the wire, delete counts and the rankings
//! left after a delete must agree, for each of the three stores.
//!
//! The fixture is four dimensions and a model name no preset owns, so the suite needs no weights:
//! `model_key` of an unknown name is the name itself, which is what the directories record.

use std::path::Path;

use basemind_component_protocol::{
    BasemindComponent, Request, Response, VectorDelete, VectorDeleteResult, VectorFilter, VectorHit, VectorMetadata,
    VectorRow as WireRow, VectorSearchResult, VectorSpan, VectorStatsResult, VectorStore, VectorStoreRef, VectorUpsert,
    VectorUpsertResult, decode_response, encode_request, encode_vectors,
};
use basemind_component_semantic::SemanticComponent;
use basemind_engine::lance::VECTOR_STORE_VER;
use basemind_engine::lance::backend::{LanceBackend, LancePaths, RankedHit};
use basemind_engine::vector_backend::{
    Collection, Filter, ModelId, RowBatch, RowKey, VectorBackend, VectorNamespace, VectorRow, doc_row_key,
    memory_row_key,
};

const MODEL: &str = "fixture";
const DIM: u16 = 4;

fn namespace() -> VectorNamespace {
    VectorNamespace {
        partition: "fixture".into(),
        model: ModelId(MODEL.into()),
        dim: DIM,
    }
}

/// The engine's backend over one dataset directory: the same constructor the component uses.
fn engine(dir: &Path) -> LanceBackend {
    LanceBackend::at(LancePaths::one(dir), MODEL, DIM)
}

fn store_ref(store: VectorStore, dir: &Path) -> VectorStoreRef {
    VectorStoreRef {
        store,
        dir: dir.to_string_lossy().into_owned(),
        model: MODEL.into(),
        dim: DIM,
    }
}

/// Send one request through the component and decode its answer.
fn call(component: &SemanticComponent, request: &Request, body: &[u8]) -> Result<Response, String> {
    let header = encode_request(request).map_err(|error| error.to_string())?;
    let answer = component.call(&header, body).map_err(|error| error.to_string())?;
    decode_response(&answer).map_err(|error| error.to_string())
}

/// The component's search over `store`.
fn search(
    component: &SemanticComponent,
    store: &VectorStoreRef,
    query: &[f32],
    limit: u32,
    filter: VectorFilter,
) -> VectorSearchResult {
    match call(
        component,
        &Request::VectorSearch(basemind_component_protocol::VectorSearch {
            store: store.clone(),
            limit,
            filter,
        }),
        &encode_vectors(std::slice::from_ref(&query.to_vec())),
    )
    .expect("the component ranks a dataset it was given")
    {
        Response::VectorSearched(result) => result,
        other => panic!("a search answered {other:?}"),
    }
}

/// The component's stats over `store`.
fn stats(component: &SemanticComponent, store: &VectorStoreRef) -> VectorStatsResult {
    match call(
        component,
        &Request::VectorStats(basemind_component_protocol::VectorStats { store: store.clone() }),
        &[],
    )
    .expect("the component reports a dataset it was given")
    {
        Response::VectorStated(result) => result,
        other => panic!("stats answered {other:?}"),
    }
}

/// One engine row as the wire names it: every column the row type holds, and nothing invented.
fn wire_row(row: &VectorRow) -> WireRow {
    WireRow {
        id: row.key.0.clone(),
        parent: row.parent.clone(),
        path: None,
        span: VectorSpan::default(),
        text: row.text.clone(),
        metadata: VectorMetadata {
            ordinal: Some(row.ordinal),
            mime_type: row.mime_type.clone(),
            mime_group: row.mime_group.clone(),
            entity_categories: row.entity_categories.clone(),
            visibility: row.visibility.clone(),
            owner: row.owner.clone(),
            tags: row.tags.clone(),
            updated_at: row.updated_at,
            ..VectorMetadata::default()
        },
    }
}

/// Write a batch through the component's `VectorUpsert`, in body order.
fn upsert(component: &SemanticComponent, store: &VectorStoreRef, rows: &[VectorRow]) -> VectorUpsertResult {
    let vectors: Vec<Vec<f32>> = rows.iter().map(|row| row.vector.clone()).collect();
    let batch = VectorUpsert {
        store: store.clone(),
        rows: rows.iter().map(wire_row).collect(),
    };
    match call(component, &Request::VectorUpsert(batch), &encode_vectors(&vectors))
        .expect("the component writes a dataset it was given")
    {
        Response::VectorUpserted(result) => result,
        other => panic!("an upsert answered {other:?}"),
    }
}

/// Delete `keys` through the component's `VectorDelete`.
fn delete(component: &SemanticComponent, store: &VectorStoreRef, keys: &[&str], filter: VectorFilter) -> u64 {
    let request = VectorDelete {
        store: store.clone(),
        keys: keys.iter().map(|key| (*key).to_string()).collect(),
        filter,
    };
    match call(component, &Request::VectorDelete(request), &[]).expect("the component deletes from a dataset") {
        Response::VectorDeleted(VectorDeleteResult { deleted }) => deleted,
        other => panic!("a delete answered {other:?}"),
    }
}

fn engine_filter(wire: &VectorFilter) -> Filter {
    Filter {
        parents: wire
            .parents
            .as_ref()
            .map(|parents| parents.iter().cloned().map(RowKey).collect()),
        scope: wire.scope.clone(),
        mime_type: wire.mime_type.clone(),
        mime_group: wire.mime_group.clone(),
        entity_category: wire.entity_category.clone(),
        visibility: wire.visibility.clone(),
        owner: wire.owner.clone(),
        tags: wire.tags.clone(),
        ..Filter::default()
    }
}

fn ranked_ids(hits: &[RankedHit]) -> Vec<String> {
    hits.iter().map(|hit| hit.key.0.clone()).collect()
}

fn wire_ids(hits: &[VectorHit]) -> Vec<String> {
    hits.iter().map(|hit| hit.id.clone()).collect()
}

fn ranked_distances(hits: &[RankedHit]) -> Vec<Option<f32>> {
    hits.iter().map(|hit| hit.distance).collect()
}

fn wire_distances(hits: &[VectorHit]) -> Vec<Option<f32>> {
    hits.iter().map(|hit| hit.distance).collect()
}

/// The code store: the engine's write and the component's write leave the same rows, rank the same
/// way with the same L2 distances, and delete the same number of chunk rows for one content.
#[test]
fn the_code_store_answers_and_writes_what_the_engine_does() {
    let temp = tempfile::tempdir().expect("a temp dir");
    let engine_dir = temp.path().join("code-engine");
    let component_dir = temp.path().join("code-component");
    let rows = RowBatch(vec![
        VectorRow {
            parent: Some("hash-a".into()),
            text: "fn alpha() {}".into(),
            ..VectorRow::new("hash-a:0", vec![1.0, 0.0, 0.0, 0.0])
        },
        VectorRow {
            parent: Some("hash-a".into()),
            text: "fn beta() {}".into(),
            ..VectorRow::new("hash-a:1", vec![0.8, 0.6, 0.0, 0.0])
        },
        VectorRow {
            parent: Some("hash-b".into()),
            text: "fn gamma() {}".into(),
            ..VectorRow::new("hash-b:0", vec![0.0, 1.0, 0.0, 0.0])
        },
    ]);
    let engine_of_engine = engine(&engine_dir);
    engine_of_engine
        .upsert(&namespace(), Collection::Code, rows.clone())
        .expect("the engine's write");
    let component = SemanticComponent::new();
    let engine_store = store_ref(VectorStore::Code, &engine_dir);
    let component_store = store_ref(VectorStore::Code, &component_dir);
    assert_eq!(upsert(&component, &component_store, &rows.0).rows, 3);

    let query = [0.95, 0.05, 0.0, 0.0];
    let parents = vec!["hash-a".to_string()];
    let filter = VectorFilter {
        parents: Some(parents),
        ..VectorFilter::default()
    };
    let engine_hits = engine_of_engine
        .rank(&namespace(), Collection::Code, &query, &engine_filter(&filter), 2)
        .expect("the engine's ranking");
    // The same directory, read through the component: one store, two readers.
    let same_directory = search(&component, &engine_store, &query, 2, filter.clone());
    assert_eq!(wire_ids(&same_directory.hits), ranked_ids(&engine_hits));
    assert_eq!(
        wire_distances(&same_directory.hits),
        ranked_distances(&engine_hits),
        "the L2 distances travel unchanged"
    );

    // The component's own write, read back: the same row set as the engine's write of it.
    let written = search(&component, &component_store, &query, 2, filter.clone());
    assert_eq!(wire_ids(&written.hits), ranked_ids(&engine_hits));
    assert_eq!(wire_distances(&written.hits), ranked_distances(&engine_hits));

    let engine_stats = engine_of_engine
        .stats(&namespace(), Collection::Code)
        .expect("the engine's stats")
        .expect("a store");
    let component_stats = stats(&component, &engine_store);
    assert_eq!(
        (
            component_stats.dim,
            component_stats.model.as_str(),
            component_stats.rows,
            component_stats.store_version
        ),
        (
            engine_stats.dim,
            engine_stats.model.as_str(),
            engine_stats.rows,
            engine_stats.store_version
        )
    );
    assert_eq!(component_stats.rows, 3);
    assert_eq!(component_stats.model, MODEL, "an unknown preset is its own key");
    assert_eq!(component_stats.store_version, VECTOR_STORE_VER);

    // One content key is two chunk rows: the count is the rows, not the keys.
    let component_deleted = delete(&component, &component_store, &["hash-a"], VectorFilter::default());
    let engine_deleted = engine_of_engine
        .delete_counted(
            &namespace(),
            Collection::Code,
            &[RowKey("hash-a".into())],
            &Filter::default(),
        )
        .expect("the engine's delete");
    assert_eq!(component_deleted, 2);
    assert_eq!(component_deleted, engine_deleted, "identical delete counts");

    let after_engine = engine_of_engine
        .rank(&namespace(), Collection::Code, &query, &Filter::default(), 5)
        .expect("the engine's ranking after the delete");
    let after_component = search(&component, &component_store, &query, 5, VectorFilter::default());
    assert_eq!(wire_ids(&after_component.hits), ranked_ids(&after_engine));
    assert_eq!(stats(&component, &component_store).rows, 1);
}

/// The memory store: the same ranking, the same `1 - cosine` distance, the same one row per note
/// key, and the scope the filter names — a delete never widens past it.
#[test]
fn the_memory_store_answers_and_writes_what_the_engine_does() {
    let temp = tempfile::tempdir().expect("a temp dir");
    let engine_dir = temp.path().join("memory-engine");
    let component_dir = temp.path().join("memory-component");
    let note = |scope: &str, key: &str, vector: [f32; 4]| VectorRow {
        parent: Some(scope.into()),
        updated_at: Some(7),
        visibility: Some("group".into()),
        owner: Some(String::new()),
        tags: vec!["ops".into()],
        ..VectorRow::new(memory_row_key(scope, "group", "", key).0, vector.to_vec())
    };
    let rows = RowBatch(vec![
        note("scope-a", "note-1", [1.0, 0.0, 0.0, 0.0]),
        note("scope-a", "note-2", [0.0, 1.0, 0.0, 0.0]),
        note("scope-b", "note-1", [1.0, 0.0, 0.0, 0.0]),
    ]);
    let engine_of_engine = engine(&engine_dir);
    engine_of_engine
        .upsert(&namespace(), Collection::Memory, rows.clone())
        .expect("the engine's write");
    let component = SemanticComponent::new();
    let engine_store = store_ref(VectorStore::Memory, &engine_dir);
    let component_store = store_ref(VectorStore::Memory, &component_dir);
    assert_eq!(upsert(&component, &component_store, &rows.0).rows, 3);

    let filter = VectorFilter {
        scope: Some("scope-a".into()),
        visibility: Some("group".into()),
        owner: Some(String::new()),
        ..VectorFilter::default()
    };
    let query = [0.9, 0.1, 0.0, 0.0];
    let engine_hits = engine_of_engine
        .rank(&namespace(), Collection::Memory, &query, &engine_filter(&filter), 2)
        .expect("the engine's ranking");
    let same_directory = search(&component, &engine_store, &query, 2, filter.clone());
    assert_eq!(wire_ids(&same_directory.hits), ranked_ids(&engine_hits));
    assert_eq!(
        wire_distances(&same_directory.hits),
        ranked_distances(&engine_hits),
        "the memory store's distance is carried, not the score it was turned into"
    );
    assert_eq!(
        same_directory.hits[0].metadata.updated_at,
        Some(7),
        "a memory hit keeps the write it was embedded from"
    );

    let written = search(&component, &component_store, &query, 2, filter.clone());
    assert_eq!(wire_ids(&written.hits), ranked_ids(&engine_hits));
    assert_eq!(wire_distances(&written.hits), ranked_distances(&engine_hits));

    // The columns a ranking does not carry: a memory row's stamp travelled through the component's
    // write and is the same one the engine's write left.
    let identities = vec![
        memory_row_key("scope-a", "group", "", "note-1"),
        memory_row_key("scope-a", "group", "", "note-2"),
        memory_row_key("scope-b", "group", "", "note-1"),
    ];
    let engine_stamps = engine_of_engine
        .stamps(&namespace(), Collection::Memory, &identities)
        .expect("the engine's stamps");
    let component_stamps = engine(&component_dir)
        .stamps(&namespace(), Collection::Memory, &identities)
        .expect("the component's stamps");
    assert_eq!(component_stamps, engine_stamps, "identical rows, stamp included");
    assert_eq!(component_stamps.len(), 3);

    let engine_stats = engine_of_engine
        .stats(&namespace(), Collection::Memory)
        .expect("the engine's stats")
        .expect("a store");
    let component_stats = stats(&component, &engine_store);
    assert_eq!(
        (component_stats.rows, component_stats.store_version),
        (engine_stats.rows, engine_stats.store_version)
    );
    assert_eq!(component_stats.rows, 3);

    // A note of another scope shares its key; the row's identity, not the note key, is the target.
    let identity = memory_row_key("scope-a", "group", "", "note-1");
    let component_deleted = delete(&component, &component_store, &[identity.0.as_str()], filter.clone());
    let engine_deleted = engine_of_engine
        .delete_counted(
            &namespace(),
            Collection::Memory,
            &[memory_row_key("scope-a", "group", "", "note-1")],
            &engine_filter(&filter),
        )
        .expect("the engine's delete");
    assert_eq!(component_deleted, 1);
    assert_eq!(component_deleted, engine_deleted, "identical delete counts");
    let other_scope = VectorFilter {
        scope: Some("scope-b".into()),
        visibility: Some("group".into()),
        owner: Some(String::new()),
        ..VectorFilter::default()
    };
    assert_eq!(
        search(&component, &component_store, &query, 5, other_scope).hits.len(),
        1,
        "the same-key note of another scope survived"
    );
}

/// The document store: the same chunk keys and order, no distance on either side (the document
/// store records none through its hits), and a delete that removes a document row and its chunks.
#[test]
fn the_document_store_answers_and_writes_what_the_engine_does() {
    let temp = tempfile::tempdir().expect("a temp dir");
    let engine_dir = temp.path().join("docs-engine");
    let component_dir = temp.path().join("docs-component");
    let chunk = |doc: &str, ord: u32, text: &str, vector: [f32; 4]| VectorRow {
        parent: Some(doc.into()),
        ordinal: ord,
        text: text.into(),
        mime_type: Some("text/markdown".into()),
        mime_group: Some("markdown".into()),
        entity_categories: vec!["person".into()],
        ..VectorRow::new(doc_row_key(doc, ord).0, vector.to_vec())
    };
    let rows = RowBatch(vec![
        chunk("doc-a", 0, "the first chunk", [1.0, 0.0, 0.0, 0.0]),
        chunk("doc-a", 1, "the second chunk", [0.0, 1.0, 0.0, 0.0]),
        chunk("doc-b", 0, "another document", [0.0, 0.0, 1.0, 0.0]),
    ]);
    let engine_of_engine = engine(&engine_dir);
    engine_of_engine
        .upsert(&namespace(), Collection::Documents, rows.clone())
        .expect("the engine's write");
    let component = SemanticComponent::new();
    let engine_store = store_ref(VectorStore::Documents, &engine_dir);
    let component_store = store_ref(VectorStore::Documents, &component_dir);
    assert_eq!(upsert(&component, &component_store, &rows.0).rows, 3);

    let query = [0.9, 0.1, 0.0, 0.0];
    let filter = VectorFilter {
        parents: Some(vec!["doc-a".into()]),
        ..VectorFilter::default()
    };
    let engine_hits = engine_of_engine
        .rank(&namespace(), Collection::Documents, &query, &engine_filter(&filter), 2)
        .expect("the engine's ranking");
    let same_directory = search(&component, &engine_store, &query, 2, filter.clone());
    assert_eq!(wire_ids(&same_directory.hits), ranked_ids(&engine_hits));
    assert_eq!(
        wire_distances(&same_directory.hits),
        ranked_distances(&engine_hits),
        "neither side records a distance for a document chunk"
    );
    assert_eq!(
        wire_distances(&same_directory.hits),
        vec![None, None],
        "the document store ranks without a metric"
    );

    let written = search(&component, &component_store, &query, 2, filter.clone());
    assert_eq!(wire_ids(&written.hits), ranked_ids(&engine_hits));

    // Its two tables: the chunk rows and the document rows.
    let engine_stats = engine_of_engine
        .stats(&namespace(), Collection::Documents)
        .expect("the engine's stats")
        .expect("a store");
    let component_stats = stats(&component, &engine_store);
    assert_eq!(
        (component_stats.rows, component_stats.store_version),
        (engine_stats.rows, engine_stats.store_version)
    );
    assert_eq!(component_stats.rows, 5, "three chunks and two documents");

    // One document key is its document row and its chunk rows.
    let component_deleted = delete(&component, &component_store, &["doc-a"], VectorFilter::default());
    let engine_deleted = engine_of_engine
        .delete_counted(
            &namespace(),
            Collection::Documents,
            &[RowKey("doc-a".into())],
            &Filter::default(),
        )
        .expect("the engine's delete");
    assert_eq!(component_deleted, 3);
    assert_eq!(component_deleted, engine_deleted, "identical delete counts");
    let after_component = search(&component, &component_store, &query, 5, VectorFilter::default());
    let after_engine = engine_of_engine
        .rank(&namespace(), Collection::Documents, &query, &Filter::default(), 5)
        .expect("the engine's ranking after the delete");
    assert_eq!(wire_ids(&after_component.hits), ranked_ids(&after_engine));
    assert_eq!(stats(&component, &component_store).rows, 2);
}

/// A body that is not what its header declares is refused before the dataset exists: a short body
/// and a long one both leave a directory that was never created untouched.
#[test]
fn a_malformed_body_is_refused_before_the_dataset_changes() {
    let temp = tempfile::tempdir().expect("a temp dir");
    let dir = temp.path().join("untouched");
    let store = store_ref(VectorStore::Code, &dir);
    let rows = [
        VectorRow {
            parent: Some("hash-a".into()),
            ..VectorRow::new("hash-a:0", vec![1.0, 0.0, 0.0, 0.0])
        },
        VectorRow {
            parent: Some("hash-a".into()),
            ..VectorRow::new("hash-a:1", vec![0.0, 1.0, 0.0, 0.0])
        },
    ];
    let batch = VectorUpsert {
        store: store.clone(),
        rows: rows.iter().map(wire_row).collect(),
    };
    let component = SemanticComponent::new();

    let short = encode_vectors(&[vec![1.0, 0.0, 0.0, 0.0]]);
    let refused = call(&component, &Request::VectorUpsert(batch.clone()), &short).expect_err("a short body");
    assert!(refused.contains("header declares"), "{refused}");
    assert!(refused.contains("declares 32"), "{refused}");

    let long = encode_vectors(&[vec![1.0; DIM.into()], vec![0.0; DIM.into()], vec![0.0; DIM.into()]]);
    let refused = call(&component, &Request::VectorUpsert(batch), &long).expect_err("a long body");
    assert!(refused.contains("over the"), "{refused}");

    let refused = call(
        &component,
        &Request::VectorUpsert(VectorUpsert {
            store: store.clone(),
            rows: rows.iter().map(wire_row).collect(),
        }),
        &[0x00, 0x01],
    )
    .expect_err("a body shorter than one vector");
    assert!(refused.contains("header declares"), "{refused}");

    assert!(
        !dir.exists(),
        "a refused batch never reached an open, so the dataset was not created"
    );
    let stats_refused = call(
        &component,
        &Request::VectorStats(basemind_component_protocol::VectorStats { store }),
        &[],
    )
    .expect_err("a store that does not exist");
    assert!(stats_refused.contains("has been written"), "{stats_refused}");
}

/// A request whose arguments are all in its header refuses stray body bytes: a host that put them
/// there is confused about the operation, and silence would hide it.
#[test]
fn a_body_beside_a_header_only_request_is_refused() {
    let temp = tempfile::tempdir().expect("a temp dir");
    let store = store_ref(VectorStore::Code, &temp.path().join("vectors"));
    let component = SemanticComponent::new();

    let refused = call(
        &component,
        &Request::VectorStats(basemind_component_protocol::VectorStats { store: store.clone() }),
        &[0x00],
    )
    .expect_err("a body beside stats");
    assert!(refused.contains("header"), "{refused}");
    assert!(refused.contains("1 body bytes"), "{refused}");

    let refused = call(
        &component,
        &Request::VectorDelete(VectorDelete {
            store,
            keys: Vec::new(),
            filter: VectorFilter::default(),
        }),
        &[0x00],
    )
    .expect_err("a body beside a delete");
    assert!(refused.contains("header"), "{refused}");
}

/// A dataset recorded for another model or dimension is refused with both names, and a relative
/// directory is refused before anything is joined to it.
#[test]
fn a_store_of_another_model_or_dimension_is_refused_naming_both() {
    let temp = tempfile::tempdir().expect("a temp dir");
    let dir = temp.path().join("fixture-store");
    let rows = RowBatch(vec![VectorRow {
        parent: Some("hash-a".into()),
        ..VectorRow::new("hash-a:0", vec![1.0, 0.0, 0.0, 0.0])
    }]);
    engine(&dir)
        .upsert(&namespace(), Collection::Code, rows)
        .expect("the engine's write");
    let component = SemanticComponent::new();

    let mut other_model = store_ref(VectorStore::Code, &dir);
    other_model.model = "another-model".into();
    let refused = call(
        &component,
        &Request::VectorStats(basemind_component_protocol::VectorStats { store: other_model }),
        &[],
    )
    .expect_err("a store of another model");
    assert!(refused.contains(MODEL), "{refused}");
    assert!(refused.contains("another-model"), "{refused}");

    let mut other_dim = store_ref(VectorStore::Code, &dir);
    other_dim.dim = 8;
    let refused = call(
        &component,
        &Request::VectorStats(basemind_component_protocol::VectorStats { store: other_dim }),
        &[],
    )
    .expect_err("a store of another dimension");
    assert!(refused.contains("4-dimension"), "{refused}");
    assert!(refused.contains("names 8"), "{refused}");

    let mut relative = store_ref(VectorStore::Code, &dir);
    relative.dir = "relative/path".into();
    let refused = call(
        &component,
        &Request::VectorStats(basemind_component_protocol::VectorStats { store: relative }),
        &[],
    )
    .expect_err("a relative path");
    assert!(refused.contains("absolute"), "{refused}");
}
