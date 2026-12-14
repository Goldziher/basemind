//! A `changed` scope is applied before ranking: the best chunk inside the scope is found however
//! many better matches the rest of the repository holds.

use super::tests::{UNFILTERED, read_only_workspace, scanned};
use super::*;

/// More files outside the scope than a one-hit ranking returns.
const OUTSIDE: usize = 12;

fn repository(root: &std::path::Path) {
    for i in 0..OUTSIDE {
        std::fs::write(
            root.join(format!("outside_{i}.rs")),
            format!("// zebra zebra zebra zebra zebra\npub fn outside_{i}() {{}}\n"),
        )
        .unwrap();
    }
    std::fs::write(
        root.join("scoped.rs"),
        "// zebra\npub fn alpha() {}\npub fn beta() {}\npub fn gamma() {}\npub fn delta() {}\npub fn epsilon() {}\n",
    )
    .unwrap();
}

fn scope_of(path: &str) -> ChangeScope {
    let mut scope = ChangeScope::default();
    scope.extend([RelPath::from(path)]);
    scope
}

#[test]
fn the_best_chunk_in_a_scope_is_found_however_many_outside_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    repository(dir.path());
    let ws = read_only_workspace(scanned(dir.path()), dir.path());
    let scope = scope_of("scoped.rs");

    let ranking = retrieve(
        &ws,
        "zebra".to_string(),
        Some("keyword"),
        1,
        &UNFILTERED,
        Some(&scope),
        None,
        &|| false,
    )
    .expect("ranked");

    let paths: Vec<&str> = ranking.hits.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(paths, ["scoped.rs"]);
}

#[test]
fn without_a_scope_the_ranking_is_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    repository(dir.path());
    let ws = read_only_workspace(scanned(dir.path()), dir.path());

    let ranking = retrieve(
        &ws,
        "zebra".to_string(),
        Some("keyword"),
        1,
        &UNFILTERED,
        None,
        None,
        &|| false,
    )
    .expect("ranked");

    assert_eq!(ranking.hits.len(), 1);
    assert!(
        ranking.hits[0].path.starts_with("outside_"),
        "{:?}",
        ranking.hits[0].path
    );
}

#[test]
fn an_empty_scope_ranks_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    repository(dir.path());
    let ws = read_only_workspace(scanned(dir.path()), dir.path());
    let scope = ChangeScope::default();

    let ranking = retrieve(
        &ws,
        "zebra".to_string(),
        Some("keyword"),
        5,
        &UNFILTERED,
        Some(&scope),
        None,
        &|| false,
    )
    .expect("ranked");

    assert!(ranking.hits.is_empty());
}

/// The vector lane ranks within the scope's own contents, not the view's, and names all of them
/// however many chunks the store needs: a scope over the pre-filter is chunked, not cut off.
#[test]
fn a_scope_over_the_vector_prefilter_names_its_own_contents() {
    let hashes: Vec<String> = (0..=crate::lance_rows::CODE_LIVE_PREFILTER)
        .map(|index| format!("content-{index}"))
        .collect();
    let scope = ScopeContents {
        set: hashes.iter().cloned().collect(),
        hashes: hashes.clone(),
    };
    let view = vec!["a-view-content".to_string(), "another-view-content".to_string()];

    let live = vector_live(Some(&scope), Some(view)).expect("the scope names its contents");
    assert_eq!(live.len(), hashes.len(), "every scope content is named, not one chunk");
    assert!(
        !live.contains(&"a-view-content".to_string()),
        "the view's list is not used"
    );

    let hits = knn_within(&live, 2, |chunk, fetch| {
        Ok(chunk
            .iter()
            .take(fetch)
            .map(|content| crate::lance_rows::CodeChunkHit {
                chunk_id: content.clone(),
                symbol: String::new(),
                kind: String::new(),
                lang: "rust".to_string(),
                line_start: 1,
                line_end: 1,
                byte_start: 0,
                byte_end: 0,
                distance: 0.5,
            })
            .collect())
    })
    .expect("merged");
    assert_eq!(hits.len(), 2);
}

/// Without a scope the view's live contents are named when it fits the pre-filter, and nothing is
/// named when it does not.
#[test]
fn without_a_scope_the_vector_lane_names_the_view_or_nothing() {
    let view = vec!["content".to_string()];
    let live = vector_live(None, Some(view)).expect("the view names its contents");
    assert_eq!(live.as_ref(), ["content".to_string()]);
    assert!(
        vector_live(None, None).is_none(),
        "an oversized view leaves the query unnamed"
    );
}

#[test]
fn the_exact_lane_finds_a_definition_in_the_scope_among_many_outside_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    for i in 0..OUTSIDE {
        std::fs::write(
            dir.path().join(format!("outside_{i}.rs")),
            format!("// {i}\npub fn needle_fn() {{}}\n"),
        )
        .unwrap();
    }
    std::fs::write(dir.path().join("scoped.rs"), "// scoped\npub fn needle_fn() {}\n").unwrap();
    let ws = read_only_workspace(scanned(dir.path()), dir.path());
    let within = ScopeContents::of(&ws, &scope_of("scoped.rs")).set;
    assert_eq!(within.len(), 1);

    let lanes = fjall_lanes(&ws, "needle_fn", 1, true, Some(&within), &|| false).expect("lanes");

    let store = ws.store_read();
    let entry = store
        .lookup(RelPath::from("scoped.rs").as_bytes())
        .expect("scoped.rs is indexed");
    let blob = store
        .read_chunks_by_hex(&entry.hash_hex)
        .expect("sidecar")
        .expect("chunks");
    let scoped_chunks: Vec<&str> = blob.chunks.iter().map(|chunk| chunk.chunk_id.as_str()).collect();
    assert_eq!(lanes.exact.len(), 1, "{:?}", lanes.exact);
    assert!(scoped_chunks.contains(&lanes.exact[0].as_str()), "{:?}", lanes.exact);
}
