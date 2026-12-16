use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::engine::types::code::CodeSymbolsParams;
use crate::store::{Store, VIEW_WORKING};

const NAME: &str = "exact_lane_probe";

fn params(limit: u32) -> CodeSymbolsParams {
    CodeSymbolsParams {
        name: NAME.to_string(),
        kind: None,
        path: None,
        language: None,
        fuzzy: None,
        limit: Some(limit),
        cursor: None,
        max_tokens: None,
        changed: None,
    }
}

/// Three files define `NAME` (one of them twice), one holds a prefix match, one a substring match,
/// and twenty-five define nothing related.
fn corpus(root: &Path) {
    let defining = |extra: &str| format!("pub fn {NAME}() {{}}\n{extra}");
    std::fs::write(root.join("a_one.rs"), defining("pub struct ExactLaneKeepA;\n")).unwrap();
    std::fs::write(
        root.join("b_two.rs"),
        defining(&format!("pub fn {NAME}_second() {{}}\n")),
    )
    .unwrap();
    std::fs::write(
        root.join("c_three.rs"),
        format!("pub struct Holder;\nimpl Holder {{ pub fn {NAME}(&self) {{}} }}\npub fn {NAME}() {{}}\n"),
    )
    .unwrap();
    std::fs::write(root.join("d_prefix.rs"), format!("pub fn {NAME}_tail() {{}}\n")).unwrap();
    std::fs::write(root.join("e_substring.rs"), format!("pub fn head_{NAME}() {{}}\n")).unwrap();
    for n in 0..25 {
        std::fs::write(
            root.join(format!("filler_{n:02}.rs")),
            format!("pub fn exact_lane_filler_{n:02}() {{}}\n"),
        )
        .unwrap();
    }
}

fn workspace(root: &Path) -> Workspace {
    crate::store::init_isolated_cache();
    let mut store = Store::open(root, VIEW_WORKING).expect("store");
    crate::scanner::scan(
        root,
        &mut store,
        &crate::config::ConfigV1::with_defaults(),
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Inline,
        crate::retrieval_wiring::backend(),
    )
    .expect("scan");
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        crate::engine::workspace::OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

fn rows(response: &SearchResponse) -> Vec<(String, u32)> {
    response
        .results
        .iter()
        .map(|hit| (hit.path.to_string(), hit.line))
        .collect()
}

#[test]
fn exact_symbol_lookup_decodes_only_hit_outlines() {
    let tmp = tempfile::tempdir().unwrap();
    corpus(tmp.path());
    let ws = workspace(tmp.path());
    let before = ws.cache.load_full().l1_cache().misses();

    let response = ws.code_symbols(params(2)).expect("code_symbols");

    let decoded = ws.cache.load_full().l1_cache().misses() - before;
    assert_eq!(
        decoded, 3,
        "only the three files defining the name are decoded, not all 30"
    );
    assert_eq!(
        rows(&response),
        vec![("a_one.rs".to_string(), 1), ("b_two.rs".to_string(), 1)]
    );
    assert!(response.next_cursor.is_some());
    assert_eq!(response.total, Some(4), "four exact definitions, a lower bound");
    assert!(response.truncated, "the lower ranks were not counted");
}

#[test]
fn the_fast_path_ranks_exactly_as_the_term_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    corpus(tmp.path());
    let ws = workspace(tmp.path());
    let cache = ws.cache.load_full();
    let finder = memchr::memmem::Finder::new(NAME.as_bytes());
    let functions = Some(SymbolKind::Function);

    for (kind, skip_c) in [(None, false), (functions, false), (functions, true)] {
        let selected = |path: &RelPath| !(skip_c && path.as_bytes() == b"c_three.rs");
        let (swept, _) = sweep_literals(&cache, &finder, NAME.as_bytes(), kind, usize::MAX, &selected);
        let expected: Vec<_> = swept[0].iter().map(|c| (c.path.clone(), c.symbol)).collect();
        let fast = exact_candidates(&ws, &cache, NAME, kind, &selected).expect("the index answers");
        let fast: Vec<_> = fast.iter().map(|c| (c.path.clone(), c.symbol)).collect();
        assert!(!expected.is_empty());
        assert_eq!(fast, expected, "kind {kind:?}");
    }
}

#[test]
fn pages_through_the_fast_path_and_the_sweep_list_every_match_once_in_rank_order() {
    let tmp = tempfile::tempdir().unwrap();
    corpus(tmp.path());
    let ws = workspace(tmp.path());

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let response = ws
            .code_symbols(CodeSymbolsParams { cursor, ..params(2) })
            .expect("code_symbols");
        seen.extend(rows(&response));
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }

    let all = ws.code_symbols(params(100)).expect("code_symbols");
    assert_eq!(seen, rows(&all));
    assert_eq!(
        seen.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(),
        [
            "a_one.rs",
            "b_two.rs",
            "c_three.rs",
            "c_three.rs",
            "b_two.rs",
            "d_prefix.rs",
            "e_substring.rs"
        ]
    );
}

type Ranked = (Vec<Vec<(RelPath, usize)>>, usize);

fn ranked(literal: LiteralRanks<'_>, found: usize) -> Ranked {
    let ranks = literal
        .iter()
        .map(|rank| rank.iter().map(|c| (c.path.clone(), c.symbol)).collect())
        .collect();
    (ranks, found)
}

/// The name list answers every rank, order and count the term sweep does, for exact, prefix,
/// substring and absent needles, a kind filter and a path filter, and for a `want` that cuts a rank.
#[test]
fn the_name_list_ranks_exactly_as_the_term_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    corpus(tmp.path());
    let ws = workspace(tmp.path());
    let cache = ws.cache.load_full();
    cache.terms();
    assert!(cache.names().is_some(), "building the term index makes the name list");

    let functions = Some(SymbolKind::Function);
    let needles = [
        NAME,
        "exact_lane_probe_",
        "lane_probe",
        "exact_lane_filler_0",
        "Holder",
        "zzz_absent",
    ];
    for needle in needles {
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        for (kind, skip_c, want) in [
            (None, false, usize::MAX),
            (functions, false, usize::MAX),
            (functions, true, usize::MAX),
            (None, false, 1),
        ] {
            let selected = |path: &RelPath| !(skip_c && path.as_bytes() == b"c_three.rs");
            let (swept, found) = sweep_literals(&cache, &finder, needle.as_bytes(), kind, want, &selected);
            let (named, named_found) =
                named_literals(&ws, &cache, &finder, kind, want, &selected).expect("the name list answers");
            assert_eq!(
                ranked(named, named_found),
                ranked(swept, found),
                "needle {needle:?} kind {kind:?} skip_c {skip_c} want {want}"
            );
        }
    }
}
