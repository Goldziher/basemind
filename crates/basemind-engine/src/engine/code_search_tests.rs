//! Hit hydration of `code_search`: a hit cites the paths that hold its content now, and each
//! sidecar is decoded once per query.

use std::path::Path;

use super::*;
use crate::config::ConfigV1;
use crate::engine::types::search::CodeSearchParams;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::search::bm25::bm25_search;

const BODY: &str = "/// Retry a failed upload with exponential backoff.\npub fn retry_upload(attempts: u32) -> u32 {\n    \
                    attempts * 2\n}\n";

pub(super) fn scanned(root: &Path) -> Store {
    crate::store::init_isolated_cache();
    let cfg = ConfigV1::with_defaults();
    let mut store = Store::open(root, crate::store::VIEW_WORKING).expect("open");
    scan(
        root,
        &mut store,
        &cfg,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::retrieval_wiring::backend(),
    )
    .expect("scan");
    store
}

pub(super) const UNFILTERED: Filters<'static> = Filters {
    tool: "code_search",
    path: None,
    language: None,
};

pub(super) fn keyword_seeds(store: &Store, query: &str) -> Vec<CodeSearchHit> {
    let db = store.index_db.as_ref().expect("index db");
    bm25_search(&db.view(), query, 50)
        .into_iter()
        .map(|hit| seed(hit.chunk_id))
        .collect()
}

pub(super) fn read_only_workspace(store: Store, root: &Path) -> Workspace {
    use std::sync::Arc;

    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).unwrap()),
        None,
        crate::engine::workspace::OpenOptions {
            background: false,
            read_only: true,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

#[test]
fn a_renamed_file_is_cited_at_its_new_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("old.rs"), BODY).unwrap();
    drop(scanned(dir.path()));
    std::fs::rename(dir.path().join("old.rs"), dir.path().join("new.rs")).unwrap();
    let store = scanned(dir.path());

    let hydrated = hydrate_hits(
        &store,
        keyword_seeds(&store, "retry upload"),
        10,
        0,
        &UNFILTERED,
        None,
        &|| false,
    )
    .expect("hydrated");

    assert!(!hydrated.hits.is_empty(), "the keyword lane finds the chunk");
    for hit in &hydrated.hits {
        assert_eq!(hit.path, "new.rs", "{hit:?}");
        assert!(hit.also_at.is_empty(), "{hit:?}");
    }
    assert_eq!(hydrated.omitted, 0);
}

/// A blank query names nothing, so every lane refuses it as the caller's argument instead of
/// answering an empty page a caller would read as "nothing matches".
#[test]
fn code_search_rejects_blank_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), BODY).unwrap();
    let workspace = super::tests::read_only_workspace(scanned(dir.path()), dir.path());
    for query in ["", "   ", "\t\n"] {
        for lane in ["hybrid", "keyword", "semantic"] {
            let params = CodeSearchParams {
                query: query.to_string(),
                lane: Some(lane.to_string()),
                path: None,
                language: None,
                limit: Some(5),
                cursor: None,
                max_tokens: None,
                changed: None,
                near_path: None,
                near_line: None,
                near_symbol: None,
                snippet_lines: None,
            };
            let refused = workspace
                .code_search(params, &|| false)
                .expect_err("a blank query names nothing");
            assert!(
                matches!(refused, EngineError::InvalidArgument(_)),
                "{query:?} on {lane}: {refused:?}"
            );
            assert!(refused.to_string().contains("`query` is empty"), "{refused}");
        }
    }
}

#[test]
fn identical_files_are_one_hit_listing_every_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["b.rs", "a.rs", "vendor_copy.rs"] {
        std::fs::write(dir.path().join(name), BODY).unwrap();
    }
    let store = scanned(dir.path());

    let seeds = keyword_seeds(&store, "retry upload");
    let distinct = seeds.len();
    // A vector lane holds one row per path, so the same id can be ranked more than once.
    let doubled: Vec<CodeSearchHit> = seeds.iter().flat_map(|s| [s.clone(), s.clone()]).collect();
    let hydrated = hydrate_hits(&store, doubled, 10, 10, &UNFILTERED, None, &|| false).expect("hydrated");

    assert_eq!(hydrated.hits.len(), distinct, "one hit per chunk, not per copy");
    let top = &hydrated.hits[0];
    assert_eq!(top.path, "a.rs", "the first sorted path is cited");
    assert_eq!(top.also_at, ["b.rs", "vendor_copy.rs"]);
    assert_eq!(
        hydrated.texts.len(),
        hydrated.hits.len(),
        "rerank bodies line up with hits"
    );
}

/// A hit cites only the copies the filters pass, and a chunk no passing file holds is dropped
/// without counting as stale.
#[test]
fn a_filtered_search_cites_the_copies_the_filters_pass() {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["src/net/a.rs", "src/net_b.rs", "lib/src/net/c.rs"] {
        let file = dir.path().join(name);
        std::fs::create_dir_all(file.parent().expect("parent")).unwrap();
        std::fs::write(file, BODY).unwrap();
    }
    let store = scanned(dir.path());
    let hydrate = |path: &str, language: Option<&str>| {
        let path = crate::path_filter::PathFilter::parse(path).expect("filter");
        let filters = Filters {
            tool: "code_search",
            path: Some(&path),
            language,
        };
        let hydrated = hydrate_hits(
            &store,
            keyword_seeds(&store, "retry upload"),
            10,
            0,
            &filters,
            None,
            &|| false,
        )
        .expect("hydrated");
        assert_eq!(hydrated.omitted, 0);
        hydrated
            .hits
            .iter()
            .map(|hit| {
                let mut cited = vec![hit.path.clone()];
                cited.extend(hit.also_at.iter().cloned());
                cited
            })
            .collect::<Vec<_>>()
    };

    let cites = |path: &str, language: Option<&str>, expected: &[&str]| {
        let hits = hydrate(path, language);
        assert!(!hits.is_empty(), "{path}: the filter keeps the chunk");
        for cited in hits {
            assert_eq!(cited, expected, "{path}");
        }
    };
    cites("", None, &["lib/src/net/c.rs", "src/net/a.rs", "src/net_b.rs"]);
    cites("src/net/", None, &["src/net/a.rs"]);
    cites("src/net", None, &["src/net/a.rs", "src/net_b.rs"]);
    cites("**/net/*.rs", Some("rust"), &["lib/src/net/c.rs", "src/net/a.rs"]);
    assert!(
        hydrate("net/", None).is_empty(),
        "a fragment inside the paths is no prefix of them"
    );
    assert!(hydrate("src/", Some("python")).is_empty(), "no copy is python");
}

#[test]
fn a_change_scope_keeps_only_the_hits_and_copies_in_its_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    for name in ["b.rs", "a.rs", "vendor_copy.rs"] {
        std::fs::write(dir.path().join(name), BODY).unwrap();
    }
    let store = scanned(dir.path());
    let mut scope = ChangeScope::default();
    scope.extend([RelPath::from("vendor_copy.rs"), RelPath::from("b.rs")]);

    let hydrated = hydrate_hits(
        &store,
        keyword_seeds(&store, "retry upload"),
        10,
        0,
        &UNFILTERED,
        Some(&scope),
        &|| false,
    )
    .expect("hydrated");

    assert!(!hydrated.hits.is_empty(), "the copies in the scope are found");
    for hit in &hydrated.hits {
        assert_eq!(
            (hit.path.as_str(), hit.also_at.as_slice()),
            ("b.rs", ["vendor_copy.rs".to_string()].as_slice())
        );
    }

    let mut elsewhere = ChangeScope::default();
    elsewhere.extend([RelPath::from("other.rs")]);
    let hydrated = hydrate_hits(
        &store,
        keyword_seeds(&store, "retry upload"),
        10,
        0,
        &UNFILTERED,
        Some(&elsewhere),
        &|| false,
    )
    .expect("hydrated");
    assert!(hydrated.hits.is_empty(), "{:?}", hydrated.hits);
    assert_eq!(hydrated.omitted, 0, "a hit outside the scope is not a stale chunk");
}

#[test]
fn a_chunk_no_file_holds_is_dropped_and_counted() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), BODY).unwrap();
    let store = scanned(dir.path());
    let mut seeds = vec![seed("00ff:0".to_string())];
    seeds.extend(keyword_seeds(&store, "retry upload"));

    let hydrated = hydrate_hits(&store, seeds, 10, 0, &UNFILTERED, None, &|| false).expect("hydrated");

    assert_eq!(hydrated.omitted, 1);
    assert!(hydrated.hits.iter().all(|h| h.path == "a.rs"));
}

#[test]
fn each_sidecar_is_decoded_once_per_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body: String = (0..12)
        .map(|i| format!("/// Retry step {i}.\npub fn retry_step_{i}(n: u32) -> u32 {{ n + {i} }}\n\n"))
        .collect();
    std::fs::write(dir.path().join("steps.rs"), body).unwrap();
    let store = scanned(dir.path());
    let seeds = keyword_seeds(&store, "retry");
    assert!(seeds.len() > 1, "several chunks of one file rank: {}", seeds.len());

    let mut hydrator = ChunkHydrator::new(&store);
    hydrator.resolve_paths(seeds.iter().map(|s| s.chunk_id.as_str()));
    for hit in &seeds {
        assert!(hydrator.chunk(&hit.chunk_id).is_some());
    }

    assert_eq!(hydrator.decodes(), 1, "{} chunks, one sidecar", seeds.len());
}

#[test]
fn a_prose_query_reaches_camel_case_identifiers() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("refs.ts"),
        "export function findReferences(name: string): number {\n  return name.length;\n}\n",
    )
    .unwrap();
    let store = scanned(dir.path());

    let hydrated = hydrate_hits(
        &store,
        keyword_seeds(&store, "find references"),
        10,
        0,
        &UNFILTERED,
        None,
        &|| false,
    )
    .expect("hydrated");

    assert!(
        hydrated
            .hits
            .iter()
            .any(|h| h.path == "refs.ts" && h.symbol == "findReferences"),
        "{:?}",
        hydrated.hits
    );
}

#[test]
fn common_terms_are_skipped_and_candidates_are_bounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..12 {
        let rare = if i < 2 { " zebraword" } else { "" };
        std::fs::write(
            dir.path().join(format!("m{i}.rs")),
            format!("/// common helper{rare}\npub fn helper_{i}() -> u32 {{ {i} }}\n"),
        )
        .unwrap();
    }
    let store = scanned(dir.path());
    let db = store.index_db.as_ref().expect("index db");
    let view = db.view();

    let rare = bm25_search(&view, "zebraword", 50).len();
    assert!(rare > 0);
    let (hits, work) = crate::search::bm25::bm25_search_counted(&view, "common zebraword", 50, 20_000);
    assert_eq!(work.terms_skipped, 1, "`common` is in every chunk: {work:?}");
    assert_eq!(
        work.candidates, rare,
        "only the rare term's chunks are scored: {work:?}"
    );
    assert_eq!(hits.len(), rare);

    let (hits, work) = crate::search::bm25::bm25_search_counted(&view, "common", 10, 3);
    assert_eq!(
        work.terms_skipped, 0,
        "a query of common terms only still runs: {work:?}"
    );
    assert_eq!(work.candidates, 3, "the accumulator stops at the bound: {work:?}");
    assert_eq!(hits.len(), 3);
}

/// A session that holds no index and is not hosted by the daemon (another process holds the lock,
/// no daemon is up: a CLI command beside a writer `serve`) refuses the keyword lane naming the fix,
/// as busy (the adapter marks it so the CLI exits `3`), instead of an internal error.
#[test]
fn the_keyword_lane_without_an_index_is_refused_with_the_fix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("lib.rs"), BODY).unwrap();
    drop(scanned(root));
    let store = Store::open_read_only_no_index(root, crate::store::VIEW_WORKING).expect("index-less store");
    assert!(!store.rescan_owed(), "the scanned index owes no rebuild");
    let ws = read_only_workspace(store, root);

    let refused =
        keyword_hits(&ws, "retry upload", 5, None).expect_err("a session with no index cannot run the keyword lane");
    let EngineError::Busy(message) = refused else {
        panic!("busy, so the CLI exits 3: {refused:?}");
    };
    assert!(message.contains("holds this workspace's index"), "{message}");
    #[cfg(all(feature = "comms", any(unix, windows)))]
    assert!(message.contains("`basemind comms start`"), "{message}");
}

/// The refusal of a semantic-only search names the argument the tool takes: an agent that follows
/// it with `mode` gets an unknown-argument error (review 3 S3).
#[test]
fn the_semantic_refusal_names_the_lane_argument() {
    let meanwhile = SEMANTIC_MEANWHILE.expect("the refusal says what to do meanwhile");
    assert!(meanwhile.contains("`lane: \"keyword\"`"), "{meanwhile}");
    assert!(meanwhile.contains("`lane: \"hybrid\"`"), "{meanwhile}");
    assert!(!meanwhile.contains("mode"), "{meanwhile}");
    let followed: Result<crate::engine::types::search::CodeSearchParams, _> =
        serde_json::from_value(serde_json::json!({"query": "retry", "lane": "keyword"}));
    assert!(followed.is_ok(), "the call the refusal suggests is accepted");
}

fn ranking(unavailable: Vec<LaneUnavailable>) -> CodeSearchRanking {
    CodeSearchRanking {
        query: "q".to_string(),
        truncated_reason: None,
        omitted: 0,
        hits: vec![seed("c".to_string())],
        lanes_ran: vec!["keyword".to_string(), "exact".to_string()],
        lanes_unavailable: unavailable,
    }
}

/// A lane the configuration turned off is not a degraded answer: with the default `embed = false`
/// a hybrid ranking is kept for its pages and repeats. A lane that failed, or a reranker that did
/// not run, still is (review 3 S6).
#[test]
fn a_ranking_without_the_lane_the_config_turned_off_is_kept() {
    let off = LaneUnavailable {
        lane: "vector".to_string(),
        reason: EMBEDDINGS_OFF.to_string(),
    };
    assert!(is_cacheable(&ranking(vec![off])));
    let failed = LaneUnavailable {
        lane: "vector".to_string(),
        reason: "the vector lane failed (no model)".to_string(),
    };
    assert!(!is_cacheable(&ranking(vec![failed])));
    let rerank = LaneUnavailable {
        lane: "rerank".to_string(),
        reason: "the reranker failed: offline".to_string(),
    };
    assert!(!is_cacheable(&ranking(vec![rerank])));
    let mut empty = ranking(Vec::new());
    empty.hits.clear();
    assert!(!is_cacheable(&empty));
}

/// With `[code_search] embed` off, `lane: "semantic"` is refused naming the setting, never an empty
/// ranking that claims the vector lane ran; hybrid names the same reason in `lanes_unavailable`.
#[test]
fn the_semantic_lane_with_embeddings_off_is_refused_like_hybrid_reports_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("lib.rs"), BODY).unwrap();
    let ws = read_only_workspace(scanned(root), root);
    assert!(!ws.config.code_search.embed, "embeddings default to off");

    let refused = retrieve(
        &ws,
        "retry upload".to_string(),
        Some("semantic"),
        5,
        &UNFILTERED,
        None,
        None,
        &|| false,
    )
    .expect_err("no vector lane to search");
    let EngineError::Unavailable(message) = refused else {
        panic!("unavailable, not an empty ranking: {refused:?}");
    };
    assert!(message.contains(EMBEDDINGS_OFF), "{message}");
    assert!(message.contains("`lane: \"keyword\"`"), "{message}");

    let hybrid = retrieve(
        &ws,
        "retry upload".to_string(),
        Some("hybrid"),
        5,
        &UNFILTERED,
        None,
        None,
        &|| false,
    )
    .expect("hybrid ranks without the vector lane");
    assert_eq!(hybrid.lanes_ran, ["keyword", "exact"]);
    assert_eq!(hybrid.lanes_unavailable.len(), 1);
    assert_eq!(hybrid.lanes_unavailable[0].lane, "vector");
    assert_eq!(hybrid.lanes_unavailable[0].reason, EMBEDDINGS_OFF);
}

/// Hydration stops at its next check once the call is cancelled: it reads sidecars on a blocking
/// thread that abandoning the call does not stop.
#[test]
fn hydration_stops_at_the_next_check_once_cancelled() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), BODY).unwrap();
    let store = scanned(dir.path());
    let first = keyword_seeds(&store, "retry upload").remove(0);
    let seeds: Vec<CodeSearchHit> = (0..HYDRATE_CANCEL_EVERY + 1)
        .map(|_| seed(first.chunk_id.clone()))
        .collect();

    let live = hydrate_hits(&store, seeds.clone(), 50, 0, &UNFILTERED, None, &|| false).expect("hydrated");
    assert_eq!(live.hits.len(), 1, "copies of one chunk are one hit");

    let checks = std::cell::Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() > 1
    };
    let outcome = hydrate_hits(&store, seeds, 50, 0, &UNFILTERED, None, &cancelled);
    assert!(matches!(outcome, Err(EngineError::Cancelled)));
    assert_eq!(
        checks.get(),
        2,
        "checked at the first seed and again after {HYDRATE_CANCEL_EVERY}"
    );
}

/// A hybrid search cancelled while its keyword lane runs stops before the exact lane: both read
/// the index on a blocking thread that abandoning the call does not stop.
#[test]
fn the_hybrid_lanes_stop_before_the_exact_lane_once_cancelled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::write(root.join("lib.rs"), BODY).unwrap();
    let ws = read_only_workspace(scanned(root), root);

    let (hits, report) = hybrid_hits(&ws, "retry_upload", 5, None, None, &|| false).expect("ranked");
    assert_eq!(report.ran, vec!["keyword", "exact"]);
    assert!(
        hits.iter().any(|hit| hit.exact_rank == Some(1)),
        "the exact lane matched"
    );

    let checks = std::cell::Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() > 1
    };
    let outcome = hybrid_hits(&ws, "retry_upload", 5, None, None, &cancelled);
    assert!(matches!(outcome, Err(EngineError::Cancelled)));
    assert_eq!(
        checks.get(),
        2,
        "checked before the keyword lane and again before the exact lane"
    );
}

fn located(chunk_id: &str, path: &str, symbol: &str, lines: (u32, u32), bytes: (u32, u32)) -> CodeSearchHit {
    CodeSearchHit {
        path: path.to_string(),
        symbol: symbol.to_string(),
        kind: "function".to_string(),
        line_start: lines.0,
        line_end: lines.1,
        byte_start: bytes.0,
        byte_end: bytes.1,
        ..seed(chunk_id.to_string())
    }
}

#[test]
fn overlapping_chunks_of_one_symbol_are_one_hit_at_the_best_rank() {
    let merged = merge_overlapping(vec![
        located("tail", "cmd/main.go", "main", (860, 902), (9_000, 9_900)),
        located("other", "cmd/other.go", "run", (1, 20), (0, 400)),
        located("head", "cmd/main.go", "main", (816, 865), (8_200, 9_100)),
    ]);
    let rows: Vec<(&str, &str, u32, u32, u32, u32)> = merged
        .iter()
        .map(|hit| {
            (
                hit.chunk_id.as_str(),
                hit.symbol.as_str(),
                hit.line_start,
                hit.line_end,
                hit.byte_start,
                hit.byte_end,
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("tail", "main", 816, 902, 8_200, 9_900),
            ("other", "run", 1, 20, 0, 400)
        ]
    );
}

#[test]
fn a_chunk_bridging_two_earlier_hits_folds_them_into_the_best_ranked() {
    let merged = merge_overlapping(vec![
        located("a", "x.go", "main", (1, 10), (0, 100)),
        located("b", "x.go", "main", (19, 28), (190, 280)),
        located("bridge", "x.go", "main", (10, 19), (100, 190)),
    ]);
    let rows: Vec<(&str, u32, u32, u32, u32)> = merged
        .iter()
        .map(|hit| {
            (
                hit.chunk_id.as_str(),
                hit.line_start,
                hit.line_end,
                hit.byte_start,
                hit.byte_end,
            )
        })
        .collect();
    assert_eq!(rows, vec![("a", 1, 28, 0, 280)]);
}

#[test]
fn chunks_that_only_share_a_file_or_a_name_stay_apart() {
    let apart = vec![
        located("a", "x.go", "main", (1, 10), (0, 100)),
        located("b", "x.go", "main", (11, 20), (101, 200)),
        located("c", "x.go", "helper", (5, 15), (50, 150)),
        located("d", "y.go", "main", (1, 10), (0, 100)),
    ];
    let merged = merge_overlapping(apart);
    let ids: Vec<&str> = merged.iter().map(|hit| hit.chunk_id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
}

#[test]
fn signal_rerank_demotes_tests_keeps_every_hit_and_reports_only_on_debug() {
    let hits = || {
        vec![
            located("t", "tests/search.rs", "helper", (1, 5), (0, 50)),
            located("s", "src/search.rs", "search", (1, 5), (0, 50)),
        ]
    };
    let ids = |hits: &[CodeSearchHit]| hits.iter().map(|hit| hit.chunk_id.clone()).collect::<Vec<_>>();
    let roles = crate::config::PathRoles::from_scan(&crate::config::ConfigV1::with_defaults().scan);

    let quiet = signal_rerank(hits(), false, &roles, &[]);
    assert_eq!(ids(&quiet), ["s", "t"]);
    assert!(quiet.iter().all(|hit| hit.signals.is_none()));

    let debug = signal_rerank(hits(), true, &roles, &[]);
    assert_eq!(ids(&debug), ["s", "t"]);
    assert_eq!(
        debug[1].signals.map(|signals| signals.test),
        Some(-signals::TEST_PENALTY)
    );
}

#[test]
fn the_graph_signal_lifts_a_called_definition_and_reaches_the_debug_contribution() {
    use crate::search::graph_signals::CallerCounts;

    let hits = || {
        vec![
            located("leaf", "src/a.rs", "leaf", (1, 5), (0, 50)),
            located("hub", "src/b.rs", "hub", (1, 5), (0, 50)),
        ]
    };
    let ids = |hits: &[CodeSearchHit]| hits.iter().map(|hit| hit.chunk_id.clone()).collect::<Vec<_>>();
    let roles = crate::config::PathRoles::from_scan(&crate::config::ConfigV1::with_defaults().scan);
    let called = [
        CallerCounts::default(),
        CallerCounts {
            proven: 10,
            ..CallerCounts::default()
        },
    ];

    assert_eq!(ids(&signal_rerank(hits(), false, &roles, &[])), ["leaf", "hub"]);
    let lifted = signal_rerank(hits(), true, &roles, &called);
    assert_eq!(ids(&lifted), ["hub", "leaf"]);
    assert!(lifted[0].signals.is_some_and(|signals| signals.in_degree > 0.0));
    assert_eq!(lifted[1].signals.map(|signals| signals.in_degree), Some(0.0));
}

/// An empty or blank query is the caller's mistake on every lane, not "nothing matches".
#[test]
fn code_search_rejects_blank_query() {
    use crate::engine::types::search::CodeSearchParams;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), BODY).unwrap();
    let ws = read_only_workspace(scanned(dir.path()), dir.path());
    for query in ["", "   "] {
        for lane in [None, Some("hybrid"), Some("keyword"), Some("semantic")] {
            let params = CodeSearchParams {
                query: query.to_string(),
                lane: lane.map(str::to_string),
                path: None,
                language: None,
                limit: None,
                cursor: None,
                max_tokens: None,
                changed: None,
                near_path: None,
                near_line: None,
                near_symbol: None,
                snippet_lines: None,
            };
            let refused = ws.code_search(params, &|| false).expect_err("a blank query is refused");
            assert!(
                matches!(&refused, EngineError::InvalidArgument(message) if message.contains("`query` is empty")),
                "{query:?} on {lane:?}: {refused:?}"
            );
        }
    }
}
