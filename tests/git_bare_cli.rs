//! Issue #548: a workspace rooted at a bare repository answers `basemind git` like a normal clone
//! of the same history, and the work-tree-only operations answer unavailable without reading
//! outside the repository directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

/// A normal clone with two commits and a bare clone of it. Returns `(normal, bare)`.
fn fixture(scratch: &Path) -> (PathBuf, PathBuf) {
    basemind::store::init_isolated_cache();
    let normal = dunce::canonicalize(scratch).expect("canonical scratch").join("normal");
    fs::create_dir_all(&normal).unwrap();
    run(&normal, &["init", "-q", "-b", "main"]);
    run(&normal, &["config", "commit.gpgsign", "false"]);
    fs::write(normal.join("a.rs"), "fn a() {}\n").unwrap();
    fs::write(normal.join("b.rs"), "fn b() {}\n").unwrap();
    run(&normal, &["add", "."]);
    run(&normal, &["commit", "-qm", "first"]);
    fs::write(normal.join("a.rs"), "fn a() {}\nfn c() {}\n").unwrap();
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
    (normal, bare)
}

fn basemind_git(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .args(["--root", root.to_str().unwrap(), "--json", "git"])
        .args(args)
        .output()
        .expect("run basemind git")
}

/// `git ...` in `cwd`, returning trimmed stdout.
fn git_text(cwd: &Path, args: &[&str]) -> String {
    let output = basemind::testing::git_command()
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .output()
        .expect("git in PATH");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 git output")
        .trim()
        .to_string()
}

/// Run `basemind --root <root> scan …`, asserting it succeeds.
fn scan(root: &Path, extra: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .args(["--root", root.to_str().unwrap(), "scan", "--quiet", "--no-git-history"])
        .args(extra)
        .output()
        .expect("run basemind scan");
    assert!(
        output.status.success(),
        "basemind scan {extra:?} failed on {}: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The JSON a successful tool call printed from `view`, without the timing fields.
fn tool_answer(root: &Path, view: &str, args: &[&str]) -> Value {
    // One-shot: a daemon left by an earlier call rescans the fixture and attaches a lifecycle
    // notice to the normal clone's answer but not the bare revision view's.
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .args(["--root", root.to_str().unwrap(), "--json", "--view", view])
        .args(args)
        .output()
        .expect("run basemind");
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

/// The JSON a successful `basemind git` call printed, without the timing fields that differ per run.
fn answer(root: &Path, args: &[&str]) -> Value {
    let output = basemind_git(root, args);
    assert!(
        output.status.success(),
        "basemind git {args:?} failed on {}: {}",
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
fn history_verbs_on_a_bare_root_match_a_normal_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, bare) = fixture(tmp.path());
    let cases: [&[&str]; 6] = [
        &["log"],
        &["log", "--path", "a.rs"],
        &["recent", "--files"],
        &["blame", "a.rs"],
        &["churn"],
        &["diff", "a.rs", "--from", "HEAD~1", "--to", "HEAD"],
    ];
    for args in cases {
        let expected = answer(&normal, args);
        assert_eq!(answer(&bare, args), expected, "basemind git {args:?}");
    }
    let log = answer(&bare, &["log"]);
    assert_eq!(log["commits"].as_array().map(Vec::len), Some(2), "{log}");
}

#[test]
fn changed_scopes_on_a_bare_root_answer_like_a_normal_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, bare) = fixture(tmp.path());
    // The normal clone answers from its working tree; the bare one has no files on disk, so its
    // index is a revision view of the same commit.
    scan(&normal, &[]);
    let head = git_text(&bare, &["rev-parse", "HEAD"]);
    let view = format!("rev-{}", &head[..7]);
    scan(&bare, &["--rev", "HEAD"]);

    // `HEAD~1..HEAD` diffs two trees and `HEAD~1...HEAD` their merge base with HEAD: neither needs
    // a work tree, so a bare root answers both.
    for changed in ["HEAD~1..HEAD", "HEAD~1...HEAD"] {
        let args = ["code", "grep", "fn", "--changed", changed];
        let expected = tool_answer(&normal, "working", &args);
        assert_eq!(tool_answer(&bare, &view, &args), expected, "basemind {args:?}");
        assert_eq!(
            expected["scope_files"].as_u64(),
            Some(1),
            "only a.rs changed: {expected}"
        );
        let files: Vec<&str> = expected["hits"]
            .as_object()
            .expect("hits map")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(files, ["a.rs"], "the changed scope admits only a.rs: {expected}");
    }

    // A scope against the working tree has nothing to read in a bare repository: it says so instead
    // of resolving to an empty change.
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        // One-shot like every other call here: the file compares answers, not daemon behaviour.
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .args([
            "--root",
            bare.to_str().unwrap(),
            "--json",
            "--view",
            &view,
            "code",
            "grep",
            "fn",
            "--changed",
            "HEAD",
        ])
        .output()
        .expect("run basemind code grep");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "a working-tree change scope must not succeed on a bare root: {text}"
    );
    assert!(
        text.contains("unavailable for a bare repository"),
        "a working-tree change scope says why it is unavailable: {text}"
    );
}

#[test]
fn work_tree_verbs_on_a_bare_root_answer_unavailable_and_read_nothing_outside() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    let scratch = bare.parent().unwrap().to_path_buf();
    let listing = |dir: &Path| {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = listing(&scratch);

    for args in [&["status"][..], &["diff"][..], &["diff", "a.rs"][..]] {
        let output = basemind_git(&bare, args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !output.status.success(),
            "basemind git {args:?} must not succeed: {text}"
        );
        assert!(
            text.contains("unavailable for a bare repository"),
            "basemind git {args:?}: {text}"
        );
        // The startup log may name the clone's origin (the workspace scope key); the error must not.
        let error: String = text.lines().filter(|line| line.contains("Error")).collect();
        assert!(
            !error.contains(scratch.join("normal").to_str().unwrap()),
            "the answer names a path outside the repository: {text}"
        );
    }
    assert_eq!(
        listing(&scratch),
        before,
        "nothing is created beside the bare repository"
    );
}
