#![cfg(all(feature = "documents", feature = "intelligence"))]
//! Linux-only acceptance for issue #721: a document whose worker crosses its address-space ceiling
//! is skipped as a typed failure and the scan finishes.
//!
//! Its own test binary because the worker pool is built once per process and the memory ceiling is
//! process-wide: lowering it here must not affect the documents other isolation tests extract. The
//! fixture spends a tiny real allocation: the ceiling is far below what the worker already maps, so
//! the first block it asks for is refused. macOS rejects a finite `RLIMIT_AS`, so the case is Linux's.

#![cfg(all(feature = "documents", target_os = "linux"))]

use std::fs;
use std::path::Path;
use std::sync::Once;

use basemind::config::ConfigV1;
use basemind::config::engine::DocIsolation;
use basemind::extract::ExtractError;
use basemind::extract::doc::{DocConfig, extract_doc};
use basemind::extract::doc_worker::TEST_FAULT_ENV;
use basemind::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use basemind::store::{Store, VIEW_WORKING};

fn isolated() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        basemind::store::init_isolated_cache();
        basemind::config::engine::update(|engine| {
            engine.doc_isolation.mode = DocIsolation::Process;
            engine.doc_isolation.workers = 1;
            engine.doc_isolation.program = Some(env!("CARGO_BIN_EXE_basemind").into());
            // Far below what the worker has already mapped, so any further allocation is refused.
            engine.doc_isolation.worker_memory_mb = 8;
            engine.doc_isolation.worker_cpu_secs = 0;
        });
        // SAFETY: every test of this binary calls `isolated` first and this runs once, before any of
        // them reads the environment; the workers inherit it when they are spawned afterwards.
        unsafe { std::env::set_var(TEST_FAULT_ENV, "memory.md:memory_limit") };
    });
}

fn doc_config() -> DocConfig {
    DocConfig {
        embed: false,
        embedding_preset: None,
        isolation: DocIsolation::Process,
        ..DocConfig::default()
    }
}

fn scan_once(root: &Path) -> ScanReport {
    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.embed = false;
    let mut store = Store::open(root, VIEW_WORKING).expect("open store");
    scan(
        root,
        &mut store,
        &cfg,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("a document over the limit must not fail the scan")
}

#[test]
fn a_document_over_the_worker_memory_limit_is_a_typed_failure_and_the_scan_finishes() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("memory.md"),
        "# Memory\n\nOutgrows the worker's address space.\n",
    )
    .unwrap();
    fs::write(dir.path().join("main.rs"), "fn main() { println!(\"indexed\"); }\n").unwrap();

    let error = extract_doc(&dir.path().join("memory.md"), Some("text/markdown"), &doc_config())
        .expect_err("the worker passes its memory ceiling");
    assert!(
        matches!(error, ExtractError::DocWorkerLimit { limit: "memory", .. }),
        "got {error:?}"
    );

    let report = scan_once(dir.path());
    assert_eq!(report.stats.extract_failed, 1, "only the over-limit document fails");
    assert_eq!(report.stats.docs_indexed, 0, "the document is skipped, not indexed");
    assert_eq!(report.stats.updated, 1, "the scan finished its other files");
}
