//! SQL relations end to end: after a scan, `code refs` lists a view, `ALTER` and `DROP` as uses of
//! the schema-qualified table they name, and `a.users` is not a use of `b.users`.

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

/// Two schemas' `users` tables, each read by its own view; schema `a` also `ALTER`s its table and
/// schema `b` `DROP`s its table. Committed, then scanned.
fn sql_repo() -> tempfile::TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    write(
        root,
        "a/schema.sql",
        "CREATE TABLE a.users (id int);\nCREATE VIEW a.active AS SELECT * FROM a.users;\nALTER TABLE a.users ADD COLUMN name text;\n",
    );
    write(
        root,
        "b/schema.sql",
        "CREATE TABLE b.users (id int);\nCREATE VIEW b.active AS SELECT * FROM b.users;\nDROP TABLE b.users;\n",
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

#[test]
fn a_view_of_one_schema_is_a_caller_of_its_table_and_not_the_other_schema() {
    let dir = sql_repo();
    let a = json(dir.path(), &["code", "refs", "a.users"]);
    assert_eq!(
        a["hits"],
        serde_json::json!({ "a/schema.sql": [{ "line": 2 }, { "line": 3 }] }),
        "{a}"
    );
    let b = json(dir.path(), &["code", "refs", "b.users"]);
    assert_eq!(
        b["hits"],
        serde_json::json!({ "b/schema.sql": [{ "line": 2 }, { "line": 3 }] }),
        "{b}"
    );
}
