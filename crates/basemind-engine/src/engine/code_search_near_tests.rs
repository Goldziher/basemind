//! `code_search`'s `near` target and `snippet_lines`: a real index boosts the target's file to the
//! top of a small field and says why, a scope over one vector pre-filter chunk still finds its best
//! chunk, and snippets are charged to the token budget.

use std::cell::Cell;

use super::tests::{read_only_workspace, scanned};
use super::*;
use crate::engine::types::search::CodeSearchParams;
use crate::lance_rows::CodeChunkHit;
use crate::search::near::NearScope;

fn params(query: &str) -> CodeSearchParams {
    CodeSearchParams {
        query: query.to_string(),
        lane: Some("keyword".to_string()),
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
    }
}

fn workspace(root: &std::path::Path) -> Workspace {
    read_only_workspace(scanned(root), root)
}

#[test]
fn near_ranks_the_targets_file_first_and_reports_the_boost() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..3 {
        std::fs::write(
            dir.path().join(format!("outside_{i}.rs")),
            "// zebra zebra zebra zebra zebra\npub fn outside() {}\n",
        )
        .unwrap();
    }
    std::fs::write(
        dir.path().join("target.rs"),
        "/// Zebra helper.\npub fn zebra_target() {}\n",
    )
    .unwrap();
    let ws = workspace(dir.path());

    let plain = ws.code_search(params("zebra"), &|| false).expect("ranked");
    assert!(
        plain.ranking.hits[0].path.starts_with("outside_"),
        "the word-dense files rank first without `near`: {:?}",
        plain.ranking.hits[0].path
    );

    let mut near = params("zebra");
    near.near_path = Some(RelPath::from("target.rs"));
    near.near_symbol = Some("zebra_target".to_string());
    let ranked = ws.code_search(near, &|| false).expect("ranked near");
    let top = &ranked.ranking.hits[0];
    assert_eq!(top.path, "target.rs", "{:?}", ranked.ranking.hits);
    let evidence = top.evidence.as_ref().and_then(|evidence| evidence.near.as_ref());
    let evidence = evidence.expect("the target's file says why it was boosted");
    assert_eq!(evidence.reason, "same_file");
    assert_eq!(evidence.boost, crate::search::near::SAME_FILE_BOOST);
}

#[test]
fn near_moves_the_targets_file_and_a_direct_importer_up_with_evidence() {
    let near = NearScope {
        path: "src/target.rs".to_string(),
        text: "target".to_string(),
        importers: [("src/importer.rs".to_string())].into_iter().collect(),
    };
    let hit = |id: &str, path: &str| {
        let mut hit = seed(id.to_string());
        hit.path = path.to_string();
        hit
    };
    let ranked = near_rerank(
        vec![
            hit("other", "src/other.rs"),
            hit("importer", "src/importer.rs"),
            hit("target", "src/target.rs"),
        ],
        &near,
    );
    let order: Vec<&str> = ranked.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(order, ["src/target.rs", "src/importer.rs", "src/other.rs"]);
    assert_eq!(
        ranked[0]
            .evidence
            .as_ref()
            .and_then(|evidence| evidence.near.as_ref())
            .map(|evidence| evidence.reason.as_str()),
        Some("same_file")
    );
    assert_eq!(
        ranked[1]
            .evidence
            .as_ref()
            .and_then(|evidence| evidence.near.as_ref())
            .map(|evidence| evidence.reason.as_str()),
        Some("direct_importer")
    );
    assert!(ranked[2].evidence.is_none(), "an unrelated hit keeps its place");
}

#[test]
fn a_near_target_that_is_not_indexed_is_refused_with_the_fix() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.rs"), "pub fn a() {}\n").unwrap();
    let ws = workspace(dir.path());
    let mut near = params("a");
    near.near_path = Some(RelPath::from("missing.rs"));
    near.near_line = Some(1);
    let refused = ws.code_search(near, &|| false).expect_err("not indexed");
    let message = refused.to_string();
    assert!(
        message.contains("missing.rs") && message.contains("find_files"),
        "the refusal names the missing target and the fix: {message}"
    );
}

/// A scope of contents over [`crate::lance_rows::CODE_LIVE_PREFILTER`] is split into store-sized chunks:
/// the best chunk of the scope is found even when it ranks in the last chunk.
#[test]
fn a_scope_over_the_vector_prefilter_limit_still_returns_its_best_chunk() {
    let contents: Vec<String> = (0..=crate::lance_rows::CODE_LIVE_PREFILTER)
        .map(|index| format!("content-{index}"))
        .collect();
    let best = contents.last().expect("a content").clone();
    let calls = Cell::new(0);
    let hits = knn_within(&contents, 3, |chunk, fetch| {
        calls.set(calls.get() + 1);
        let mut hits: Vec<CodeChunkHit> = chunk
            .iter()
            .take(fetch)
            .map(|content| CodeChunkHit {
                chunk_id: content.clone(),
                symbol: String::new(),
                kind: String::new(),
                lang: "rust".to_string(),
                line_start: 1,
                line_end: 1,
                byte_start: 0,
                byte_end: 0,
                distance: if *content == best { 0.01 } else { 0.9 },
            })
            .collect();
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        Ok(hits)
    })
    .expect("merged");
    assert_eq!(calls.get(), 2, "{} contents over the pre-filter", contents.len());
    assert_eq!(hits[0].chunk_id, best);
    assert_eq!(hits.len(), 3, "each chunk's top `limit` merges to one page");
}

/// A file edited since the scan has no window a snippet can honestly cite: the indexed line span
/// no longer describes the live bytes, so the hit keeps its pointer and gets no `snippet`.
#[test]
fn an_edited_file_gets_no_snippet() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("edited.rs");
    std::fs::write(&path, "// needle\npub fn needle() {\n    // padding\n}\n").unwrap();
    let ws = workspace(dir.path());
    std::fs::write(
        &path,
        "// needle\npub fn needle() {\n    // padding\n    let added_later = 1;\n}\n",
    )
    .unwrap();

    let mut snippets = params("needle");
    snippets.snippet_lines = Some(20);
    let page = ws.code_search(snippets, &|| false).expect("ranked");
    assert!(
        page.ranking.hits.iter().any(|hit| hit.path == "edited.rs"),
        "the index still finds the hit: {:?}",
        page.ranking.hits
    );
    assert!(
        page.ranking.hits.iter().all(|hit| hit.snippet.is_none()),
        "an edited file's span is not laid over the live bytes: {:?}",
        page.ranking.hits
    );
}

#[test]
fn snippets_are_returned_when_asked_for_and_charged_to_the_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..5 {
        std::fs::write(
            dir.path().join(format!("file_{i}.rs")),
            format!(
                "// needle\npub fn needle_{i}() {{\n{}\n}}\n",
                "    // padding\n".repeat(20)
            ),
        )
        .unwrap();
    }
    let ws = workspace(dir.path());

    let mut plain = params("needle");
    plain.max_tokens = Some(200);
    let pointer_only = ws.code_search(plain, &|| false).expect("ranked");
    assert!(pointer_only.ranking.hits.len() > 1, "{:?}", pointer_only.ranking.hits);
    assert!(pointer_only.ranking.hits.iter().all(|hit| hit.snippet.is_none()));

    let mut snippets = params("needle");
    snippets.max_tokens = Some(200);
    snippets.snippet_lines = Some(20);
    let with_snippets = ws.code_search(snippets, &|| false).expect("ranked with snippets");
    let first = &with_snippets.ranking.hits[0];
    let snippet = first.snippet.as_deref().expect("the hit carries a snippet");
    assert!(snippet.contains("needle"), "{snippet}");
    assert_eq!(snippet.lines().count(), 20, "{snippet}");
    assert!(
        with_snippets.ranking.hits.len() < pointer_only.ranking.hits.len(),
        "snippets cost tokens: {} vs {}",
        with_snippets.ranking.hits.len(),
        pointer_only.ranking.hits.len()
    );
    assert!(with_snippets.budgeted);
}
