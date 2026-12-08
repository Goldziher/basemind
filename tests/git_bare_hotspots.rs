//! Issue #548: `basemind git hotspots` ranks the same rows for a workspace rooted at a bare
//! repository as for a normal clone of the same history. A normal clone reads its working tree; a
//! bare root has none, so it is scanned at a revision (`basemind scan --rev HEAD`) and queried
//! through that revision view.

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

/// The body of file `index`: one function of three lines, so every file has the same symbol count
/// and the same longest function. Only `lines` and `commits` can separate the files.
fn body(index: usize) -> String {
    format!("pub fn f{index}() -> u32 {{\n    {index}\n}}\n")
}

fn append_line(path: &Path, label: &str) {
    let mut text = fs::read_to_string(path).expect("read the file");
    text.push_str(&format!("// {label}\n"));
    fs::write(path, text).expect("write the file");
}

/// A normal clone with twelve files and seven commits: `hot.rs` in all five of the first group and
/// `warm.rs` in three, every other file in the base commit alone. Returns `(normal, bare)`.
fn fixture(scratch: &Path) -> (PathBuf, PathBuf) {
    basemind::store::init_isolated_cache();
    let normal = dunce::canonicalize(scratch).expect("canonical scratch").join("normal");
    fs::create_dir_all(&normal).unwrap();
    run(&normal, &["init", "-q", "-b", "main"]);
    run(&normal, &["config", "commit.gpgsign", "false"]);
    for index in 2..12 {
        fs::write(normal.join(format!("f{index}.rs")), body(index)).unwrap();
    }
    fs::write(normal.join("hot.rs"), body(0)).unwrap();
    fs::write(normal.join("warm.rs"), body(1)).unwrap();
    run(&normal, &["add", "."]);
    run(&normal, &["commit", "-qm", "base"]);
    for round in 0..4 {
        append_line(&normal.join("hot.rs"), &format!("hot {round}"));
        run(&normal, &["commit", "-qam", &format!("hot {round}")]);
    }
    for round in 0..2 {
        append_line(&normal.join("warm.rs"), &format!("warm {round}"));
        run(&normal, &["commit", "-qam", &format!("warm {round}")]);
    }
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

/// Run `basemind --root <root> scan …`, asserting it succeeds.
fn scan(root: &Path, extra: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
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

/// The JSON `basemind git hotspots` printed from `view`, without the timing field.
fn hotspots(root: &Path, view: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args([
            "--root",
            root.to_str().unwrap(),
            "--json",
            "--view",
            view,
            "git",
            "hotspots",
        ])
        .output()
        .expect("run basemind git hotspots");
    assert!(
        output.status.success(),
        "basemind git hotspots failed on {}: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&output.stdout)));
    if let Some(object) = value.as_object_mut() {
        object.remove("elapsed_us");
    }
    value
}

/// The rows a hotspots answer lists, in the order it lists them: path, commits, lines.
fn rows(response: &Value) -> Vec<(String, u64, u64)> {
    response["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|row| {
            (
                row["path"].as_str().expect("path").to_string(),
                row["commits"].as_u64().expect("commits"),
                row["lines"].as_u64().expect("lines"),
            )
        })
        .collect()
}

#[test]
fn hotspots_rows_of_a_bare_root_match_a_normal_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, bare) = fixture(tmp.path());
    scan(&normal, &[]);
    let head = git_text(&bare, &["rev-parse", "HEAD"]);
    let view = format!("rev-{}", &head[..7]);
    scan(&bare, &["--rev", "HEAD"]);

    let expected = hotspots(&normal, "working");
    let from_bare = hotspots(&bare, &view);

    assert_eq!(rows(&from_bare), rows(&expected), "the same rows, in the same order");
    assert_eq!(
        rows(&expected),
        vec![("hot.rs".to_string(), 5, 7), ("warm.rs".to_string(), 3, 5)],
        "hot.rs leads on commits and lines, warm.rs follows"
    );
    for field in ["commits", "files_considered", "total", "slice_percent"] {
        assert_eq!(from_bare[field], expected[field], "{field}");
    }
    for signal in [
        "commits",
        "lines",
        "authors",
        "symbols",
        "longest_function",
        "importers",
    ] {
        assert_eq!(
            from_bare["thresholds"][signal], expected["thresholds"][signal],
            "thresholds.{signal}"
        );
    }
    assert_eq!(expected["thresholds"]["commits"].as_u64(), Some(3), "{expected}");
    assert_eq!(expected["thresholds"]["lines"].as_u64(), Some(5), "{expected}");
}
