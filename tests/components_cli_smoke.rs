//! `basemind component` off the network: every subcommand against the bootstrap lock, which lists
//! no components. The offline behaviour is the contract these pin — `list`, `doctor` and `prune`
//! never download, and `install` refuses instead of pretending the name is unknown.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_basemind");

/// Run `basemind --json component <args>` under a private data home, returning stdout, stderr and
/// the exit status.
fn component(home: &Path, args: &[&str]) -> (Value, String, i32) {
    let out = Command::new(BIN)
        .arg("--json")
        .arg("component")
        .args(args)
        .env("BASEMIND_DATA_HOME", home)
        .env_remove("BASEMIND_OFFLINE")
        .env_remove("BASEMIND_COMPONENT_STORE")
        .env_remove("BASEMIND_COMPONENT_CACHE")
        .output()
        .expect("run basemind component");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let value = if stdout.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("unreadable JSON ({error}): {stdout}"))
    };
    (value, stderr, out.status.code().unwrap_or(-1))
}

#[test]
fn should_list_the_data_components_under_an_empty_lock() {
    let home = tempfile::tempdir().unwrap();
    let (value, stderr, code) = component(home.path(), &["list"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(value["schema_version"], 1, "{value}");
    let rows = value["components"].as_array().expect("components array");
    let names: Vec<&str> = rows.iter().filter_map(|row| row["name"].as_str()).collect();
    let mut expected = vec!["grammars".to_string(), "models".to_string()];
    expected.extend(
        basemind::models::tessdata_pins()
            .into_iter()
            .map(|pin| format!("tessdata-{}", pin.language)),
    );
    let expected_names: Vec<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(names, expected_names, "{value}");
    assert_eq!(rows[0]["command"], "basemind lang list");
    assert_eq!(rows[1]["command"], "basemind models list");
    for pin in basemind::models::tessdata_pins() {
        let name = format!("tessdata-{}", pin.language);
        let row = rows
            .iter()
            .find(|row| row["name"] == name.as_str())
            .unwrap_or_else(|| panic!("no row for {name}: {value}"));
        assert_eq!(row["kind"], "data");
        assert_eq!(row["size_bytes"], pin.size);
        assert_eq!(
            row["command"],
            format!("basemind models prefetch --ocr {}", pin.language)
        );
    }
}

#[test]
fn should_refuse_an_install_against_the_bootstrap_lock() {
    let home = tempfile::tempdir().unwrap();
    let (_, stderr, code) = component(home.path(), &["install", "resolver-python"]);
    assert_eq!(code, 2, "a usage error names the empty lock: {stderr}");
    assert!(stderr.contains("empty component lock"), "{stderr}");
}

#[test]
fn should_report_nothing_to_update_remove_or_prune() {
    let home = tempfile::tempdir().unwrap();
    for args in [&["update"][..], &["remove", "resolver-python"][..], &["prune"][..]] {
        let (value, stderr, code) = component(home.path(), args);
        assert_eq!(code, 0, "{args:?}: {stderr}");
        assert_eq!(value, Value::Array(Vec::new()), "{args:?}: {value}");
    }
}

#[test]
fn should_doctor_an_empty_lock_without_downloading() {
    let home = tempfile::tempdir().unwrap();
    let (value, stderr, code) = component(home.path(), &["doctor"]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(value["schema_version"], 1, "{value}");
    assert_eq!(value["components"], serde_json::json!([]), "{value}");
}

#[test]
fn should_print_grammars_and_models_without_json() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .args(["component", "list"])
        .env("BASEMIND_DATA_HOME", home.path())
        .output()
        .expect("run basemind component list");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("grammars"), "{stdout}");
    assert!(stdout.contains("basemind lang list"), "{stdout}");
    assert!(stdout.contains("models"), "{stdout}");
    for pin in basemind::models::tessdata_pins() {
        let name = format!("tessdata-{}", pin.language);
        assert!(stdout.contains(&name), "{stdout}");
        assert!(
            stdout.contains(&format!("basemind models prefetch --ocr {}", pin.language)),
            "{stdout}"
        );
    }
}

#[test]
fn should_scan_python_without_an_installed_component() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    for args in [&["init", "-q"][..], &["config", "commit.gpgsign", "false"][..]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(root.join("b.py"), "VALUE = 1\n").unwrap();
    std::fs::write(root.join("a.py"), "import b\n\nprint(b.VALUE)\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "-A"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        // The identity is set per call: a CI runner has no global user.name/user.email, and the
        // commit is the fixture's HEAD, not a user's.
        Command::new("git")
            .args([
                "-c",
                "user.name=basemind",
                "-c",
                "user.email=basemind@example.com",
                "commit",
                "-qm",
                "init",
            ])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );

    let scan = Command::new(BIN)
        .args(["--root", root.to_str().unwrap(), "scan", "--quiet"])
        .env("BASEMIND_DATA_HOME", home.path())
        .output()
        .expect("run basemind scan");
    assert!(
        scan.status.success(),
        "the built-in engine answers when no component is installed: {}",
        String::from_utf8_lossy(&scan.stderr)
    );

    let status = Command::new(BIN)
        .args(["--root", root.to_str().unwrap(), "--json", "status"])
        .env("BASEMIND_DATA_HOME", home.path())
        .output()
        .expect("run basemind status");
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    let value: Value = serde_json::from_slice(&status.stdout).expect("status JSON");
    assert!(value["components"].is_object(), "{value}");
    assert_eq!(value["components"]["installed"], 0, "{value}");
}
