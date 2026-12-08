//! The document lane under a read failure. A retrieval-layer test: it scans with this build's
//! document lane, which the core scan tests do not reach.

use crate::config::{Config, ConfigV1};
use crate::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

fn config() -> Config {
    let mut config = ConfigV1::with_defaults();
    config.documents.exclude = Vec::new();
    config.documents.embed = false;
    config.code_search.embed = false;
    config
}

fn full_scan(root: &std::path::Path, store: &mut Store, config: &Config) -> ScanReport {
    scan(
        root,
        store,
        config,
        ScanSource::WorkingTree,
        EmbedMode::Inline,
        crate::scanner_vectors::test_retrieval(),
    )
    .expect("scan")
}

/// Make `path` unreadable; `false` when the process can read it anyway (running as root), where
/// the read failure this test needs cannot be produced.
fn lock(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
    std::fs::read(path).is_err()
}

fn unlock(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
}

/// The document lane keeps its entry on the same terms as a code file
/// (`scanner_drive::failure_tests`).
#[test]
fn a_document_that_cannot_be_read_keeps_its_entry() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let file = root.join("notes.md");
    std::fs::write(&file, b"# Notes\n\nPhotosynthesis turns light into sugar.\n").expect("write");
    let config = config();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    assert_eq!(full_scan(root, &mut store, &config).stats.docs_indexed, 1);
    assert!(store.lookup_doc("notes.md").is_some());

    std::fs::write(&file, b"# Notes\n\nChlorophyll absorbs red and blue light.\n\n").expect("rewrite");
    if !lock(&file) {
        return;
    }
    let report = full_scan(root, &mut store, &config);
    assert_eq!(report.stats.read_failed, 1);
    assert_eq!(report.stats.removed, 0);
    assert!(store.lookup_doc("notes.md").is_some());

    let report = crate::scanner::scan_paths(
        root,
        &mut store,
        &config,
        std::slice::from_ref(&file),
        EmbedMode::Inline,
        crate::scanner_vectors::test_retrieval(),
    )
    .expect("rescan");
    assert_eq!(report.stats.removed, 0);
    assert!(store.lookup_doc("notes.md").is_some());
    unlock(&file);
}

/// A document whose bytes cannot be parsed fails the same way on every scan, so the first scan
/// reports the failure and the next skips it until the file changes.
#[test]
fn a_document_that_cannot_be_parsed_is_not_re_extracted_by_the_next_scan() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let file = root.join("broken.docx");
    std::fs::write(&file, b"PK\x03\x04 not a zip archive").expect("write");
    let config = config();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");

    let first = full_scan(root, &mut store, &config);
    assert_eq!(first.stats.extract_failed, 1, "{:?}", first.stats);

    let second = full_scan(root, &mut store, &config);
    assert_eq!(second.stats.extract_failed, 0, "{:?}", second.stats);
    assert_eq!(second.stats.docs_tombstoned, 1, "{:?}", second.stats);

    std::fs::write(&file, b"PK\x03\x04 a different broken archive").expect("rewrite");
    let third = full_scan(root, &mut store, &config);
    assert_eq!(
        third.stats.extract_failed, 1,
        "an edited file is tried again: {:?}",
        third.stats
    );
}

/// A document the memory estimate refuses is a verdict on its `(size, mtime)` and the ceiling: the
/// next scan skips it without reading it, and a different ceiling evaluates it again.
#[test]
fn a_document_refused_by_the_memory_estimate_is_not_read_again_until_the_ceiling_changes() {
    use crate::config::MaxFootprint;
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let file = root.join("big.md");
    std::fs::write(&file, b"# Big\n\nPhotosynthesis turns light into sugar.\n").expect("write");
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|f| f.set_modified(old))
        .expect("stamp mtime");
    let mut config = config();
    config.resources.max_footprint_mb = MaxFootprint::Mebibytes(1);
    let mut store = Store::open(root, VIEW_WORKING).expect("open");

    let first = full_scan(root, &mut store, &config);
    assert_eq!(first.stats.skipped_too_large, 1, "{:?}", first.stats);
    let refusal = store
        .lookup_doc_tombstone("big.md")
        .and_then(|t| t.refusal.clone())
        .expect("the refusal is recorded");
    assert_eq!(refusal.footprint_limit_mb, 1);

    let locked = lock(&file);
    let second = full_scan(root, &mut store, &config);
    assert_eq!(second.stats.skipped_too_large, 1, "still counted: {:?}", second.stats);
    if locked {
        assert_eq!(
            second.stats.read_failed, 0,
            "an unchanged refusal is not read: {:?}",
            second.stats
        );
    }
    unlock(&file);

    config.resources.max_footprint_mb = MaxFootprint::Mebibytes(2);
    let third = full_scan(root, &mut store, &config);
    assert_eq!(third.stats.skipped_too_large, 1, "{:?}", third.stats);
    assert_eq!(
        store
            .lookup_doc_tombstone("big.md")
            .and_then(|t| t.refusal.as_ref().map(|r| r.footprint_limit_mb)),
        Some(2),
        "a changed ceiling is evaluated again"
    );

    config.resources.max_footprint_mb = MaxFootprint::Mebibytes(4096);
    let fourth = full_scan(root, &mut store, &config);
    assert_eq!(fourth.stats.docs_indexed, 1, "{:?}", fourth.stats);
    assert!(!store.has_doc_tombstone("big.md"));
}
