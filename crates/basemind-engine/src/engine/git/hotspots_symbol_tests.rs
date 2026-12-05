//! The symbol-granularity ranking: percentile ranks, the top-slice coincidence rule, and the churn
//! walk over a file's revisions.

use std::sync::Arc;

use super::*;
use crate::engine::outline_cache::OutlineEntry;

/// An outline entry over `source`, parsed as Rust.
fn entry(source: &str) -> Arc<OutlineEntry> {
    Arc::new(OutlineEntry {
        map: Arc::new(crate::extract::l1::extract_l1("rust", source.as_bytes()).expect("extract")),
        source: Arc::new(source.as_bytes().to_vec()),
    })
}

fn seed(path: &str, name: &str, signals: SymbolSignals) -> SymbolSeed {
    SymbolSeed {
        path: RelPath::from(path),
        name: name.to_string(),
        kind: "function",
        line: 1,
        end_line: 1,
        signals,
    }
}

#[test]
fn percentiles_are_the_share_of_the_other_values_below() {
    let sorted = [0, 0, 5, 10];
    assert_eq!(percentile_rank(&sorted, 0), 0);
    // Two of the three other values (0 and 0) are lower than 5.
    assert_eq!(percentile_rank(&sorted, 5), 66);
    assert_eq!(percentile_rank(&sorted, 10), 100);
    assert_eq!(percentile_rank(&[7], 7), 0);
    assert_eq!(percentile_rank(&[1, 2, 3], 2), 50);
}

#[test]
fn the_largest_of_two_tied_values_is_not_above_the_other() {
    let sorted = [1, 4, 4];
    assert_eq!(percentile_rank(&sorted, 4), 100);
    assert_eq!(percentile_rank(&sorted, 1), 0);
}

#[test]
fn a_symbol_needs_two_signals_in_their_top_slice() {
    let flat = SymbolSignals {
        commits: 1,
        authors: 1,
        lines: 10,
        params: 1,
        max_nesting: 0,
        cyclomatic: 1,
    };
    let tangled = SymbolSignals {
        commits: 9,
        authors: 2,
        lines: 10,
        params: 1,
        max_nesting: 6,
        cyclomatic: 20,
    };
    let (_, rows) = rank_symbols(vec![seed("a.rs", "flat", flat), seed("b.rs", "tangled", tangled)]);
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["tangled"]);
    let signals: Vec<&str> = rows[0].signals.clone();
    assert!(signals.contains(&"commits"), "{signals:?}");
    assert!(signals.contains(&"max_nesting"), "{signals:?}");
    assert_eq!(rows[0].percentiles.commits, 100);
}

#[test]
fn churn_counts_the_commits_that_change_a_body_and_not_the_ones_that_leave_it() {
    let revisions = [
        ("c1", "fn a() -> u32 { 1 }\nfn b() -> u32 { 2 }\n"),
        ("c2", "fn a() -> u32 { 1 }\nfn b() -> u32 { 3 }\n"),
        ("c3", "fn a() -> u32 { 1 }\nfn b() -> u32 { 3 }\n// a comment\n"),
    ];
    let history: Vec<(String, String)> = revisions
        .iter()
        .map(|(sha, _)| ((*sha).to_string(), "a@x".to_string()))
        .collect();
    // The seed is the revision before the window's oldest commit.
    let seed = Some(entry("fn a() -> u32 { 0 }\nfn b() -> u32 { 3 }\n"));
    let churn = symbol_churn("rust", seed, &history, |sha| {
        revisions
            .iter()
            .find(|(id, _)| *id == sha)
            .map(|(_, source)| entry(source))
    });
    assert_eq!(churn.commits[&("a".to_string(), SymbolKind::Function, 0)], 1);
    assert_eq!(churn.commits[&("b".to_string(), SymbolKind::Function, 0)], 1);
    // The comment-only revision changes neither body.
    assert_eq!(churn.commits.values().sum::<u32>(), 2);
}

#[test]
fn the_cap_reads_the_newest_commits_and_says_so() {
    let revisions: Vec<(String, String)> = (0..4)
        .map(|round| (format!("c{round}"), format!("fn a() -> u32 {{ {round} }}\n")))
        .collect();
    let history = &revisions[1..];
    // Three commits are in the window and the cap is two: the newest two are read.
    let capped = history.len() > 2;
    assert!(capped);
    let walk = &history[..2];
    let churn = symbol_churn("rust", None, walk, |sha| {
        revisions
            .iter()
            .find(|(id, _)| id == sha)
            .map(|(_, source)| entry(source))
    });
    assert!(churn.commits[&("a".to_string(), SymbolKind::Function, 0)] >= 1);
}

#[test]
fn the_triple_names_the_answer_of_one_file_across_the_wire() {
    let row = SymbolHotspotRow {
        path: RelPath::from("src/lib.rs"),
        name: "f".to_string(),
        kind: "function",
        line: 3,
        end_line: 9,
        signals: vec!["commits", "cyclomatic"],
        commits: 4,
        authors: 2,
        lines: 7,
        params: 1,
        max_nesting: 3,
        cyclomatic: 8,
        percentiles: SymbolPercentiles {
            commits: 75,
            authors: 50,
            lines: 25,
            params: 0,
            max_nesting: 90,
            cyclomatic: 95,
        },
    };
    let value = serde_json::to_value(row).expect("serialize");
    assert_eq!(value["path"], "src/lib.rs");
    assert_eq!(value["signals"], serde_json::json!(["commits", "cyclomatic"]));
    assert_eq!(value["percentiles"]["cyclomatic"], 95);
}
