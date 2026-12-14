#![cfg(all(feature = "documents", feature = "intelligence"))]
//! Opt-in process isolation of document extraction (`[documents] isolate = "process"`): a parser
//! that crashes or hangs costs the one document, the scan carries on, and what a worker extracts is
//! what a thread extracts.
//!
//! Lives in its own test binary because the fault-injection variable is process-wide and the worker
//! pool is built once per process. The workers are the `basemind` binary's hidden `extract-worker`
//! command, which inherits the fault variable.

#![cfg(feature = "documents")]

use std::fs;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, Instant};

use basemind::config::ConfigV1;
use basemind::config::engine::DocIsolation;
use basemind::extract::ExtractError;
use basemind::extract::doc::{DocConfig, extract_doc};
use basemind::extract::doc_worker::TEST_FAULT_ENV;
use basemind::scanner::{EmbedMode, ScanSource, scan};
use basemind::store::Store;

/// Route extraction to worker processes of the binary under test, and arm the faults the tests name.
fn isolated() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        basemind::store::init_isolated_cache();
        basemind::config::engine::update(|engine| {
            engine.doc_isolation.mode = DocIsolation::Process;
            engine.doc_isolation.workers = 2;
            engine.doc_isolation.program = Some(env!("CARGO_BIN_EXE_basemind").into());
        });
        // SAFETY: every test of this binary calls `isolated` first and this runs once, before any of
        // them reads the environment; the workers inherit it when they are spawned afterwards.
        unsafe { std::env::set_var(TEST_FAULT_ENV, "crash.md:abort,hang.md:hang,limit.md:cpu_limit") };
    });
}

fn doc_config(isolation: DocIsolation) -> DocConfig {
    DocConfig {
        embed: false,
        embedding_preset: None,
        isolation,
        ..DocConfig::default()
    }
}

const FIXTURES: &[(&str, &str, &str)] = &[
    (
        "guide.md",
        "text/markdown",
        "# Guide\n\nSome *text* with `code` and a [link](http://x/1).\n\n## Usage\n\n- item a\n- item b\n",
    ),
    ("notes.txt", "text/plain", "Plain notes.\nSecond line of the notes.\n"),
    ("table.csv", "text/csv", "name,count\nalpha,1\nbeta,2\n"),
    (
        "page.html",
        "text/html",
        "<html><head><title>Page</title></head><body><h1>Heading</h1><p>Body text.</p></body></html>",
    ),
    (
        "data.json",
        "application/json",
        r#"{"name": "demo", "items": [1, 2, 3]}"#,
    ),
];

#[test]
fn a_worker_extracts_exactly_what_a_thread_extracts() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    for (name, mime, body) in FIXTURES {
        let path = dir.path().join(name);
        fs::write(&path, body).unwrap();

        let on_thread = extract_doc(&path, Some(mime), &doc_config(DocIsolation::Thread)).expect("thread");
        let in_worker = extract_doc(&path, Some(mime), &doc_config(DocIsolation::Process)).expect("worker");

        assert!(!on_thread.chunks.is_empty(), "{name}: the fixture must produce chunks");
        assert_eq!(on_thread, in_worker, "{name}: worker and thread extractions differ");
    }
}

/// The parsers the isolation exists for: a PDF and an Office document from the evaluation corpus.
const BINARY_FIXTURES: &[(&str, &str)] = &[
    (
        "benchmarks/eval/docs/corpus/game/rulebook-appendix.pdf",
        "application/pdf",
    ),
    (
        "benchmarks/eval/docs/corpus/game/club-handbook.docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
];

#[test]
fn a_worker_extracts_a_pdf_and_an_office_document_exactly_as_a_thread_does() {
    isolated();
    for (relative, mime) in BINARY_FIXTURES {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);

        let on_thread = extract_doc(&path, Some(mime), &doc_config(DocIsolation::Thread)).expect("thread");
        let in_worker = extract_doc(&path, Some(mime), &doc_config(DocIsolation::Process)).expect("worker");

        assert!(
            !on_thread.chunks.is_empty(),
            "{relative}: the fixture must produce chunks"
        );
        assert_eq!(on_thread, in_worker, "{relative}: worker and thread extractions differ");
    }
}

#[test]
fn a_worker_that_aborts_fails_its_document_and_is_replaced() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    let crash = dir.path().join("crash.md");
    let fine = dir.path().join("fine.md");
    fs::write(&crash, "# Crash\n\nThe worker aborts before it extracts this.\n").unwrap();
    fs::write(&fine, "# Fine\n\nThis one extracts.\n").unwrap();
    let config = doc_config(DocIsolation::Process);

    for _ in 0..3 {
        let error = extract_doc(&crash, Some("text/markdown"), &config).expect_err("the worker aborts");
        assert!(
            matches!(
                error,
                ExtractError::DocWorker {
                    reason: "worker_crashed",
                    ..
                }
            ),
            "got {error:?}"
        );
        let doc = extract_doc(&fine, Some("text/markdown"), &config).expect("a fresh worker serves the next document");
        assert!(doc.content.contains("This one extracts."));
    }
}

/// The worker's CPU ceiling is applied by the worker itself, and the signal the kernel sends when it
/// is reached is reported as a typed limit failure rather than a crash (issue #721).
#[cfg(unix)]
#[test]
fn a_worker_killed_by_its_cpu_limit_is_a_typed_failure_and_is_replaced() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    let limit = dir.path().join("limit.md");
    let fine = dir.path().join("fine.md");
    fs::write(
        &limit,
        "# Limit\n\nThis document takes the worker past its CPU ceiling.\n",
    )
    .unwrap();
    fs::write(&fine, "# Fine\n\nThis one extracts.\n").unwrap();
    let config = doc_config(DocIsolation::Process);

    for _ in 0..3 {
        let error = extract_doc(&limit, Some("text/markdown"), &config).expect_err("the worker is killed");
        assert!(
            matches!(error, ExtractError::DocWorkerLimit { limit: "cpu", .. }),
            "got {error:?}"
        );
        let doc = extract_doc(&fine, Some("text/markdown"), &config).expect("a fresh worker serves the next document");
        assert!(doc.content.contains("This one extracts."));
    }
}

#[test]
fn a_worker_that_never_answers_is_killed_at_the_limit() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    let hang = dir.path().join("hang.md");
    fs::write(&hang, "# Hang\n\nThe worker never answers.\n").unwrap();
    let config = DocConfig {
        extraction_timeout_secs: 1,
        ..doc_config(DocIsolation::Process)
    };

    let started = Instant::now();
    let error = extract_doc(&hang, Some("text/markdown"), &config).expect_err("the worker hangs");

    assert!(
        matches!(
            error,
            ExtractError::DocWorker {
                reason: "worker_timeout",
                ..
            }
        ),
        "got {error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the caller must be freed at the limit, took {:?}",
        started.elapsed()
    );
}

fn scan_once(root: &Path) -> basemind::scanner::ScanReport {
    let mut cfg = ConfigV1::with_defaults();
    cfg.documents.embed = false;
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).expect("open store");
    scan(
        root,
        &mut store,
        &cfg,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("a crashing document must not fail the scan")
}

#[test]
fn a_scan_survives_a_document_that_aborts_its_worker() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("crash.md"), "# Crash\n\nAborts the worker.\n").unwrap();
    fs::write(dir.path().join("first.md"), "# First\n\nA normal document.\n").unwrap();
    fs::write(dir.path().join("second.txt"), "Another normal document.\n").unwrap();

    let report = scan_once(dir.path());

    assert_eq!(report.stats.extract_failed, 1, "only the crashing document fails");
    assert_eq!(report.stats.docs_indexed, 2, "the rest of the scan completes");
    let store = Store::open(dir.path(), basemind::store::VIEW_WORKING).unwrap();
    assert!(store.lookup_doc("crash.md").is_none());
    assert!(store.lookup_doc("first.md").is_some());
    assert!(store.lookup_doc("second.txt").is_some());
}

/// Acceptance for #721: a document whose worker hits a limit is skipped as a failure, and the scan
/// finishes with the documents around it indexed.
#[cfg(unix)]
#[test]
fn a_scan_finishes_after_a_document_hits_a_worker_limit() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("limit.md"),
        "# Limit\n\nTakes the worker past its CPU ceiling.\n",
    )
    .unwrap();
    fs::write(dir.path().join("first.md"), "# First\n\nA normal document.\n").unwrap();
    fs::write(dir.path().join("second.txt"), "Another normal document.\n").unwrap();

    let report = scan_once(dir.path());

    assert_eq!(report.stats.extract_failed, 1, "only the limited document fails");
    assert_eq!(report.stats.docs_indexed, 2, "the rest of the scan completes");
    let store = Store::open(dir.path(), basemind::store::VIEW_WORKING).unwrap();
    assert!(store.lookup_doc("limit.md").is_none());
    assert!(store.lookup_doc("first.md").is_some());
    assert!(store.lookup_doc("second.txt").is_some());
}

/// Finding #3: a document a worker limit killed is deterministically over the limit, so it is
/// tombstoned: the next scan skips it instead of re-burning the whole ceiling.
#[cfg(unix)]
#[test]
fn a_document_killed_by_a_worker_limit_is_not_retried_by_the_next_scan() {
    isolated();
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("limit.md"),
        "# Limit\n\nTakes the worker past its CPU ceiling.\n",
    )
    .unwrap();
    fs::write(dir.path().join("first.md"), "# First\n\nA normal document.\n").unwrap();

    let first = scan_once(dir.path());
    assert_eq!(first.stats.extract_failed, 1, "the first scan pays the limit once");
    assert_eq!(first.stats.docs_tombstoned, 0);

    let second = scan_once(dir.path());
    assert_eq!(
        second.stats.extract_failed, 0,
        "the tombstoned document must not be extracted again"
    );
    assert_eq!(
        second.stats.docs_tombstoned, 1,
        "the limit-hit document is skipped as tombstoned"
    );
}
