//! Issue #548: a bare repository answers the history operations like a normal clone of the same
//! history, and the operations that need a work tree say so instead of failing to open.

use std::fs;
use std::path::{Path, PathBuf};

use basemind::git::{GitError, Repo};

fn run(cwd: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(cwd)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A normal clone with two commits and a bare clone of it. Returns `(normal, bare)`.
fn fixture(scratch: &Path) -> (PathBuf, PathBuf) {
    let normal = scratch.canonicalize().expect("canonical scratch").join("normal");
    fs::create_dir_all(&normal).unwrap();
    run(&normal, &["init", "-q", "-b", "main"]);
    run(&normal, &["config", "commit.gpgsign", "false"]);
    fs::write(normal.join("a.rs"), "fn a() {}\n").unwrap();
    run(&normal, &["add", "."]);
    run(&normal, &["commit", "-qm", "first"]);
    fs::write(normal.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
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

fn summaries(repo: &Repo) -> Vec<String> {
    repo.log_paths(10, false)
        .expect("log")
        .into_iter()
        .map(|commit| commit.summary)
        .collect()
}

#[test]
fn a_bare_repository_opens_and_discovers() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    let opened = Repo::open_bare(&bare).expect("open_bare");
    let discovered = Repo::discover(&bare).expect("discover accepts a bare root");
    for repo in [&opened, &discovered] {
        assert!(!repo.has_work_tree());
        assert_eq!(repo.workdir(), bare.canonicalize().unwrap());
        assert!(repo.origin_is_workdir());
    }
}

#[test]
fn bare_history_matches_a_normal_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, bare) = fixture(tmp.path());
    let normal = Repo::discover(&normal).unwrap();
    let bare = Repo::open_bare(&bare).unwrap();

    assert_eq!(summaries(&bare), vec!["second", "first"]);
    assert_eq!(summaries(&bare), summaries(&normal));
    assert_eq!(bare.resolve_rev("HEAD").unwrap(), normal.resolve_rev("HEAD").unwrap());

    let path = basemind::path::RelPath::from("a.rs");
    let head = bare.resolve_rev("HEAD").unwrap();
    let blame = bare.blame_file(&head, &path, None).expect("blame");
    let expected = normal.blame_file(&head, &path, None).expect("blame");
    assert_eq!(blame.hunks.len(), expected.hunks.len());

    let first = bare.resolve_rev("HEAD~1").unwrap();
    assert_eq!(
        bare.changed_paths_between(&first, &head).unwrap(),
        normal.changed_paths_between(&first, &head).unwrap()
    );
    let diff = bare.diff_file(&first, &head, "a.rs").unwrap().expect("diff");
    assert!(!diff.hunks.is_empty());
}

#[test]
fn work_tree_operations_report_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    let repo = Repo::open_bare(&bare).unwrap();
    assert!(matches!(repo.status_porcelain(), Err(GitError::NoWorkTree { .. })));
    assert!(matches!(repo.status_per_file(), Err(GitError::NoWorkTree { .. })));
    assert!(matches!(
        repo.diff_file_worktree("HEAD", "a.rs"),
        Err(GitError::NoWorkTree { .. })
    ));
}

#[test]
fn from_gix_matches_discover() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, bare) = fixture(tmp.path());
    for root in [&normal, &bare] {
        let handle = gix::ThreadSafeRepository::open(root).expect("open");
        let wrapped = Repo::from_gix(handle);
        let discovered = Repo::discover(root).unwrap();
        assert_eq!(summaries(&wrapped), summaries(&discovered));
        assert_eq!(wrapped.has_work_tree(), discovered.has_work_tree());
    }
}

#[test]
fn open_bare_refuses_a_normal_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, _) = fixture(tmp.path());
    assert!(Repo::open_bare(&normal).is_err());
}
