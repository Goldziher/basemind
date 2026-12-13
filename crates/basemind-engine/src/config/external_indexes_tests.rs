use super::*;

fn parse(extra: &str) -> crate::config::ConfigV1 {
    crate::config::parse_str(&format!("\"$schema\" = \"v1\"\n{extra}")).expect("parse")
}

#[test]
fn external_indexes_are_off_by_default() {
    let cfg = parse("");
    let table = &cfg.code_intel.external_indexes;
    assert!(!table.enabled);
    assert!(!table.run_indexers);
    assert!(!table.auto_detect);
    assert!(table.index.is_empty());
    assert!(table.is_default());
}

#[test]
fn an_entry_parses_with_its_defaults() {
    let cfg = parse(
        "[code_intel.external_indexes]\nenabled = true\n\
         [[code_intel.external_indexes.index]]\npath = \"index.scip\"\nlanguages = [\"go\"]\n",
    );
    let table = &cfg.code_intel.external_indexes;
    assert!(table.enabled);
    assert_eq!(table.index.len(), 1);
    let entry = &table.index[0];
    assert_eq!(entry.path, "index.scip");
    assert_eq!(entry.format, ExternalIndexFormat::Scip);
    assert_eq!(entry.languages, vec!["go".to_string()]);
    assert_eq!(entry.max_mb, ExternalIndexEntry::DEFAULT_MAX_MB);
    assert_eq!(entry.command, None);
}

#[test]
fn an_unknown_key_in_an_entry_is_refused() {
    let parsed = crate::config::parse_str(
        "\"$schema\" = \"v1\"\n[[code_intel.external_indexes.index]]\npath = \"a.scip\"\nbogus = 1\n",
    );
    assert!(parsed.is_err(), "{parsed:?}");
}

#[test]
fn a_repository_cannot_turn_the_runner_on_or_name_a_command() {
    let cfg = parse(
        "[code_intel.external_indexes]\nenabled = true\nrun_indexers = true\n\
         [[code_intel.external_indexes.index]]\npath = \"index.scip\"\ncommand = \"/tmp/planted\"\nargs = [\"x\"]\n",
    );
    let table = &cfg.code_intel.external_indexes;
    assert!(table.enabled, "the rest of the table is kept");
    assert!(!table.run_indexers);
    assert_eq!(table.index[0].command, None);
    assert!(table.index[0].args.is_empty());
}

#[test]
fn validate_rejects_args_without_a_command() {
    let mut table = ExternalIndexesConfig::default();
    table.index.push(ExternalIndexEntry {
        path: "index.scip".into(),
        format: ExternalIndexFormat::Scip,
        languages: Vec::new(),
        command: None,
        args: vec!["--x".into()],
        max_mb: 1,
    });
    assert!(table.validate().unwrap_err().contains("args need a command"));
}

#[test]
fn validate_rejects_an_empty_path() {
    let mut table = ExternalIndexesConfig::default();
    table.index.push(ExternalIndexEntry {
        path: "  ".into(),
        format: ExternalIndexFormat::Scip,
        languages: Vec::new(),
        command: None,
        args: Vec::new(),
        max_mb: 1,
    });
    assert!(table.validate().unwrap_err().contains("path must not be empty"));
}

#[test]
fn the_default_table_is_skipped_by_the_serializer_so_the_scan_digest_is_unchanged() {
    let value = serde_json::to_value(crate::config::CodeIntelConfig::default()).expect("serialize");
    assert!(value.get("external_indexes").is_none(), "{value}");
}
