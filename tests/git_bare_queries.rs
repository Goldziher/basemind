//! Issue #550: a workspace rooted at a bare repository, scanned at a revision, answers the six read
//! tools from the commit's objects with no work tree on disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn run(cwd: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A normal clone with two commits and a bare clone of it. `a.rs` gains a function in the second
/// commit; `b.rs` calls the first one.
fn fixture(scratch: &Path) -> PathBuf {
    basemind::store::init_isolated_cache();
    let normal = dunce::canonicalize(scratch).expect("canonical scratch").join("normal");
    fs::create_dir_all(&normal).unwrap();
    run(&normal, &["init", "-q", "-b", "main"]);
    run(&normal, &["config", "commit.gpgsign", "false"]);
    fs::write(normal.join("a.rs"), "pub fn alpha() -> u32 {\n    1 // MARKER_ONE\n}\n").unwrap();
    fs::write(normal.join("b.rs"), "pub fn beta() {\n    alpha();\n}\n").unwrap();
    run(&normal, &["add", "."]);
    run(&normal, &["commit", "-qm", "first"]);
    fs::write(
        normal.join("a.rs"),
        "pub fn alpha() -> u32 {\n    1 // MARKER_ONE\n}\n\npub fn gamma() -> u32 {\n    2 // MARKER_TWO\n}\n",
    )
    .unwrap();
    run(&normal, &["commit", "-qam", "second"]);
    let bare = normal.parent().unwrap().join("mirror.git");
    run(
        scratch,
        &[
            "clone",
            "-q",
            "--bare",
            normal.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    bare
}

/// Run `basemind --root <root> --json [--view <view>] <args>`, returning the parsed answer.
fn answer(root: &Path, view: Option<&str>, args: &[&str]) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_basemind"));
    command.args(["--root", root.to_str().unwrap(), "--json"]);
    if let Some(view) = view {
        command.args(["--view", view]);
    }
    let output = command.args(args).output().expect("run basemind");
    assert!(
        output.status.success(),
        "basemind {args:?} failed on {}: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&output.stdout)));
    if let Some(object) = value.as_object_mut() {
        object.remove("elapsed_us");
        object.remove("startup_us");
    }
    value
}

#[test]
fn six_queries_answer_from_a_bare_revision_with_no_work_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = fixture(tmp.path());
    let head = basemind::testing::git_command()
        .args(["rev-parse", "HEAD"])
        .current_dir(&bare)
        .output()
        .expect("git rev-parse");
    assert!(head.status.success(), "rev-parse");
    let sha = String::from_utf8_lossy(&head.stdout).trim().to_string();
    let view = format!("rev-{}", &sha[..7]);

    let scan = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args([
            "--root",
            bare.to_str().unwrap(),
            "scan",
            "--quiet",
            "--no-git-history",
            "--rev",
            "HEAD",
        ])
        .output()
        .expect("run basemind scan");
    assert!(
        scan.status.success(),
        "scan --rev on a bare root: {}",
        String::from_utf8_lossy(&scan.stderr)
    );
    assert!(
        !bare.join("basemind.toml").exists() && !bare.join("a.rs").exists(),
        "the scan checks nothing out into the bare repository"
    );

    let symbols = answer(&bare, Some(&view), &["code", "symbols", "gamma"]);
    assert!(
        symbols["results"].as_array().is_some_and(|rows| rows
            .iter()
            .any(|row| row.as_str().is_some_and(|row| row.starts_with("a.rs:5:")))),
        "code_symbols: {symbols}"
    );

    let refs = answer(&bare, Some(&view), &["code", "refs", "alpha"]);
    assert!(
        refs["hits"]["b.rs"].as_array().is_some_and(|rows| rows.len() == 1),
        "code_refs: {refs}"
    );

    let read = answer(&bare, Some(&view), &["code", "read", "a.rs", "--symbol", "gamma"]);
    assert!(
        read["body"].as_str().is_some_and(|body| body.contains("MARKER_TWO")),
        "code_read: {read}"
    );

    let grep = answer(&bare, Some(&view), &["code", "grep", "MARKER_TWO"]);
    assert!(
        grep["hits"]["a.rs"]
            .as_object()
            .is_some_and(|by_symbol| by_symbol
                .values()
                .any(|lines| lines.as_array().is_some_and(|lines| lines
                    .iter()
                    .any(|line| line.as_str().is_some_and(|line| line.contains("MARKER_TWO")))))),
        "code_grep: {grep}"
    );

    let log = answer(&bare, None, &["git", "log"]);
    assert_eq!(log["commits"].as_array().map(Vec::len), Some(2), "git_log: {log}");

    let blame = answer(&bare, None, &["git", "blame", "a.rs"]);
    assert!(
        blame["hunks"].as_array().is_some_and(|rows| !rows.is_empty()),
        "git_blame: {blame}"
    );
    assert!(
        !bare.join("a.rs").exists() && !bare.join(".basemind").exists(),
        "no query checked anything out beside the bare repository"
    );
}
