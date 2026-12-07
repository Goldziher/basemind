//! The in-memory backend's contract: namespaces are isolated, filters are typed, a dimension
//! mismatch is refused, and a sweep deletes only what the engine saw die.

use super::MemoryBackend;
use crate::vector_backend::{
    Collection, Filter, ModelId, RowBatch, RowKey, VectorBackend, VectorCapabilities, VectorNamespace, VectorRow,
    sweep_dead,
};

fn namespace(partition: &str) -> VectorNamespace {
    VectorNamespace {
        partition: partition.to_string(),
        model: ModelId("fixed".to_string()),
        dim: 2,
    }
}

fn key(name: &str) -> RowKey {
    RowKey(name.to_string())
}

fn row(name: &str, vector: [f32; 2], text: &str) -> VectorRow {
    VectorRow {
        text: text.to_string(),
        ..VectorRow::new(name, vector.to_vec())
    }
}

fn keys(hits: &[crate::vector_backend::VectorHit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.key.0.as_str()).collect()
}

fn seeded() -> (MemoryBackend, VectorNamespace) {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    let rows = RowBatch(vec![
        row("near", [1.0, 0.1], "retry the upload"),
        row("far", [0.0, 1.0], "parse a config"),
        row("mid", [1.0, 1.0], "retry parsing"),
    ]);
    backend.upsert(&ns, Collection::Code, rows).unwrap();
    (backend, ns)
}

#[test]
fn nearest_ranks_by_cosine_similarity() {
    let (backend, ns) = seeded();

    let hits = backend
        .nearest(&ns, Collection::Code, &[1.0, 0.0], &Filter::default(), 2)
        .unwrap();

    assert_eq!(keys(&hits), ["near", "mid"]);
}

#[test]
fn the_key_filter_restricts_the_candidates() {
    let (backend, ns) = seeded();
    let filter = Filter {
        keys: Some([key("far"), key("mid")].into_iter().collect()),
        ..Filter::default()
    };

    let hits = backend
        .nearest(&ns, Collection::Code, &[1.0, 0.0], &filter, 10)
        .unwrap();

    assert_eq!(keys(&hits), ["mid", "far"]);
}

#[test]
fn two_namespaces_never_see_each_others_rows() {
    let (backend, ns) = seeded();
    let other = namespace("another-repo");
    let all = [key("near"), key("far"), key("mid")];

    assert!(backend.present(&other, Collection::Code, &all).unwrap().is_empty());
    assert!(
        backend
            .nearest(&other, Collection::Code, &[1.0, 0.0], &Filter::default(), 10)
            .unwrap()
            .is_empty()
    );
    assert!(
        backend
            .lexical(&other, Collection::Code, "retry", &Filter::default(), 10, false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(backend.present(&ns, Collection::Code, &all).unwrap().len(), 3);
}

#[test]
fn a_collection_holds_only_its_own_rows() {
    let (backend, ns) = seeded();

    let present = backend.present(&ns, Collection::Documents, &[key("near")]).unwrap();

    assert!(present.is_empty());
}

#[test]
fn memory_rows_filter_on_visibility_owner_and_tags() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    let note = |name: &str, owner: &str, tags: &[&str]| VectorRow {
        visibility: Some("individual".to_string()),
        owner: Some(owner.to_string()),
        tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
        ..VectorRow::new(name, vec![1.0, 0.0])
    };
    let rows = RowBatch(vec![
        note("mine-auth", "me", &["auth"]),
        note("mine-db", "me", &["db"]),
        note("theirs-auth", "you", &["auth"]),
    ]);
    backend.upsert(&ns, Collection::Memory, rows).unwrap();
    let filter = Filter {
        visibility: Some("individual".to_string()),
        owner: Some("me".to_string()),
        tags: vec!["auth".to_string(), "ops".to_string()],
        ..Filter::default()
    };

    let hits = backend
        .nearest(&ns, Collection::Memory, &[1.0, 0.0], &filter, 10)
        .unwrap();

    assert_eq!(keys(&hits), ["mine-auth"]);
}

#[test]
fn lexical_matches_whole_terms_and_fuzzy_matches_inside_words() {
    let (backend, ns) = seeded();

    let exact = backend
        .lexical(&ns, Collection::Code, "pars", &Filter::default(), 10, false)
        .unwrap();
    let fuzzy = backend
        .lexical(&ns, Collection::Code, "pars", &Filter::default(), 10, true)
        .unwrap();

    assert!(exact.is_empty());
    assert_eq!(keys(&fuzzy), ["far", "mid"]);
}

#[test]
fn lexical_is_refused_when_the_backend_has_no_such_lane() {
    let backend = MemoryBackend::new().with_capabilities(VectorCapabilities::default());
    let ns = namespace("repo");

    let result = backend.lexical(&ns, Collection::Code, "retry", &Filter::default(), 10, false);

    assert!(result.is_err());
}

#[test]
fn a_vector_of_the_wrong_length_is_refused() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");

    let write = backend.upsert(&ns, Collection::Code, RowBatch(vec![VectorRow::new("bad", vec![1.0])]));
    let query = backend.nearest(&ns, Collection::Code, &[1.0], &Filter::default(), 1);

    assert!(write.is_err());
    assert!(query.is_err());
}

#[test]
fn a_write_is_idempotent_by_key() {
    let (backend, ns) = seeded();

    backend
        .upsert(
            &ns,
            Collection::Code,
            RowBatch(vec![row("near", [0.0, 1.0], "changed")]),
        )
        .unwrap();

    let hits = backend
        .nearest(&ns, Collection::Code, &[1.0, 0.0], &Filter::default(), 10)
        .unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(keys(&hits), ["mid", "far", "near"]);
}

#[test]
fn a_sweep_deletes_the_dead_keys() {
    let (backend, ns) = seeded();

    let deleted = sweep_dead(&backend, &ns, Collection::Code, &[key("far")]).unwrap();

    assert_eq!(deleted, 1);
    assert_eq!(backend.deleted(), [(Collection::Code, key("far"))]);
    assert!(
        backend
            .present(&ns, Collection::Code, &[key("far")])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_host_collected_backend_is_never_swept() {
    let backend = MemoryBackend::new().with_capabilities(VectorCapabilities {
        lexical: true,
        host_collected: true,
    });
    let ns = namespace("repo");
    backend
        .upsert(&ns, Collection::Code, RowBatch(vec![row("far", [0.0, 1.0], "x")]))
        .unwrap();

    let deleted = sweep_dead(&backend, &ns, Collection::Code, &[key("far")]).unwrap();

    assert_eq!(deleted, 0);
    assert!(backend.deleted().is_empty());
    assert_eq!(backend.present(&ns, Collection::Code, &[key("far")]).unwrap().len(), 1);
}

#[test]
fn a_document_row_is_present_by_its_parent_key() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    let doc = VectorRow {
        parent: Some("doc".to_string()),
        ordinal: 0,
        ..VectorRow::new("doc\u{1}0", vec![1.0, 0.0])
    };
    backend.upsert(&ns, Collection::Documents, RowBatch(vec![doc])).unwrap();

    let present = backend.present(&ns, Collection::Documents, &[key("doc")]).unwrap();

    assert_eq!(
        present.len(),
        1,
        "a document is held under its doc key, not its chunk key"
    );
}

#[test]
fn a_large_component_does_not_overflow_the_similarity() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    let rows = RowBatch(vec![row("a", [1e20, 0.0], ""), row("b", [1.0, 1.0], "")]);
    backend.upsert(&ns, Collection::Code, rows).unwrap();

    let hits = backend
        .nearest(&ns, Collection::Code, &[1.0, 0.0], &Filter::default(), 1)
        .unwrap();

    assert_eq!(keys(&hits), ["a"]);
    assert_eq!(hits[0].score, 1.0);
}

#[test]
fn a_query_is_split_on_the_same_boundaries_as_a_row() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    let rows = RowBatch(vec![
        row("file", [1.0, 0.0], "config.toml"),
        row("note", [0.0, 1.0], "retry again"),
    ]);
    backend.upsert(&ns, Collection::Code, rows).unwrap();

    for fuzzy in [false, true] {
        let dotted = backend
            .lexical(&ns, Collection::Code, "config.toml", &Filter::default(), 10, fuzzy)
            .unwrap();
        let punctuated = backend
            .lexical(&ns, Collection::Code, "retry,", &Filter::default(), 10, fuzzy)
            .unwrap();
        assert_eq!(keys(&dotted), ["file"], "fuzzy={fuzzy}");
        assert_eq!(keys(&punctuated), ["note"], "fuzzy={fuzzy}");
    }
}

/// A memory delete is located by its key and by the filter's scope, visibility and owner: a call
/// naming another tier must not remove this row, and one naming it must.
#[test]
fn a_memory_delete_honours_the_filter_that_names_its_namespace() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    let row = VectorRow {
        parent: Some("scope".to_string()),
        visibility: Some("individual".to_string()),
        owner: Some("alice".to_string()),
        ..VectorRow::new("n1", vec![1.0, 0.0])
    };
    backend.upsert(&ns, Collection::Memory, RowBatch(vec![row])).unwrap();
    let group = Filter {
        scope: Some("scope".to_string()),
        visibility: Some("group".to_string()),
        owner: Some(String::new()),
        ..Filter::default()
    };

    backend
        .delete(&ns, Collection::Memory, &[key("n1")], &group)
        .expect("delete");
    assert_eq!(
        backend.present(&ns, Collection::Memory, &[key("n1")]).unwrap().len(),
        1,
        "a delete naming another tier leaves this row"
    );

    let individual = Filter {
        visibility: Some("individual".to_string()),
        owner: Some("alice".to_string()),
        ..group
    };
    backend
        .delete(&ns, Collection::Memory, &[key("n1")], &individual)
        .expect("delete");
    assert!(
        backend
            .present(&ns, Collection::Memory, &[key("n1")])
            .unwrap()
            .is_empty(),
        "the matching filter deletes it"
    );
}

/// The write histories a host reads are bounded: a long-lived backend must not retain every key it
/// ever wrote.
#[test]
fn the_write_history_is_bounded() {
    let backend = MemoryBackend::new();
    let ns = namespace("repo");
    for index in 0..=super::HISTORY_CAP {
        let name = format!("k{index}");
        backend
            .upsert(&ns, Collection::Code, RowBatch(vec![row(&name, [1.0, 0.0], "x")]))
            .unwrap();
    }
    assert_eq!(backend.upserted().len(), super::HISTORY_CAP);
    assert_eq!(backend.upserted().last().map(|(_, key)| key.0.as_str()), Some("k4096"));
}
