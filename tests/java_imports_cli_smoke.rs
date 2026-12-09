//! Java import rows as file edges, end to end: the built binary over a scanned three-part Java
//! fixture (a plain importer and a static importer of `com/x/Foo.java`, and a two-file import cycle),
//! through `code refs --relation importers` (file and name forms), `code impact` and `code cycles`.
#![cfg(feature = "code-intel-stack")]

use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn git(root: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn write(root: &Path, rel: &str, body: &str) {
    let file = root.join(rel);
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(file, body).expect("write");
}

const PLAIN: &str = "com/y/Plain.java";
const STATIC: &str = "com/y/Stat.java";

/// `Foo` is imported by `Plain` (`import com.x.Foo;`) and `Stat` (`import static com.x.Foo.helper;`);
/// `A` and `B` import each other. Committed, then scanned.
fn java_repo() -> tempfile::TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    write(
        root,
        "com/x/Foo.java",
        "package com.x;\n\npublic class Foo {\n    public static int helper() {\n        return 1;\n    }\n}\n",
    );
    write(
        root,
        PLAIN,
        "package com.y;\n\nimport com.x.Foo;\n\npublic class Plain {\n    Foo foo;\n}\n",
    );
    write(
        root,
        STATIC,
        "package com.y;\n\nimport static com.x.Foo.helper;\n\npublic class Stat {\n    int n = helper();\n}\n",
    );
    write(
        root,
        "com/z/A.java",
        "package com.z;\n\nimport com.z.B;\n\npublic class A {\n    B b;\n}\n",
    );
    write(
        root,
        "com/z/B.java",
        "package com.z;\n\nimport com.z.A;\n\npublic class B {\n    A a;\n}\n",
    );
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    let scan = basemind(root, &["scan", "--quiet"]);
    assert!(scan.0, "{}", scan.2);
    dir
}

/// `(success, stdout, stderr)` of `basemind --root <root> <args>`.
fn basemind(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run basemind");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn json(root: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let (ok, stdout, stderr) = basemind(root, &full);
    assert!(ok, "{args:?}: {stderr}");
    serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("{args:?} is not JSON: {error}"))
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("an array: {value}"))
        .iter()
        .map(|item| item.as_str().unwrap_or_else(|| panic!("a string: {item}")))
        .collect()
}

#[test]
fn a_plain_and_a_static_importer_are_both_importers_of_the_class_file() {
    let dir = java_repo();
    let root = dir.path();

    let by_file = json(
        root,
        &["code", "refs", "--relation", "importers", "--path", "com/x/Foo.java"],
    );
    assert_eq!(
        by_file["by_depth"],
        serde_json::json!({ "1": [PLAIN, STATIC] }),
        "{by_file}"
    );

    let by_name = json(root, &["code", "refs", "Foo", "--relation", "importers"]);
    assert_eq!(strings(&by_name["paths"]), [PLAIN, STATIC], "{by_name}");
}

#[test]
fn impact_of_the_class_file_reaches_both_importers() {
    let dir = java_repo();
    let impact = json(dir.path(), &["code", "impact", "com/x/Foo.java"]);
    let affected: Vec<&str> = impact["affected"]
        .as_array()
        .unwrap_or_else(|| panic!("affected rows: {impact}"))
        .iter()
        .map(|row| row["path"].as_str().expect("path"))
        .collect();
    assert_eq!(affected, [PLAIN, STATIC], "{impact}");
}

/// `A` and `B` import each other, so they are a cycle. `Plain` and `Stat` share a package and see
/// each other without an import: the implicit edge is no cycle unless `--include-package-edges` asks
/// for it.
#[test]
fn cycles_reports_the_explicit_java_cycle_and_the_package_cycle_only_when_asked() {
    let dir = java_repo();
    let report = json(dir.path(), &["code", "cycles"]);
    assert_eq!(report["cycle_count"], 1, "{report}");
    assert_eq!(
        strings(&report["cycles"][0]["files"]),
        ["com/z/A.java", "com/z/B.java"],
        "{report}"
    );

    let with_package = json(dir.path(), &["code", "cycles", "--include-package-edges"]);
    assert_eq!(with_package["cycle_count"], 2, "{with_package}");
    assert_eq!(
        strings(&with_package["cycles"][0]["files"]),
        [PLAIN, STATIC],
        "{with_package}"
    );
}

/// Files of one package that import nothing from each other still depend on each other: each is an
/// importer of the rest, and a change to one reaches the others.
#[test]
fn package_siblings_are_importers_and_impact_dependents_but_no_cycle() {
    let dir = java_repo();
    let root = dir.path();
    let importers = json(root, &["code", "refs", "--relation", "importers", "--path", PLAIN]);
    assert_eq!(
        importers["by_depth"],
        serde_json::json!({ "1": [STATIC] }),
        "{importers}"
    );

    let impact = json(root, &["code", "impact", PLAIN]);
    let affected: Vec<&str> = impact["affected"]
        .as_array()
        .unwrap_or_else(|| panic!("affected rows: {impact}"))
        .iter()
        .map(|row| row["path"].as_str().expect("path"))
        .collect();
    assert_eq!(affected, [STATIC], "{impact}");
}
