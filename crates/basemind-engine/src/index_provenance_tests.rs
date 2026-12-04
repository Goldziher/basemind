use std::path::Path;

use super::*;
use crate::scan_retrieval::Retrieval;
use crate::scanner::{EmbedMode, scan};
use crate::store::{Store, VIEW_WORKING};

fn config() -> Config {
    let mut config = crate::config::default_for_root(Path::new("."));
    config.code_search.enabled = false;
    config
}

fn revision(commit: &str) -> Revision {
    Revision {
        commit: Some(commit.to_string()),
        tree: None,
        dirty: false,
    }
}

fn scan_once(provenance: Option<&Provenance>, commit: &str, at: u64) -> Provenance {
    Provenance::after_scan(provenance, Some(revision(commit)), Builder::current(&config()), at)
}

#[test]
fn a_first_scan_is_scanned_with_one_history_step() {
    let provenance = scan_once(None, "aaaa", 10);
    assert_eq!(provenance.origin, OriginKind::Scanned);
    assert_eq!(provenance.revision, Some(revision("aaaa")));
    assert_eq!(provenance.history.len(), 1);
    assert_eq!(provenance.history[0].at, 10);
}

#[test]
fn an_import_then_two_scans_leave_three_ordered_steps_and_stay_imported() {
    let imported = Provenance::after_import(
        Some(&scan_once(None, "base", 1)),
        Builder::current(&config()),
        Some("ci".to_string()),
        "digest".to_string(),
        2,
    );
    let one = scan_once(Some(&imported), "one", 3);
    let two = scan_once(Some(&one), "two", 4);
    let origins: Vec<OriginKind> = two.history.iter().map(|step| step.origin).collect();
    assert_eq!(
        origins,
        [
            OriginKind::Scanned,
            OriginKind::Imported,
            OriginKind::Scanned,
            OriginKind::Scanned
        ]
    );
    assert_eq!(two.origin, OriginKind::Imported);
    assert_eq!(two.history[1].label.as_deref(), Some("ci"));
    assert_eq!(two.history[1].archive_digest.as_deref(), Some("digest"));
    assert_eq!(two.revision, Some(revision("two")));
}

#[test]
fn passes_over_one_revision_share_a_step() {
    let first = scan_once(None, "aaaa", 10);
    let again = scan_once(Some(&first), "aaaa", 20);
    assert_eq!(again.history.len(), 1);
    assert_eq!(again.history[0].at, 20);
}

#[test]
fn the_history_keeps_the_newest_steps_up_to_the_bound() {
    let mut provenance = scan_once(None, "r0", 0);
    for n in 1..(HISTORY_MAX as u64 + 8) {
        provenance = scan_once(Some(&provenance), &format!("r{n}"), n);
    }
    assert_eq!(provenance.history.len(), HISTORY_MAX);
    assert_eq!(
        provenance.history.last().map(|step| step.at),
        Some(HISTORY_MAX as u64 + 7)
    );
    assert_eq!(provenance.history.first().map(|step| step.at), Some(8));
}

#[test]
fn a_provenance_round_trips_through_msgpack_without_a_path_or_host() {
    let provenance = scan_once(None, "aaaa", 10);
    let bytes = rmp_serde::to_vec_named(&provenance).expect("encode");
    let back: Provenance = rmp_serde::from_slice(&bytes).expect("decode");
    assert_eq!(back, provenance);
    let json = serde_json::to_string(&provenance).expect("json");
    assert!(!json.contains('/') && !json.contains('\\'), "{json}");
}

#[test]
fn a_full_scan_records_the_provenance_and_it_survives_a_reopen() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("basemind.toml"), "[scan]\n").expect("marker");
    std::fs::write(dir.path().join("a.rs"), "pub fn a() {}\n").expect("write");
    let mut store = Store::open(dir.path(), VIEW_WORKING).expect("open");
    scan(
        dir.path(),
        &mut store,
        &config(),
        crate::scanner::ScanSource::WorkingTree,
        EmbedMode::Inline,
        Retrieval::none(),
    )
    .expect("scan");
    let recorded = store
        .index
        .provenance
        .clone()
        .expect("a finished scan records provenance");
    assert_eq!(recorded.origin, OriginKind::Scanned);
    assert_eq!(recorded.builder, Builder::current(&config()));
    assert_eq!(recorded.history.len(), 1);
    drop(store);

    let reopened = Store::open(dir.path(), VIEW_WORKING).expect("reopen");
    assert_eq!(reopened.index.provenance, Some(recorded));
}
