//! Grading, sampling and rendering of the engine disagreement dump.

use super::*;

fn edge(use_start: u32, use_end: u32, def_start: u32, def_end: u32) -> ResolvedEdge {
    ResolvedEdge {
        use_start,
        use_end,
        def_start,
        def_end,
    }
}

fn classes(rows: &[DiffRow]) -> Vec<EdgeClass> {
    rows.iter().map(|row| row.class).collect()
}

#[test]
fn each_relation_between_two_edge_sets_has_its_class() {
    let a = [
        edge(0, 1, 10, 11),
        edge(5, 6, 20, 21),
        edge(8, 9, 30, 31),
        edge(12, 13, 40, 41),
    ];
    let b = [
        edge(0, 1, 10, 11),
        edge(5, 6, 22, 23),
        edge(8, 9, 30, 35),
        edge(16, 17, 50, 51),
    ];
    let rows = classify("m.py", &a, &b);
    assert_eq!(
        classes(&rows),
        [
            EdgeClass::Both,
            EdgeClass::SameUseDifferentDef,
            EdgeClass::RangeOnly,
            EdgeClass::OnlyA,
            EdgeClass::OnlyB,
        ]
    );
    assert_eq!(rows[1].a, Some(edge(5, 6, 20, 21)));
    assert_eq!(rows[1].b, Some(edge(5, 6, 22, 23)));
    assert_eq!(rows[3].b, None);
    assert_eq!(rows[4].a, None);
}

#[test]
fn identical_sets_are_all_both_and_empty_sets_grade_nothing() {
    let edges = [edge(0, 1, 10, 11), edge(2, 3, 10, 11)];
    assert_eq!(classes(&classify("m.py", &edges, &edges)), [EdgeClass::Both; 2]);
    assert!(classify("m.py", &[], &[]).is_empty());
}

#[test]
fn several_edges_of_one_use_are_matched_individually() {
    let a = [edge(0, 1, 10, 11), edge(0, 1, 20, 21)];
    let b = [edge(0, 1, 20, 21)];
    assert_eq!(classes(&classify("m.py", &a, &b)), [EdgeClass::Both, EdgeClass::OnlyA]);
}

fn corpus() -> Disagreements {
    let mut diff = Disagreements::default();
    let a: Vec<ResolvedEdge> = (0..20).map(|n| edge(n, n + 1, 100, 101)).collect();
    diff.add_file("b.py", &a, &[]);
    diff.add_file("a.py", &a[..2], &[edge(1, 2, 100, 101)]);
    diff
}

#[test]
fn rows_are_ordered_by_path_then_use_start() {
    let diff = corpus();
    let rows = diff.rows(EdgeClass::OnlyA);
    let keys: Vec<(&str, u32)> = rows.iter().map(|row| (row.path.as_str(), row.use_span().0)).collect();
    assert_eq!(keys[0], ("a.py", 0));
    assert_eq!(keys[1], ("b.py", 0));
    assert_eq!(keys.len(), 1 + 20);
    assert_eq!(diff.count(EdgeClass::Both), 1);
}

#[test]
fn a_sample_is_deterministic_per_seed_and_has_no_repeats() {
    let diff = corpus();
    let first = diff.sample(EdgeClass::OnlyA, 8, 7);
    assert_eq!(first, diff.sample(EdgeClass::OnlyA, 8, 7));
    assert_ne!(first, diff.sample(EdgeClass::OnlyA, 8, 8));
    let mut seen: Vec<_> = first.iter().map(|row| (row.path.clone(), row.use_span())).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 8);
    assert_eq!(diff.sample(EdgeClass::OnlyA, 500, 1).len(), 21);
}

#[test]
fn rows_render_with_empty_cells_for_a_missing_side() {
    let mut diff = Disagreements::default();
    diff.add_file("m.py", &[edge(4, 5, 1, 2)], &[edge(9, 10, 6, 7)]);
    assert_eq!(
        write_rows(&diff.rows(EdgeClass::OnlyA)),
        format!("{ROW_HEADER}\nonly_a\tm.py\t4\t5\t1\t2\t\t\n")
    );
    assert_eq!(
        write_rows(&diff.rows(EdgeClass::OnlyB)),
        format!("{ROW_HEADER}\nonly_b\tm.py\t9\t10\t\t\t6\t7\n")
    );
}

#[test]
fn the_summary_reports_every_run_and_every_class() {
    let mut diff = Disagreements::default();
    diff.add_file("m.py", &[edge(0, 1, 5, 6), edge(2, 3, 5, 6)], &[edge(0, 1, 5, 6)]);
    let runs = [
        EngineRun {
            engine: "tsg".to_string(),
            wall_ms: 120,
            peak_rss_kb: 2048,
            files: 1,
            failed_files: 0,
            edges: 2,
        },
        EngineRun {
            engine: "ty".to_string(),
            wall_ms: 300,
            peak_rss_kb: 4096,
            files: 1,
            failed_files: 1,
            edges: 1,
        },
    ];
    assert_eq!(
        write_summary(&runs, &diff),
        format!(
            "{RUN_HEADER}\ntsg\t120\t2048\t1\t0\t2\nty\t300\t4096\t1\t1\t1\n\
             class\tcount\nboth\t1\nonly_a\t1\nonly_b\t0\nsame_use_different_def\t0\nrange_only\t0\n"
        )
    );
}
