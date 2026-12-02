//! `basemind git cochange` end to end (#586): a repository where one file changes with another in
//! eight of ten commits, scanned, then queried by the one-shot CLI. The window is anchored at HEAD's
//! commit time, so the fixture's dates fix the answer whatever day the test runs.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

/// HEAD's commit time; every other date is days before it.
const HEAD_TIME: i64 = 1_750_000_000;
const DAY: i64 = 86_400;

fn git(root: &Path, args: &[&str], days: i64) {
    let date = HEAD_TIME - days * DAY;
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@x")
        .env("GIT_AUTHOR_DATE", format!("@{date} +0000"))
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_DATE", format!("@{date} +0000"))
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn commit(root: &Path, files: &[(&str, String)], days: i64) {
    for (path, text) in files {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(root, &["add", "-A"], days);
    git(root, &["commit", "-qm", "change"], days);
}

/// `a.rs` changes in ten commits, with `b.sql` and the generated `gen/a.pb.go` in the first eight
/// and with nothing else in the last two; one more commit changes 60 files, `a.rs` among them.
fn build_and_scan() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], 40);
    git(root, &["config", "commit.gpgsign", "false"], 40);
    for round in 0..10 {
        let mut files = vec![("a.rs", format!("pub fn a{round}() {{}}\n"))];
        if round < 8 {
            files.push(("b.sql", format!("-- {round}\n")));
            files.push(("gen/a.pb.go", format!("package gen // {round}\n")));
        }
        commit(root, &files, 30 - round);
    }
    let wide: Vec<(String, String)> = (0..60).map(|i| (format!("wide/w{i}.txt"), "w\n".to_string())).collect();
    let mut files: Vec<(&str, String)> = wide.iter().map(|(path, text)| (path.as_str(), text.clone())).collect();
    files.push(("a.rs", "pub fn wide() {}\n".to_string()));
    commit(root, &files, 0);
    let status = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["--root", root.to_str().unwrap(), "scan", "--quiet"])
        .status()
        .expect("run basemind scan");
    assert!(status.success(), "basemind scan failed");
    dir
}

fn cochange(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["--root", root.to_str().unwrap(), "--json", "git", "cochange"])
        .args(args)
        .output()
        .expect("run basemind git cochange")
}

fn json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "git cochange failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&output.stdout)))
}

fn paths(response: &Value) -> Vec<&str> {
    response["files"]
        .as_array()
        .unwrap_or_else(|| panic!("files: {response}"))
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect()
}

#[test]
fn a_file_changing_with_the_target_in_eight_of_ten_commits_is_listed_with_its_support_and_confidence() {
    let dir = build_and_scan();
    let response = json(&cochange(dir.path(), &["a.rs", "--since", "60d"]));
    assert_eq!(paths(&response), ["b.sql"], "{response}");
    let row = &response["files"][0];
    assert_eq!(row["support"], 8, "{response}");
    assert_eq!(row["confidence"], 0.8, "{response}");
    // The 61-file commit is over the cap: it is skipped, so the target has ten commits, not eleven.
    assert_eq!(response["commits_considered"], 10, "{response}");
    assert_eq!(response["commits_skipped"], 1, "{response}");
    assert_eq!(response["target_commits"], 10, "{response}");
}

#[test]
fn a_generated_file_is_listed_only_when_asked_for() {
    let dir = build_and_scan();
    let with = json(&cochange(dir.path(), &["a.rs", "--since", "60d", "--include-generated"]));
    assert_eq!(paths(&with), ["b.sql", "gen/a.pb.go"], "{with}");
    let without = json(&cochange(dir.path(), &["a.rs", "--since", "60d"]));
    assert_eq!(paths(&without), ["b.sql"], "{without}");
}

#[test]
fn raising_the_cap_counts_the_wide_commit_and_a_zero_bound_is_refused() {
    let dir = build_and_scan();
    let response = json(&cochange(dir.path(), &["a.rs", "--since", "60d", "--max-commit-files", "100", "--min-support", "1"]));
    assert_eq!(response["commits_skipped"], 0, "{response}");
    assert_eq!(response["target_commits"], 11, "{response}");
    assert!(paths(&response).contains(&"wide/w0.txt"), "{response}");

    let refused = cochange(dir.path(), &["a.rs", "--min-support", "0"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("min_support"));
}
