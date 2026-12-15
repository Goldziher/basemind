use super::*;
use crate::config::{ExternalIndexEntry, ExternalIndexesConfig};

fn entry(path: &str, max_mb: u64) -> ExternalIndexEntry {
    ExternalIndexEntry {
        path: path.to_string(),
        format: ExternalIndexFormat::Scip,
        languages: vec!["go".to_string()],
        command: None,
        args: Vec::new(),
        max_mb,
    }
}

#[test]
fn defaults_read_nothing_even_when_artefacts_exist() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let resolved = resolve_configured(dir.path(), &ExternalIndexesConfig::default());
    assert!(resolved.is_empty());
}

#[test]
fn enabled_without_entries_or_auto_detect_still_reads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let config = ExternalIndexesConfig {
        enabled: true,
        ..ExternalIndexesConfig::default()
    };
    assert!(resolve_configured(dir.path(), &config).is_empty());
}

#[test]
fn auto_detect_resolves_the_artefacts_it_finds() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let config = ExternalIndexesConfig {
        enabled: true,
        auto_detect: true,
        ..ExternalIndexesConfig::default()
    };
    let resolved = resolve_configured(dir.path(), &config);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].rel, "index.scip");
    assert!(resolved[0].detected);
    assert_eq!(resolved[0].status, IndexStatus::Usable);
}

#[test]
fn a_missing_entry_is_a_warning_not_a_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ExternalIndexesConfig {
        enabled: true,
        index: vec![entry("gone.scip", 8)],
        ..ExternalIndexesConfig::default()
    };
    let resolved = resolve_configured(dir.path(), &config);
    assert_eq!(resolved[0].status, IndexStatus::Missing);
    assert!(
        resolved[0]
            .status
            .warning("gone.scip")
            .expect("warning")
            .contains("does not exist")
    );
}

#[test]
fn an_oversized_entry_is_skipped_with_a_warning() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("big.scip"), vec![0u8; 2 * 1024 * 1024]).expect("write");
    let config = ExternalIndexesConfig {
        enabled: true,
        index: vec![entry("big.scip", 1)],
        ..ExternalIndexesConfig::default()
    };
    let resolved = resolve_configured(dir.path(), &config);
    assert_eq!(
        resolved[0].status,
        IndexStatus::TooLarge {
            size_bytes: 2 * 1024 * 1024,
            max_bytes: 1024 * 1024
        }
    );
    assert!(
        resolved[0]
            .status
            .warning("big.scip")
            .expect("warning")
            .contains("over its max_mb of 1 MiB")
    );
}

#[test]
fn a_usable_entry_has_no_warning() {
    assert_eq!(IndexStatus::Usable.warning("a.scip"), None);
}

fn enabled_with(entries: Vec<ExternalIndexEntry>) -> ExternalIndexesConfig {
    ExternalIndexesConfig {
        enabled: true,
        index: entries,
        ..ExternalIndexesConfig::default()
    }
}

#[test]
fn a_change_to_a_configured_index_file_touches_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let config = enabled_with(vec![entry("index.scip", 8)]);
    assert!(touches_configured_index(
        dir.path(),
        &config,
        &["index.scip".to_string()]
    ));
    assert!(!touches_configured_index(
        dir.path(),
        &config,
        &["src/main.go".to_string()]
    ));
    assert!(!touches_configured_index(
        dir.path(),
        &config,
        &["index.scip.bak".to_string()]
    ));
}

#[test]
fn a_change_inside_an_index_store_directory_touches_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("store/v5")).expect("mkdir");
    let mut store = entry("store", 8);
    store.format = ExternalIndexFormat::Indexstore;
    let config = enabled_with(vec![store]);
    assert!(touches_configured_index(
        dir.path(),
        &config,
        &["store/v5/units/main.o".to_string()]
    ));
    assert!(!touches_configured_index(
        dir.path(),
        &config,
        &["storefront/a.swift".to_string()]
    ));
}

#[test]
fn a_disabled_configuration_touches_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let mut config = enabled_with(vec![entry("index.scip", 8)]);
    config.enabled = false;
    assert!(!touches_configured_index(
        dir.path(),
        &config,
        &["index.scip".to_string()]
    ));
}

#[test]
fn the_touched_indexes_are_the_changed_paths_that_name_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let config = enabled_with(vec![entry("index.scip", 8)]);
    let rels = [
        "src/main.go".to_string(),
        "index.scip".to_string(),
        "index.scip.bak".to_string(),
    ];
    assert_eq!(
        touched_configured_indexes(dir.path(), &config, &rels),
        vec!["index.scip".to_string()]
    );
}

#[test]
fn rebuilt_index_paths_keep_only_configured_indexes_and_nothing_when_disabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("index.scip"), b"x").expect("write");
    let mut config = enabled_with(vec![entry("index.scip", 8)]);
    let dropped = vec![dir.path().join("index.scip"), dir.path().join("other.scip")];
    assert_eq!(
        rebuilt_index_paths(dir.path(), &config, &dropped),
        vec![dir.path().join("index.scip")]
    );
    config.enabled = false;
    assert!(rebuilt_index_paths(dir.path(), &config, &dropped).is_empty());
}
