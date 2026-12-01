//! A scan over more candidates than one drive chunk holds, so chunks overlap, ends with the same
//! file map, counts and rescan behaviour as a serial drive.

use crate::config::{Config, ConfigV1};
use crate::scanner::{EmbedMode, ScanReport, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

/// Several chunks at any plausible pool width: a chunk holds at least 1024 candidates and 64 per
/// worker.
const FILES: usize = 6000;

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
        crate::scan_retrieval::Retrieval::inert(),
    )
    .expect("scan")
}

fn rel(index: usize) -> String {
    format!("pkg{}/file{index}.rs", index % 40)
}

#[test]
fn a_scan_spanning_many_overlapping_chunks_records_every_file_once() {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for index in 0..FILES {
        let path = root.join(rel(index));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, format!("pub fn f{index}() -> usize {{ {index} }}\n")).expect("write");
    }
    let config = config();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");

    let report = full_scan(root, &mut store, &config);
    assert_eq!(report.stats.scanned, FILES);
    assert_eq!(report.stats.updated, FILES);
    assert_eq!(report.stats.read_failed + report.stats.extract_failed, 0);
    for index in 0..FILES {
        let entry = store
            .lookup(rel(index))
            .unwrap_or_else(|| panic!("{} is in the file map", rel(index)));
        assert!(!entry.language.is_empty());
    }

    let rescan = full_scan(root, &mut store, &config);
    assert_eq!(rescan.stats.scanned, FILES);
    assert_eq!(rescan.stats.skipped_unchanged, FILES);
    assert_eq!(rescan.stats.updated, 0);
}
