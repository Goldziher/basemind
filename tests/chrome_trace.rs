//! `BASEMIND_TRACE` makes a scan write a Chrome trace file of the engine's spans, and nothing in it
//! names a path or a query. One test per binary: the subscriber is process-global.
#![cfg(feature = "profiling")]

use basemind::config::ConfigV1;
use basemind::scanner::{EmbedMode, ScanSource, scan};
use basemind::store::{Store, VIEW_WORKING};
use tracing_subscriber::prelude::*;

#[test]
fn a_scan_writes_a_trace_with_its_spans_and_no_paths() {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let trace_path = dir.path().join("scan-trace.json");
    // SAFETY: the only test of this binary, and nothing else reads the environment concurrently.
    unsafe { std::env::set_var(basemind::chrome_trace::ENV_TRACE, &trace_path) };
    let (layer, guard) = basemind::chrome_trace::layer().expect("BASEMIND_TRACE names a file");
    tracing_subscriber::registry().with(layer).init();

    let root = dir.path().join("repo");
    std::fs::create_dir(&root).expect("repo dir");
    std::fs::write(root.join("secret_name.rs"), b"pub fn alpha() {}\n").expect("write source");
    let mut store = Store::open(&root, VIEW_WORKING).expect("open store");
    scan(
        &root,
        &mut store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan");
    drop(store);
    drop(guard);

    let text = std::fs::read_to_string(&trace_path).expect("trace file");
    let events: Vec<serde_json::Value> = serde_json::from_str(&text).expect("a JSON array of trace events");
    let names: Vec<&str> = events.iter().filter_map(|event| event["name"].as_str()).collect();
    assert!(names.contains(&"scan"), "no scan span in {names:?}");
    assert!(names.contains(&"scan_phase"), "no scan_phase span in {names:?}");
    for forbidden in ["secret_name", "alpha", "/", "\\"] {
        assert!(!text.contains(forbidden), "the trace names {forbidden:?}:\n{text}");
    }
}
