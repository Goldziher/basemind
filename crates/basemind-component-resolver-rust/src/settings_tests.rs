use std::path::PathBuf;
use std::time::Duration;

use super::{Budgets, Configuration, Settings};

#[test]
fn should_default_to_off_with_documented_budgets() {
    let settings = Settings::default();
    assert!(!settings.enabled);
    assert_eq!(settings.max_files, 20_000);
    assert_eq!(settings.load_timeout_secs, 300);
    assert_eq!(settings.batch_timeout_secs, 60);
    assert!(!settings.build_scripts);
    assert!(!settings.proc_macros);
}

#[test]
fn should_parse_the_root_and_every_key() {
    let configuration = Configuration::parse(
        r#"
        root = "/work/repo"
        [scan]
        max_file_bytes = 5
        [code_intel.rust_analyzer]
        enabled = true
        max_files = 100
        load_timeout_secs = 30
        batch_timeout_secs = 10
        build_scripts = true
        proc_macros = true
        "#,
    )
    .expect("a valid payload");
    assert_eq!(configuration.root, Some(PathBuf::from("/work/repo")));
    assert_eq!(
        configuration.settings,
        Settings {
            enabled: true,
            max_files: 100,
            load_timeout_secs: 30,
            batch_timeout_secs: 10,
            build_scripts: true,
            proc_macros: true,
        }
    );
}

#[test]
fn should_default_when_the_table_is_absent() {
    let configuration = Configuration::parse("").expect("an empty payload");
    assert_eq!(configuration.root, None);
    assert_eq!(configuration.settings, Settings::default());
}

#[test]
fn should_refuse_an_unknown_key() {
    let error = Configuration::parse("[code_intel.rust_analyzer]\nenabeld = true\n").unwrap_err();
    assert!(error.contains("enabeld"), "{error}");
}

#[test]
fn should_refuse_a_zero_budget() {
    for key in ["max_files", "load_timeout_secs", "batch_timeout_secs"] {
        let error = Configuration::parse(&format!("[code_intel.rust_analyzer]\n{key} = 0\n")).unwrap_err();
        assert!(error.contains(key) && error.contains("at least 1"), "{error}");
    }
}

#[test]
fn should_turn_seconds_into_budgets() {
    let settings = Settings {
        load_timeout_secs: 7,
        batch_timeout_secs: 3,
        ..Settings::default()
    };
    assert_eq!(
        Budgets::from(&settings),
        Budgets {
            load: Duration::from_secs(7),
            batch: Duration::from_secs(3),
        }
    );
}

#[test]
fn should_read_the_memory_ceiling_from_the_components_limits() {
    let configuration = Configuration::parse("[components.limits]\nmemory_mb = 1024\ndeadline_secs = 9\n")
        .expect("a valid payload");
    assert_eq!(configuration.memory_mb, Some(1024));
    assert_eq!(Configuration::parse("").expect("an empty payload").memory_mb, None);
}

#[test]
fn should_refuse_a_zero_memory_ceiling() {
    let error = Configuration::parse("[components.limits]\nmemory_mb = 0\n").unwrap_err();
    assert!(error.contains("memory_mb") && error.contains("at least 1"), "{error}");
}
