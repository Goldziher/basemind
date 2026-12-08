//! Issue #548: a bare repository answers the history operations like a normal clone of the same
//! history, and the operations that need a work tree say so instead of failing to open.

use std::fs;
use std::path::{Path, PathBuf};

use basemind::config::root_guard::{RootRefusal, workspace_root_verdict};
use basemind::git::{GitError, Repo};
use basemind::git_history::GitHistoryIndex;
use basemind::git_history::builder::{self, RebuildOutcome};
use basemind::path::RelPath;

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
    let normal = dunce::canonicalize(scratch).expect("canonical scratch").join("normal");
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

/// Build the history index of `repo` in a fresh `.basemind` under `scratch` and return it.
fn build_index(scratch: &Path, name: &str, repo: &Repo) -> GitHistoryIndex {
    let dir = scratch.join(name);
    fs::create_dir_all(&dir).unwrap();
    let index = GitHistoryIndex::open(&dir).expect("open the history index");
    let outcome = builder::sync(&index, repo, &dir).expect("sync the history index");
    assert_eq!(
        outcome,
        RebuildOutcome::FullRebuild {
            reason: "initial",
            commits: 2
        }
    );
    index
}

#[test]
fn a_bare_history_index_answers_like_a_normal_clones() {
    let tmp = tempfile::tempdir().unwrap();
    let (normal, bare) = fixture(tmp.path());
    let normal_repo = Repo::discover(&normal).unwrap();
    let bare_repo = Repo::open_bare(&bare).unwrap();
    let from_normal = build_index(tmp.path(), "index-normal", &normal_repo);
    let from_bare = build_index(tmp.path(), "index-bare", &bare_repo);

    assert_eq!(from_bare.commit_count(), from_normal.commit_count());
    assert_eq!(from_bare.last_indexed_head_hex(), from_normal.last_indexed_head_hex());
    assert_eq!(
        from_bare.recent_commits(0, 10, true),
        from_normal.recent_commits(0, 10, true)
    );
    assert_eq!(from_bare.window_commits(10), from_normal.window_commits(10));
    let path = RelPath::from("a.rs");
    let touching = from_bare.commits_touching(&path, 0, 10).unwrap();
    assert_eq!(touching, from_normal.commits_touching(&path, 0, 10).unwrap());
    assert_eq!(touching.len(), 2);

    let churn = |commits: Vec<basemind::git::CommitInfo>| {
        commits
            .iter()
            .flat_map(|commit| commit.files.iter().map(|(path, _)| path.clone()))
            .filter(|file| *file == path)
            .count()
    };
    assert_eq!(churn(from_bare.window_commits(10)), 2);
}

#[test]
fn the_root_guard_accepts_a_bare_repository_root() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, bare) = fixture(tmp.path());
    assert_eq!(workspace_root_verdict(&bare), Ok(bare.canonicalize().unwrap()));

    let plain = tmp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    if std::env::var_os(basemind::config::root_guard::ALLOW_ANY_ROOT_ENV).is_none() {
        assert_eq!(workspace_root_verdict(&plain), Err(RootRefusal::NotAProject));
    }
}
