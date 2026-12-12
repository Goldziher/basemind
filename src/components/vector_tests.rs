//! The wire mapping of the component vector backend (ADR-0065).
//!
//! The backend is a translation and nothing else, so the translation is what is asserted: every
//! column the engine's row carries reaches the wire, the filter's parents set becomes the wire's,
//! and each store's distance convention becomes the trait's higher-is-better score.

#![cfg(feature = "documents")]

use basemind_component_protocol::VectorHit as WireHit;
use basemind_engine::vector_backend::{Collection, Filter, RowKey, VectorRow};

use super::{scored, wire_filter, wire_row};

/// A row carrying every column the engine's trait row has.
fn row() -> VectorRow {
    VectorRow {
        key: RowKey("doc\u{1}2".to_string()),
        parent: Some("doc".to_string()),
        ordinal: 2,
        vector: vec![0.5, -1.5],
        text: "the passage".to_string(),
        updated_at: Some(1_700_000_000),
        mime_type: Some("text/markdown".to_string()),
        mime_group: Some("markdown".to_string()),
        entity_categories: vec!["person".to_string()],
        visibility: Some("group".to_string()),
        owner: Some("agent".to_string()),
        tags: vec!["release".to_string()],
    }
}

#[test]
fn an_engine_row_carries_every_column_the_trait_row_has() {
    let wire = wire_row(&row());
    assert_eq!(wire.id, "doc\u{1}2");
    assert_eq!(wire.parent.as_deref(), Some("doc"));
    assert_eq!(wire.text, "the passage");
    assert_eq!(wire.metadata.ordinal, Some(2));
    assert_eq!(wire.metadata.mime_type.as_deref(), Some("text/markdown"));
    assert_eq!(wire.metadata.mime_group.as_deref(), Some("markdown"));
    assert_eq!(wire.metadata.entity_categories, ["person"]);
    assert_eq!(wire.metadata.visibility.as_deref(), Some("group"));
    assert_eq!(wire.metadata.owner.as_deref(), Some("agent"));
    assert_eq!(wire.metadata.tags, ["release"]);
    assert_eq!(wire.metadata.updated_at, Some(1_700_000_000));
}

#[test]
fn a_parents_set_becomes_the_wires_parents() {
    let filter = Filter {
        parents: Some([RowKey("a".to_string()), RowKey("b".to_string())].into_iter().collect()),
        mime_type: Some("application/pdf".to_string()),
        ..Filter::default()
    };
    let wire = wire_filter(&filter);
    let mut parents = wire.parents.clone().expect("parents");
    parents.sort();
    assert_eq!(parents, ["a", "b"]);
    assert_eq!(wire.mime_type.as_deref(), Some("application/pdf"));
}

#[test]
fn an_empty_parents_set_stays_empty() {
    let wire = wire_filter(&Filter {
        parents: Some(Default::default()),
        ..Filter::default()
    });
    assert_eq!(wire.parents, Some(Vec::new()), "naming nothing must not mean every row");
}

fn hit(distance: Option<f32>) -> WireHit {
    WireHit {
        id: "k".to_string(),
        parent: None,
        path: None,
        span: Default::default(),
        text: None,
        metadata: Default::default(),
        distance,
    }
}

#[test]
fn each_store_distance_becomes_the_traits_score() {
    let code = scored(Collection::Code, hit(Some(0.25)), 0).expect("a code distance");
    assert_eq!(code.score, -0.25);
    let memory = scored(Collection::Memory, hit(Some(0.2)), 0).expect("a memory distance");
    assert!((memory.score - 0.8).abs() < f32::EPSILON);
    let first = scored(Collection::Documents, hit(None), 0).expect("a rank");
    let third = scored(Collection::Documents, hit(None), 2).expect("a rank");
    assert_eq!(first.score, 1.0);
    assert_eq!(third.score, 1.0 / 3.0);
}

#[test]
fn a_store_that_measures_no_distance_is_refused_where_the_trait_needs_one() {
    assert!(scored(Collection::Code, hit(None), 0).is_err());
    assert!(scored(Collection::Memory, hit(None), 0).is_err());
}
