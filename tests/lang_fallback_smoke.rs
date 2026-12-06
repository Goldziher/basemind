//! Coverage for the TSLP `tags.scm` fallback: scans a fixture in a language with no basemind
//! override but with an upstream vendored tags.scm (lua), and asserts that the `adapt_tslp_tags`
//! adapter produces queries that the extractor consumes — symbols and call sites land in the index
//! instead of dropping silently.

use std::fs;

use basemind::config::ConfigV1;
use basemind::scanner::scan;
use basemind::store::Store;
use tempfile::TempDir;

fn fresh_repo() -> (TempDir, ConfigV1) {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = ConfigV1::with_defaults();
    (dir, cfg)
}

fn scan_fixture(name: &str) -> (TempDir, Store) {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    let bytes = fs::read(format!("tests/fixtures/lang_fallback/{name}")).expect("fixture exists");
    fs::write(root.join(name), bytes).expect("write fixture");

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).expect("open store");
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan");
    assert_eq!(report.stats.updated, 1, "fixture should be processed");
    assert_eq!(report.stats.skipped_no_lang, 0, "fixture lang must resolve");
    (dir, store)
}

/// Materialize the L2 outline (calls) for `rel` via the live escalation path. Returns the
/// number of call sites whose callee identifier matches `needle` (substring).
fn count_calls(store: &Store, root: &std::path::Path, rel: &str, needle: &str) -> usize {
    let l2 = basemind::query::file_outline_l2(store, rel.as_bytes(), root).expect("file_outline_l2");
    l2.calls.iter().filter(|c| c.callee.contains(needle)).count()
}

#[test]
fn lua_fallback_yields_symbols() {
    assert!(
        !basemind::lang::has_override("lua"),
        "lua must exercise the TSLP fallback, not an override"
    );
    let (_dir, store) = scan_fixture("sample.lua");
    let entry = store.lookup("sample.lua").expect("indexed");
    assert_eq!(entry.language, "lua");

    let greeter_hits = basemind::query::search_symbols(&store, "Greeter", None).expect("search");
    assert!(
        !greeter_hits.is_empty(),
        "lua fallback: expected `Greeter` function symbol from TSLP tags.scm"
    );

    let hello_hits = basemind::query::search_symbols(&store, "hello", None).expect("search");
    assert!(!hello_hits.is_empty(), "lua fallback: expected `hello` function symbol");
}

#[test]
fn lua_fallback_yields_calls() {
    let (dir, store) = scan_fixture("sample.lua");
    let matches = count_calls(&store, dir.path(), "sample.lua", "hello");
    assert!(
        matches >= 1,
        "lua fallback: expected ≥ 1 call to `hello`, found {matches}"
    );
}
