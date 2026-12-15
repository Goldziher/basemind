use std::collections::BTreeSet;

use super::super::compiler_edges::{Site, SiteEdge};
use super::super::stage::{StageInputs, StageOutcome};
use super::*;
use crate::config::ExternalIndexesConfig;
use crate::index::view::IndexView;
use crate::intel::model::{FileResolvedRefs, ResolvedEdge};
use crate::path::RelPath;
use crate::store::{FileEntry, Store, VIEW_WORKING, init_isolated_cache};

const A_GO: &str = "package a\n\nfunc Foo() {}\n";
const B_GO: &str = "package b\n\nfunc Bar() { a.Foo() }\n";

struct Fixture {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    store: Store,
}

fn entry(size: usize) -> FileEntry {
    FileEntry {
        hash_hex: "0".repeat(64),
        language: "go".to_string(),
        size_bytes: size as u64,
        mtime: 0,
        extract_epoch: 0,
        content_key: None,
        lines: 0,
        git_oid: None,
        chunk_stamp: None,
    }
}

fn fixture() -> Fixture {
    init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical");
    std::fs::write(root.join("a.go"), A_GO).expect("write");
    std::fs::write(root.join("b.go"), B_GO).expect("write");
    let mut store = Store::open(&root, VIEW_WORKING).expect("open store");
    store.upsert("a.go", entry(A_GO.len()));
    store.upsert("b.go", entry(B_GO.len()));
    Fixture { _tmp: tmp, root, store }
}

fn seed_engine_edge(fixture: &Fixture) {
    let index_db = fixture.store.index_db.as_ref().expect("index db");
    let mut refs = FileResolvedRefs::new("go");
    refs.intra = vec![ResolvedEdge {
        use_start: 26,
        use_end: 29,
        def_start: 0,
        def_end: 3,
    }];
    let mut writer = index_db.writer();
    writer
        .upsert_resolved_file(&RelPath::from("b.go"), &refs)
        .expect("stage");
    writer.commit().expect("commit");
}

fn definition_of(fixture: &Fixture, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
    let index_db = fixture.store.index_db.as_ref().expect("index db");
    index_db
        .view()
        .definition_of(&RelPath::from(use_rel), use_start)
        .map(|(path, start)| (path.to_string(), start))
}

fn site(path: &str, line: u32, column: u32) -> Site {
    Site {
        path: path.to_string(),
        line,
        column,
    }
}

/// `Foo` in `b.go` bound to its definition in `a.go`, as a compiler prints them.
fn foo_edges() -> Vec<SiteEdge> {
    vec![SiteEdge {
        use_site: site("b.go", 3, 16),
        def_site: site("a.go", 3, 6),
    }]
}

fn stage_edges(fixture: &Fixture, edges: &[SiteEdge]) -> StageOutcome {
    let config = ExternalIndexesConfig::default();
    let inputs = StageInputs {
        root: &fixture.root,
        store: &fixture.store,
        index_db: fixture.store.index_db.as_ref().expect("index db"),
        config: &config,
        commits_behind: &|_| None,
        reuse_unchanged: false,
    };
    let sources = StoreSources {
        root: &fixture.root,
        store: &fixture.store,
    };
    let conversion = convert(&fixture.root, edges, PositionEncoding::Utf8, None, &sources);
    let mut outcome = StageOutcome {
        committed: true,
        ..StageOutcome::default()
    };
    stage(&inputs, &mut outcome, &conversion, &BTreeSet::from(["go"]));
    outcome
}

#[test]
fn a_compiler_edge_replaces_the_engine_edge_of_its_use() {
    let fixture = fixture();
    seed_engine_edge(&fixture);
    let outcome = stage_edges(&fixture, &foo_edges());
    assert!(outcome.committed);
    assert!(outcome.reresolve.is_empty());
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn staging_twice_leaves_the_same_edge() {
    let fixture = fixture();
    stage_edges(&fixture, &foo_edges());
    stage_edges(&fixture, &foo_edges());
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn a_file_the_index_no_longer_has_an_edge_for_is_withdrawn_and_asked_for_again() {
    let fixture = fixture();
    stage_edges(&fixture, &foo_edges());
    let outcome = stage_edges(&fixture, &[]);
    assert_eq!(definition_of(&fixture, "b.go", 26), None);
    assert_eq!(outcome.reresolve, vec!["b.go".to_string()]);
}

#[test]
fn a_file_outside_the_index_languages_keeps_its_edges() {
    let fixture = fixture();
    stage_edges(&fixture, &foo_edges());
    let config = ExternalIndexesConfig::default();
    let inputs = StageInputs {
        root: &fixture.root,
        store: &fixture.store,
        index_db: fixture.store.index_db.as_ref().expect("index db"),
        config: &config,
        commits_behind: &|_| None,
        reuse_unchanged: false,
    };
    let mut outcome = StageOutcome {
        committed: true,
        ..StageOutcome::default()
    };
    stage(
        &inputs,
        &mut outcome,
        &Conversion::default(),
        &BTreeSet::from(["haskell"]),
    );
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}
