use std::path::Path;
use std::process::Command;

use super::*;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git in PATH");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8").trim().to_string()
}

fn commit(dir: &Path, name: &str) -> String {
    std::fs::write(dir.join(name), name).expect("write");
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", name]);
    git(dir, &["rev-parse", "HEAD"])
}

fn repo() -> (tempfile::TempDir, Repo) {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let repo = Repo::discover(dir.path()).expect("repo");
    (dir, repo)
}

#[test]
fn head_is_zero_commits_ahead_of_itself() {
    let (dir, repo) = repo();
    let head = commit(dir.path(), "a");
    assert_eq!(repo.commits_since(&head), Some(0));
}

#[test]
fn each_commit_after_the_given_one_counts() {
    let (dir, repo) = repo();
    let first = commit(dir.path(), "a");
    commit(dir.path(), "b");
    commit(dir.path(), "c");
    assert_eq!(repo.commits_since(&first), Some(2));
}

#[test]
fn a_commit_on_a_side_branch_counts_the_commits_of_head_it_lacks() {
    let (dir, repo) = repo();
    let base = commit(dir.path(), "a");
    git(dir.path(), &["checkout", "-q", "-b", "side"]);
    let side = commit(dir.path(), "side");
    git(dir.path(), &["checkout", "-q", "main"]);
    commit(dir.path(), "b");
    commit(dir.path(), "c");
    assert_eq!(repo.commits_since(&side), Some(2));
    assert_eq!(repo.commits_since(&base), Some(2));
}

#[test]
fn a_sha_the_repository_does_not_have_is_unknown() {
    let (dir, repo) = repo();
    commit(dir.path(), "a");
    assert_eq!(repo.commits_since(&"0".repeat(40)), None);
    assert_eq!(repo.commits_since("not a rev"), None);
}

#[test]
fn an_unborn_head_is_unknown() {
    let (_dir, repo) = repo();
    assert_eq!(repo.commits_since("HEAD"), None);
}
