use super::*;
use crate::config::{ExternalIndexFormat, ExternalIndexesConfig};
use crate::intel::external_index::IndexStatus;

fn index(languages: &[&str], status: IndexStatus) -> ResolvedIndex {
    ResolvedIndex {
        rel: "index.scip".to_string(),
        path: "/repo/index.scip".into(),
        format: ExternalIndexFormat::Scip,
        languages: languages.iter().map(|language| (*language).to_string()).collect(),
        size_bytes: 10,
        modified: None,
        max_bytes: 1024,
        status,
        detected: false,
    }
}

fn record(state: IngestState, note: Option<&str>) -> IngestRecord {
    IngestRecord {
        fingerprint: "fp".to_string(),
        state,
        note: note.map(str::to_string),
        documents: 3,
        edges: 40,
        stale: 2,
        dropped: 1,
    }
}

#[test]
fn a_record_round_trips() {
    let original = record(IngestState::Ingested, Some("5 commits behind"));
    assert_eq!(IngestRecord::decode(&original.encode()), Some(original));
}

#[test]
fn bytes_that_are_not_a_record_decode_to_none() {
    assert_eq!(IngestRecord::decode(b"not json"), None);
    assert_eq!(IngestRecord::decode(b""), None);
}

#[test]
fn the_fingerprint_key_changes_with_the_file_identity_and_the_languages() {
    let go = index(&["go"], IndexStatus::Usable);
    let all = index(&[], IndexStatus::Usable);
    assert_eq!(fingerprint_key("a", &go), "a|scip|go");
    assert_eq!(fingerprint_key("a", &all), "a|scip|");
    assert_ne!(fingerprint_key("a", &go), fingerprint_key("b", &go));
}

#[test]
fn coverage_carries_the_counts_of_the_last_ingest() {
    let row = ExternalIndexCoverage::of(
        &index(&[], IndexStatus::Usable),
        Some(&record(IngestState::Ingested, None)),
    );
    assert_eq!(row.path, "index.scip");
    assert_eq!(row.format, "scip");
    assert_eq!(row.state, Some(IngestState::Ingested));
    assert_eq!((row.documents, row.edges, row.stale, row.dropped), (3, 40, 2, 1));
    assert_eq!(row.note, None);
}

#[test]
fn coverage_of_an_index_never_ingested_has_no_state_and_zero_counts() {
    let row = ExternalIndexCoverage::of(&index(&[], IndexStatus::Usable), None);
    assert_eq!(row.state, None);
    assert_eq!((row.documents, row.edges, row.stale, row.dropped), (0, 0, 0, 0));
}

#[test]
fn a_missing_file_replaces_the_records_note() {
    let row = ExternalIndexCoverage::of(
        &index(&[], IndexStatus::Missing),
        Some(&record(IngestState::Ingested, Some("old note"))),
    );
    assert_eq!(
        row.note.as_deref(),
        Some("external index `index.scip` does not exist; run your indexer to create it")
    );
}

fn entry(path: &str) -> crate::config::ExternalIndexEntry {
    crate::config::ExternalIndexEntry {
        path: path.to_string(),
        format: ExternalIndexFormat::Scip,
        languages: Vec::new(),
        command: None,
        args: Vec::new(),
        max_mb: 8,
    }
}

#[test]
fn a_disabled_configuration_reports_no_coverage() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let config = ExternalIndexesConfig {
        enabled: false,
        index: vec![entry("index.scip")],
        ..ExternalIndexesConfig::default()
    };
    assert_eq!(coverage(dir.path(), &config, None), Vec::new());
}

#[test]
fn an_enabled_index_that_was_never_ingested_reports_a_row_without_a_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let config = ExternalIndexesConfig {
        enabled: true,
        index: vec![entry("index.scip"), entry("gone.scip")],
        ..ExternalIndexesConfig::default()
    };
    let rows = coverage(dir.path(), &config, None);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].path.as_str(), rows[0].state, rows[0].note.clone()),
        ("index.scip", None, None)
    );
    assert_eq!(rows[1].path, "gone.scip");
    assert!(
        rows[1]
            .note
            .as_deref()
            .expect("a missing index says so")
            .contains("does not exist")
    );
}
