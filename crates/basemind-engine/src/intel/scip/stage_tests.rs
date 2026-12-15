use super::super::fixture::{Doc, def, encode_index, encode_metadata, file_uri, reference};
use super::*;
use crate::config::ExternalIndexEntry;
use crate::index::view::IndexView;
use crate::intel::model::{FileResolvedRefs, ResolvedEdge};
use crate::store::{FileEntry, VIEW_WORKING, init_isolated_cache};

const FOO: &str = "scip-go gomod m v1 a/Foo().";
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
    let index = encode_index(
        Some(encode_metadata("scip-go", &file_uri(&root))),
        &[
            Doc::new("a.go", vec![def(2, 5, 8, FOO)]).with_text(A_GO),
            Doc::new("b.go", vec![reference(2, 15, 18, FOO)]).with_text(B_GO),
        ],
    );
    std::fs::write(root.join("index.scip"), index).expect("write index");
    let mut store = Store::open(&root, VIEW_WORKING).expect("open store");
    store.upsert("a.go", entry(A_GO.len()));
    store.upsert("b.go", entry(B_GO.len()));
    Fixture { _tmp: tmp, root, store }
}

fn config(enabled: bool) -> ExternalIndexesConfig {
    ExternalIndexesConfig {
        enabled,
        index: vec![ExternalIndexEntry {
            path: "index.scip".to_string(),
            format: ExternalIndexFormat::Scip,
            languages: Vec::new(),
            command: None,
            args: Vec::new(),
            max_mb: 8,
        }],
        ..ExternalIndexesConfig::default()
    }
}

fn run(fixture: &Fixture, config: &ExternalIndexesConfig) -> StageOutcome {
    let index_db = fixture.store.index_db.as_ref().expect("index db");
    run_stage(&StageInputs {
        root: &fixture.root,
        store: &fixture.store,
        index_db,
        config,
        commits_behind: &|_| None,
        reuse_unchanged: false,
    })
}

fn run_reusing(fixture: &Fixture, config: &ExternalIndexesConfig) -> StageOutcome {
    let index_db = fixture.store.index_db.as_ref().expect("index db");
    run_stage(&StageInputs {
        root: &fixture.root,
        store: &fixture.store,
        index_db,
        config,
        commits_behind: &|_| None,
        reuse_unchanged: true,
    })
}

fn stored(fixture: &Fixture) -> Option<IngestRecord> {
    IngestRecord::stored(fixture.store.index_db.as_ref().expect("index db"), "index.scip")
}

fn definition_of(fixture: &Fixture, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
    let index_db = fixture.store.index_db.as_ref().expect("index db");
    index_db
        .view()
        .definition_of(&RelPath::from(use_rel), use_start)
        .map(|(path, start)| (path.to_string(), start))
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

#[test]
fn with_the_default_configuration_the_stage_reads_nothing() {
    let fixture = fixture();
    seed_engine_edge(&fixture);
    let outcome = run(&fixture, &ExternalIndexesConfig::default());
    assert!(outcome.indexes.is_empty());
    assert!(outcome.reresolve.is_empty());
    assert!(outcome.committed);
    assert_eq!(
        definition_of(&fixture, "b.go", 26),
        Some(("b.go".to_string(), 0)),
        "engine edge untouched"
    );
}

#[test]
fn a_disabled_table_with_entries_still_reads_nothing() {
    let fixture = fixture();
    let outcome = run(&fixture, &config(false));
    assert!(outcome.indexes.is_empty());
    assert_eq!(definition_of(&fixture, "b.go", 26), None);
}

#[test]
fn an_enabled_index_replaces_the_engine_edge_of_a_covered_use() {
    let fixture = fixture();
    seed_engine_edge(&fixture);
    let outcome = run(&fixture, &config(true));
    assert!(outcome.committed);
    assert!(outcome.reresolve.is_empty());
    let IndexRun::Ingested(report) = &outcome.indexes[0].run else {
        panic!("expected an ingest, got {:?}", outcome.indexes[0].run);
    };
    assert_eq!(report.edges, 1);
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn ingesting_twice_leaves_the_same_edges() {
    let fixture = fixture();
    run(&fixture, &config(true));
    run(&fixture, &config(true));
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn a_file_edited_after_indexing_withdraws_the_edges_into_it_and_asks_for_the_engine_again() {
    let fixture = fixture();
    run(&fixture, &config(true));
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));

    std::fs::write(fixture.root.join("a.go"), "package a\n\n// moved\nfunc Foo() {}\n").expect("edit");
    let outcome = run(&fixture, &config(true));
    assert_eq!(
        definition_of(&fixture, "b.go", 26),
        None,
        "no edge may point at the old span"
    );
    assert_eq!(outcome.reresolve, vec!["b.go".to_string()]);
    let IndexRun::Ingested(report) = &outcome.indexes[0].run else {
        panic!("expected an ingest");
    };
    assert_eq!(report.stale_paths, vec!["a.go".to_string()]);
}

#[test]
fn a_missing_index_is_a_skip_with_a_warning_not_a_failure() {
    let fixture = fixture();
    std::fs::remove_file(fixture.root.join("index.scip")).expect("remove");
    let outcome = run(&fixture, &config(true));
    assert!(outcome.committed);
    let IndexRun::Skipped(reason) = &outcome.indexes[0].run else {
        panic!("expected a skip");
    };
    assert!(reason.contains("does not exist"), "{reason}");
}

#[test]
fn a_damaged_index_fails_that_index_only() {
    let fixture = fixture();
    std::fs::write(fixture.root.join("index.scip"), b"\x12\xff\xff\xff").expect("write");
    let outcome = run(&fixture, &config(true));
    assert!(
        matches!(outcome.indexes[0].run, IndexRun::Failed(_)),
        "{:?}",
        outcome.indexes[0].run
    );
    assert!(outcome.committed);
}

#[test]
fn a_compiler_index_that_cannot_be_read_fails_that_index_only() {
    for format in [ExternalIndexFormat::Hiedb, ExternalIndexFormat::Indexstore] {
        let fixture = fixture();
        let mut config = config(true);
        config.index[0].format = format;
        if format == ExternalIndexFormat::Indexstore {
            let store = fixture.root.join("store");
            std::fs::create_dir(&store).expect("store dir");
            std::fs::write(store.join("garbage"), b"not a store").expect("write");
            config.index[0].path = "store".to_string();
        }
        let outcome = run(&fixture, &config);
        assert!(
            matches!(&outcome.indexes[0].run, IndexRun::Failed(_)),
            "{}: {:?}",
            format.as_str(),
            outcome.indexes[0].run
        );
        assert!(outcome.committed);
    }
}

#[test]
fn an_index_far_behind_head_is_reported_stale_and_still_used() {
    use crate::intel::external_index::staleness::{Sidecar, write_sidecar};
    let fixture = fixture();
    write_sidecar(
        &fixture.root.join("index.scip"),
        &Sidecar {
            head: "abc".to_string(),
            tool: "scip-go".to_string(),
        },
    )
    .expect("sidecar");
    let index_db = fixture.store.index_db.as_ref().expect("index db");
    let outcome = run_stage(&StageInputs {
        root: &fixture.root,
        store: &fixture.store,
        index_db,
        config: &config(true),
        commits_behind: &|head| (head == "abc").then_some(51),
        reuse_unchanged: false,
    });
    assert!(
        outcome.indexes[0]
            .staleness_note
            .as_deref()
            .expect("note")
            .contains("51 commits behind")
    );
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn an_index_unchanged_since_its_ingest_is_left_alone_when_the_edges_are_in_place() {
    let fixture = fixture();
    run(&fixture, &config(true));
    let outcome = run_reusing(&fixture, &config(true));
    assert!(
        matches!(&outcome.indexes[0].run, IndexRun::Skipped(reason) if reason == UNCHANGED_REASON),
        "{:?}",
        outcome.indexes[0].run
    );
    assert!(outcome.committed);
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn an_index_never_ingested_is_read_even_when_unchanged_indexes_may_be_reused() {
    let fixture = fixture();
    let outcome = run_reusing(&fixture, &config(true));
    assert!(
        matches!(outcome.indexes[0].run, IndexRun::Ingested(_)),
        "{:?}",
        outcome.indexes[0].run
    );
    assert_eq!(definition_of(&fixture, "b.go", 26), Some(("a.go".to_string(), 16)));
}

#[test]
fn without_the_edges_in_place_an_unchanged_index_is_read_again() {
    let fixture = fixture();
    run(&fixture, &config(true));
    let outcome = run(&fixture, &config(true));
    assert!(matches!(outcome.indexes[0].run, IndexRun::Ingested(_)));
}

#[test]
fn a_rebuilt_index_is_read_again() {
    let fixture = fixture();
    run(&fixture, &config(true));
    let rebuilt = std::fs::read(fixture.root.join("index.scip")).expect("read");
    let mut padded = rebuilt;
    padded.push(0);
    std::fs::write(fixture.root.join("index.scip"), padded).expect("write");
    let outcome = run_reusing(&fixture, &config(true));
    assert!(
        matches!(outcome.indexes[0].run, IndexRun::Ingested(_) | IndexRun::Failed(_)),
        "a changed file is not skipped as unchanged: {:?}",
        outcome.indexes[0].run
    );
}

#[test]
fn narrowing_the_languages_of_an_entry_reads_the_index_again() {
    let fixture = fixture();
    run(&fixture, &config(true));
    let mut narrowed = config(true);
    narrowed.index[0].languages = vec!["go".to_string()];
    let outcome = run_reusing(&fixture, &narrowed);
    assert!(
        matches!(outcome.indexes[0].run, IndexRun::Ingested(_)),
        "{:?}",
        outcome.indexes[0].run
    );
}

#[test]
fn a_failed_index_is_read_again_not_reused() {
    let fixture = fixture();
    std::fs::write(fixture.root.join("index.scip"), b"\x12\xff\xff\xff").expect("write");
    run(&fixture, &config(true));
    assert_eq!(stored(&fixture).map(|record| record.state), Some(IngestState::Failed));
    let outcome = run_reusing(&fixture, &config(true));
    assert!(
        matches!(outcome.indexes[0].run, IndexRun::Failed(_)),
        "{:?}",
        outcome.indexes[0].run
    );
}

#[test]
fn the_record_of_an_ingest_holds_its_counts() {
    let fixture = fixture();
    let outcome = run(&fixture, &config(true));
    let IndexRun::Ingested(report) = &outcome.indexes[0].run else {
        panic!("expected an ingest");
    };
    let record = stored(&fixture).expect("a record");
    assert_eq!(record.state, IngestState::Ingested);
    assert_eq!(record.documents, report.documents);
    assert_eq!(record.edges, 1);
    assert_eq!(record.stale, 0);
    assert!(!record.fingerprint.is_empty());
}

#[test]
fn a_missing_index_leaves_a_skipped_record_with_the_reason() {
    let fixture = fixture();
    std::fs::remove_file(fixture.root.join("index.scip")).expect("remove");
    run(&fixture, &config(true));
    let record = stored(&fixture).expect("a record");
    assert_eq!(record.state, IngestState::Skipped);
    assert!(record.note.expect("note").contains("does not exist"));
}
