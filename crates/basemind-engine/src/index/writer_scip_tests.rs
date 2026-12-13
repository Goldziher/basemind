use tempfile::TempDir;

use super::*;
use crate::index::IndexDb;
use crate::intel::model::{FileResolvedRefs, ResolvedEdge};

fn fresh_db() -> (TempDir, IndexDb) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = IndexDb::open(dir.path()).expect("open");
    (dir, db)
}

fn engine_edges(db: &IndexDb, rel: &RelPath, edges: &[(u32, u32)]) {
    let mut refs = FileResolvedRefs::new("go");
    refs.intra = edges
        .iter()
        .map(|(use_start, def_start)| ResolvedEdge {
            use_start: *use_start,
            use_end: use_start + 3,
            def_start: *def_start,
            def_end: def_start + 3,
        })
        .collect();
    let mut writer = db.writer();
    writer.upsert_resolved_file(rel, &refs).expect("stage");
    writer.commit().expect("commit");
}

/// `(use_start, def_path, def_start, provenance)` of every `refs_by_path` row, sorted.
fn path_rows(db: &IndexDb) -> Vec<(u32, String, u32, Vec<u8>)> {
    let mut rows: Vec<_> = db
        .refs_by_path
        .raw()
        .iter()
        .map(|guard| {
            let (key, value) = guard.into_inner().expect("row");
            let (_, use_start, def_path, def_start) = keys::parse_ref_by_path(&key).expect("key");
            (use_start, def_path.to_string(), def_start, value.to_vec())
        })
        .collect();
    rows.sort();
    rows
}

fn def_rows(db: &IndexDb) -> usize {
    db.refs_by_def.raw().iter().count()
}

fn row(use_start: u32, def_path: &str, def_start: u32) -> ScipEdgeRow {
    ScipEdgeRow {
        use_start,
        def_path: RelPath::from(def_path),
        def_start,
    }
}

fn apply(db: &IndexDb, rel: &RelPath, rows: &[ScipEdgeRow]) -> ReplaceOutcome {
    let mut writer = db.writer();
    let outcome = writer.replace_with_scip_edges(rel, rows).expect("replace");
    writer.commit().expect("commit");
    outcome
}

#[test]
fn scip_edges_land_in_both_partitions_with_their_provenance() {
    let (_dir, db) = fresh_db();
    let rel = RelPath::from("b.go");
    let outcome = apply(&db, &rel, &[row(26, "a.go", 16)]);
    assert_eq!(outcome, ReplaceOutcome::default());
    assert_eq!(
        path_rows(&db),
        vec![(26, "a.go".to_string(), 16, vec![PROVENANCE_SCIP])]
    );
    assert_eq!(def_rows(&db), 1);
}

#[test]
fn a_covered_use_loses_the_engine_edge_and_an_uncovered_one_keeps_it() {
    let (_dir, db) = fresh_db();
    let rel = RelPath::from("b.go");
    engine_edges(&db, &rel, &[(10, 1), (50, 2)]);
    let outcome = apply(&db, &rel, &[row(10, "a.go", 16)]);
    assert_eq!(outcome.engine_replaced, 1);
    assert_eq!(outcome.scip_orphaned, 0);
    assert_eq!(
        path_rows(&db),
        vec![
            (10, "a.go".to_string(), 16, vec![PROVENANCE_SCIP]),
            (50, "b.go".to_string(), 2, Vec::new()),
        ]
    );
    assert_eq!(def_rows(&db), 2);
}

#[test]
fn an_engine_edge_that_scip_also_names_is_kept_and_marked_as_scip() {
    let (_dir, db) = fresh_db();
    let rel = RelPath::from("b.go");
    engine_edges(&db, &rel, &[(10, 1)]);
    let outcome = apply(&db, &rel, &[row(10, "b.go", 1)]);
    assert_eq!(outcome, ReplaceOutcome::default());
    assert_eq!(path_rows(&db), vec![(10, "b.go".to_string(), 1, vec![PROVENANCE_SCIP])]);
    assert_eq!(def_rows(&db), 1);
}

#[test]
fn applying_the_same_edges_again_stages_nothing() {
    let (_dir, db) = fresh_db();
    let rel = RelPath::from("b.go");
    apply(&db, &rel, &[row(26, "a.go", 16)]);
    let mut writer = db.writer();
    let outcome = writer
        .replace_with_scip_edges(&rel, &[row(26, "a.go", 16)])
        .expect("replace");
    assert_eq!(outcome, ReplaceOutcome::default());
    assert_eq!(writer.staged_bytes(), 0);
}

#[test]
fn a_changed_target_replaces_the_scip_row_without_counting_it_as_orphaned() {
    let (_dir, db) = fresh_db();
    let rel = RelPath::from("b.go");
    apply(&db, &rel, &[row(26, "a.go", 16)]);
    let outcome = apply(&db, &rel, &[row(26, "c.go", 40)]);
    assert_eq!(outcome, ReplaceOutcome::default(), "the use keeps a SCIP edge");
    assert_eq!(
        path_rows(&db),
        vec![(26, "c.go".to_string(), 40, vec![PROVENANCE_SCIP])]
    );
    assert_eq!(def_rows(&db), 1);
}

#[test]
fn retracting_removes_scip_rows_and_leaves_the_engines() {
    let (_dir, db) = fresh_db();
    let rel = RelPath::from("b.go");
    engine_edges(&db, &rel, &[(50, 2)]);
    apply(&db, &rel, &[row(10, "a.go", 16)]);
    let outcome = apply(&db, &rel, &[]);
    assert_eq!(outcome.scip_orphaned, 1);
    assert_eq!(path_rows(&db), vec![(50, "b.go".to_string(), 2, Vec::new())]);
    assert_eq!(def_rows(&db), 1);
}

#[test]
fn rows_of_other_files_are_untouched() {
    let (_dir, db) = fresh_db();
    apply(&db, &RelPath::from("c.go"), &[row(5, "a.go", 16)]);
    apply(&db, &RelPath::from("b.go"), &[row(26, "a.go", 16)]);
    apply(&db, &RelPath::from("b.go"), &[]);
    assert_eq!(path_rows(&db), vec![(5, "a.go".to_string(), 16, vec![PROVENANCE_SCIP])]);
}

#[test]
fn provenance_is_recognised_only_as_the_single_marker_byte() {
    assert!(is_scip_provenance(&[PROVENANCE_SCIP]));
    assert!(!is_scip_provenance(&[]));
    assert!(!is_scip_provenance(&[PROVENANCE_SCIP, 0]));
}
