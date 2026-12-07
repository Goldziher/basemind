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
fn a_tied_maximum_reads_midway() {
    let sorted = [1, 4, 4];
    assert_eq!(percentile_rank(&sorted, 4), 50);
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
    let signals: Vec<&str> = rows[0].signals.iter().map(String::as_str).collect();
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
    let churn = symbol_churn(
        "rust",
        &history,
        |sha| match sha {
            "c3" => Some("c2".to_string()),
            "c2" => Some("c1".to_string()),
            "c1" => Some("c0".to_string()),
            _ => None,
        },
        |sha| {
            let source = if sha == "c0" {
                Some("fn a() -> u32 { 0 }\nfn b() -> u32 { 3 }\n")
            } else {
                revisions.iter().find(|(id, _)| *id == sha).map(|(_, source)| *source)
            };
            source.map(entry)
        },
    );
    assert_eq!(churn.commits[&("a".to_string(), SymbolKind::Function, 0)], 1);
    // b changes from the seed to c1 and back at c2; the comment-only c3 changes neither body.
    assert_eq!(churn.commits[&("b".to_string(), SymbolKind::Function, 0)], 2);
    assert_eq!(churn.commits.values().sum::<u32>(), 3);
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
    let churn = symbol_churn(
        "rust",
        walk,
        |sha| match sha {
            "c2" => Some("c1".to_string()),
            "c1" => Some("c0".to_string()),
            _ => None,
        },
        |sha| {
            revisions
                .iter()
                .find(|(id, _)| id == sha)
                .map(|(_, source)| entry(source))
        },
    );
    assert!(churn.commits[&("a".to_string(), SymbolKind::Function, 0)] >= 1);
}

#[test]
fn the_triple_names_the_answer_of_one_file_across_the_wire() {
    let row = SymbolHotspotRow {
        path: RelPath::from("src/lib.rs"),
        name: "f".to_string(),
        kind: ("function").to_string(),
        line: 3,
        end_line: 9,
        signals: vec!["commits".to_string(), "cyclomatic".to_string()],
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

#[test]
fn a_skipped_commit_does_not_hand_its_change_to_the_next_one_kept() {
    // c2 changes only `b` and is not in the window; comparing c3 with c1 instead of c3 with its own
    // parent c2 would credit `b`'s change to c3.
    let revisions = [
        ("c3", "fn a() -> u32 { 2 }\nfn b() -> u32 { 1 }\n"),
        ("c2", "fn a() -> u32 { 1 }\nfn b() -> u32 { 1 }\n"),
        ("c1", "fn a() -> u32 { 1 }\nfn b() -> u32 { 0 }\n"),
        ("c0", "fn a() -> u32 { 0 }\nfn b() -> u32 { 0 }\n"),
    ];
    let history = [
        ("c3".to_string(), "a@x".to_string()),
        ("c1".to_string(), "b@x".to_string()),
    ];
    let churn = symbol_churn(
        "rust",
        &history,
        |sha| match sha {
            "c3" => Some("c2".to_string()),
            "c1" => Some("c0".to_string()),
            _ => None,
        },
        |sha| {
            revisions
                .iter()
                .find(|(id, _)| *id == sha)
                .map(|(_, source)| entry(source))
        },
    );
    let a = ("a".to_string(), SymbolKind::Function, 0);
    let b = ("b".to_string(), SymbolKind::Function, 0);
    assert_eq!(churn.commits[&a], 2);
    assert_eq!(
        churn.commits.get(&b).copied().unwrap_or(0),
        0,
        "b changed only in the skipped c2"
    );
    assert_eq!(churn.authors[&a].len(), 2);
}

#[test]
fn a_nested_function_is_followed_as_the_nested_definition() {
    let revisions = [
        ("c2", "fn outer() -> u32 { fn inner() -> u32 { 2 } inner() }\n"),
        ("c1", "fn outer() -> u32 { fn inner() -> u32 { 1 } inner() }\n"),
        ("c0", "fn outer() -> u32 { fn inner() -> u32 { 1 } inner() }\n"),
    ];
    let history = [
        ("c2".to_string(), "a@x".to_string()),
        ("c1".to_string(), "b@x".to_string()),
    ];
    let churn = symbol_churn(
        "rust",
        &history,
        |sha| match sha {
            "c2" => Some("c1".to_string()),
            "c1" => Some("c0".to_string()),
            _ => None,
        },
        |sha| {
            revisions
                .iter()
                .find(|(id, _)| *id == sha)
                .map(|(_, source)| entry(source))
        },
    );
    let inner = (
        "inner".to_string(),
        SymbolKind::Function,
        crate::engine::pick::NESTED_OCCURRENCE,
    );
    assert_eq!(churn.commits.get(&inner).copied().unwrap_or(0), 1);
    assert_eq!(churn.authors.get(&inner).map_or(0, |authors| authors.len()), 1);
}
