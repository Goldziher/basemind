//! One mutated document through the engine's own scan, twice.
//!
//! The scan is the entry the product uses: it routes the file, prices it against the memory gate,
//! extracts it under the per-file time budget, chunks it, persists it, and tombstones a failure.
//! Invariants: no panic or abort; the scan ends under the extraction budget (a timeout is a finding,
//! not an accepted outcome); the outcome is stable: a second scan of the same bytes indexes nothing
//! new when the first indexed the file, skips it as tombstoned when the first failed, and repeats a
//! skip verbatim.

#![no_main]

use std::sync::Once;
use std::time::{Duration, Instant};

use basemind_engine::config::{Config, ConfigV1};
use basemind_engine::scanner::{EmbedMode, ScanSource, ScanStats, scan};
use basemind_engine::store::{Store, VIEW_WORKING, init_isolated_cache};
use basemind_fuzz_docs::DocInput;
use libfuzzer_sys::fuzz_target;

/// The engine's per-document extraction budget for this target; under libFuzzer's `-timeout=30`.
const EXTRACTION_TIMEOUT_SECS: u64 = 20;

/// Slack on top of the budget for the scan around the extraction.
const SCAN_SLACK: Duration = Duration::from_secs(8);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Outcome {
    Indexed,
    Failed,
    TimedOut,
    Tombstoned,
    Unchanged,
    TooLarge,
    NoLang,
    Deferred,
    Other,
}

fn outcome(stats: &ScanStats) -> Outcome {
    if stats.doc_timeouts > 0 {
        Outcome::TimedOut
    } else if stats.docs_indexed > 0 {
        Outcome::Indexed
    } else if stats.extract_failed > 0 {
        Outcome::Failed
    } else if stats.docs_tombstoned > 0 {
        Outcome::Tombstoned
    } else if stats.docs_deferred > 0 {
        Outcome::Deferred
    } else if stats.skipped_too_large > 0 {
        Outcome::TooLarge
    } else if stats.skipped_no_lang > 0 {
        Outcome::NoLang
    } else if stats.skipped_unchanged > 0 {
        Outcome::Unchanged
    } else {
        Outcome::Other
    }
}

fn config() -> Config {
    let mut config = ConfigV1::with_defaults();
    config.documents.exclude = Vec::new();
    config.documents.embed = false;
    config.code_search.embed = false;
    config.documents.extraction_timeout_secs = EXTRACTION_TIMEOUT_SECS;
    config
}

fn scan_once(root: &std::path::Path, store: &mut Store, config: &Config) -> ScanStats {
    let started = Instant::now();
    let report = scan(
        root,
        store,
        config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        basemind_engine::retrieval_wiring::backend(),
    )
    .expect("the scan itself must not fail on a malformed document");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(EXTRACTION_TIMEOUT_SECS) + SCAN_SLACK,
        "a scan of one document took {elapsed:?}, past the {EXTRACTION_TIMEOUT_SECS}s extraction budget: {:?}",
        report.stats
    );
    report.stats
}

fn check_counters(stats: &ScanStats) {
    assert!(stats.docs_with_warnings <= stats.docs_degraded, "{stats:?}");
    assert!(stats.docs_text_fallback <= stats.docs_degraded, "{stats:?}");
    assert!(stats.docs_degraded <= stats.docs_indexed, "{stats:?}");
    assert!(stats.docs_over_chunk_cap <= stats.docs_indexed, "{stats:?}");
    assert!(stats.doc_timeouts <= stats.extract_failed, "{stats:?}");
}

fn expected_second(first: Outcome) -> Option<Outcome> {
    match first {
        Outcome::Indexed => Some(Outcome::Unchanged),
        Outcome::Failed => Some(Outcome::Tombstoned),
        Outcome::TooLarge => Some(Outcome::TooLarge),
        Outcome::NoLang => Some(Outcome::NoLang),
        Outcome::Deferred => None,
        Outcome::TimedOut | Outcome::Tombstoned | Outcome::Unchanged | Outcome::Other => None,
    }
}

fn setup() {
    static INIT: Once = Once::new();
    INIT.call_once(init_isolated_cache);
}

fuzz_target!(|data: &[u8]| {
    let Some(input) = DocInput::decode(data) else { return };
    setup();
    let dir = tempfile::tempdir().expect("scratch directory");
    let root = dir.path();
    std::fs::write(root.join(input.file_name()), &input.bytes).expect("write the document");
    let config = config();
    let mut store = Store::open(root, VIEW_WORKING).expect("open the store");

    let first = scan_once(root, &mut store, &config);
    check_counters(&first);
    let first_outcome = outcome(&first);
    assert!(
        !matches!(first_outcome, Outcome::TimedOut | Outcome::Other),
        "first scan of {} ({:?} as {:?}, {} bytes): {first_outcome:?}: {first:?}",
        input.file_name(),
        input.format,
        input.labelled_as,
        input.bytes.len()
    );

    let second = scan_once(root, &mut store, &config);
    check_counters(&second);
    if let Some(expected) = expected_second(first_outcome) {
        assert_eq!(
            outcome(&second),
            expected,
            "the same bytes did not settle the same way twice ({} as {:?}): first {first:?}, second {second:?}",
            input.file_name(),
            input.format
        );
    }
});
