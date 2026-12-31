//! Integration tests for the git-aware scanner sources.
//!
//! These tests spin up real git repositories on tempdirs (via the `git` CLI) and drive
//! `basemind::scanner::scan` against them with `ScanSource::Staged` and `ScanSource::Rev`.
//! Using the system `git` to set up the fixtures is intentional — basemind itself never
//! writes to a repo, so going through `git` is the most representative way to test the
//! contract from the developer's perspective.

use std::fs;
use std::path::Path;

use basemind::config::ConfigV1;
use basemind::git::Repo;
use basemind::index::view::{IndexView, Part};
use basemind::scanner::{ScanSource, scan};
use basemind::store::{Store, VIEW_STAGED, VIEW_WORKING};
use tempfile::TempDir;

fn run(repo: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn init_repo() -> (TempDir, ConfigV1) {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    run(dir.path(), &["init", "-q"]);
    run(dir.path(), &["config", "commit.gpgsign", "false"]);
    let cfg = ConfigV1::with_defaults();
    (dir, cfg)
}

#[test]
fn scan_staged_uses_index_blobs_not_working_tree() {
    let (dir, cfg) = init_repo();
    let root = dir.path();

    fs::write(root.join("a.rs"), b"pub fn clean_one() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-qm", "init"]);

    fs::write(root.join("a.rs"), b"pub fn broken( {\n").unwrap();

    let repo = std::sync::Arc::new(Repo::discover(root).expect("repo discover"));
    let mut store = Store::open(root, VIEW_STAGED).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        ScanSource::Staged(repo.clone()),
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan staged");

    assert_eq!(report.stats.updated, 1, "one file updated");
    let entry = store.lookup("a.rs").expect("a.rs indexed");
    assert_eq!(entry.language, "rust");
    let hits = basemind::query::search_symbols(&store, "clean_one", None).unwrap();
    assert_eq!(hits.len(), 1, "staged scan saw committed symbols");
}

#[test]
fn scan_rev_at_head_matches_clean_working_tree() {
    let (dir, cfg) = init_repo();
    let root = dir.path();

    fs::write(root.join("a.rs"), b"pub fn shared() {}\npub fn also() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-qm", "init"]);

    let mut wt_store = Store::open(root, VIEW_WORKING).unwrap();
    scan(
        root,
        &mut wt_store,
        &cfg,
        ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    let wt_entry = wt_store.lookup("a.rs").expect("a.rs in WT view").clone();
    drop(wt_store);

    let repo = std::sync::Arc::new(Repo::discover(root).unwrap());
    let head_sha = repo.resolve_rev("HEAD").unwrap();
    let rev_view = format!("rev-{}", &head_sha[..7]);
    let mut rev_store = Store::open(root, &rev_view).unwrap();
    scan(
        root,
        &mut rev_store,
        &cfg,
        ScanSource::Rev {
            repo: repo.clone(),
            sha: head_sha,
        },
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    let rev_entry = rev_store.lookup("a.rs").expect("a.rs in rev view").clone();

    assert_eq!(wt_entry.hash_hex, rev_entry.hash_hex);
    assert_eq!(wt_entry.size_bytes, rev_entry.size_bytes);
    assert_eq!(wt_entry.language, rev_entry.language);
}

#[test]
fn views_live_in_separate_subdirs_under_workspace_cache() {
    let (dir, cfg) = init_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"pub fn here() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-qm", "init"]);

    let repo = std::sync::Arc::new(Repo::discover(root).unwrap());

    let mut working = Store::open(root, VIEW_WORKING).unwrap();
    scan(
        root,
        &mut working,
        &cfg,
        ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    drop(working);

    let mut staged = Store::open(root, VIEW_STAGED).unwrap();
    scan(
        root,
        &mut staged,
        &cfg,
        ScanSource::Staged(repo.clone()),
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    drop(staged);

    let cache = basemind::store::workspace_cache_dir(root);
    let views_dir = cache.join("views");
    assert!(views_dir.join(VIEW_WORKING).join("index.msgpack").exists());
    assert!(views_dir.join(VIEW_STAGED).join("index.msgpack").exists());
    assert!(!cache.join("index.msgpack").exists());
    assert!(!root.join(".basemind").exists(), "no in-repo cache dir is created");
}

#[test]
fn legacy_top_level_index_is_migrated_into_working_view() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();

    let cache = basemind::store::workspace_cache_dir(root);
    fs::create_dir_all(&cache).unwrap();
    let empty = basemind::store::Index::empty();
    let bytes = rmp_serde::to_vec_named(&empty).unwrap();
    fs::write(cache.join("index.msgpack"), &bytes).unwrap();

    let store = Store::open(root, VIEW_WORKING).expect("open should migrate");
    assert_eq!(store.index.files.len(), 0);
    assert!(!cache.join("index.msgpack").exists());
    assert!(cache.join("views").join(VIEW_WORKING).join("index.msgpack").exists());
}

#[test]
fn scan_skips_submodule_paths_by_default() {
    let inner = tempfile::tempdir().expect("inner tempdir");
    run(inner.path(), &["init", "-q"]);
    run(inner.path(), &["config", "commit.gpgsign", "false"]);
    fs::write(inner.path().join("inner.rs"), b"pub fn inner_fn() {}\n").unwrap();
    run(inner.path(), &["add", "inner.rs"]);
    run(inner.path(), &["commit", "-qm", "init inner"]);

    let (parent, cfg) = init_repo();
    let root = parent.path();
    fs::write(root.join("top.rs"), b"pub fn top_fn() {}\n").unwrap();
    run(root, &["add", "top.rs"]);
    run(root, &["commit", "-qm", "init parent"]);

    let url = format!("file://{}", inner.path().display());
    let status = basemind::testing::git_command()
        .args([
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            &url,
            "vendored",
        ])
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git submodule add failed");
    run(root, &["commit", "-qm", "add submodule"]);

    let repo = Repo::discover(root).expect("discover parent");
    let subs = repo.submodule_paths();
    assert_eq!(subs, vec![basemind::path::RelPath::from("vendored")], "got {subs:?}");

    {
        let mut store = Store::open(root, VIEW_WORKING).unwrap();
        scan(
            root,
            &mut store,
            &cfg,
            ScanSource::WorkingTree,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .expect("scan default");
        assert!(store.lookup("top.rs").is_some(), "parent file should be indexed");
        assert!(
            store.lookup("vendored/inner.rs").is_none(),
            "submodule file should be skipped by default"
        );
    }

    let mut cfg2 = ConfigV1::with_defaults();
    cfg2.scan.skip_submodules = false;
    let mut store2 = Store::open(root, VIEW_STAGED).unwrap();
    scan(
        root,
        &mut store2,
        &cfg2,
        ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan opt-in");
    assert!(
        store2.lookup("vendored/inner.rs").is_some(),
        "submodule file should be indexed when skip_submodules=false"
    );
}

/// I6: blame reads the committed HEAD blob, not the working tree. A dirty working copy that
/// shifts line numbers must not corrupt blame's line attribution — blame against HEAD must
/// return the committed lines regardless of on-disk edits.
#[test]
fn blame_file_uses_committed_blob_not_dirty_working_tree() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"fn one() {}\nfn two() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-q", "-m", "initial"]);

    fs::write(root.join("a.rs"), b"// dirty\n// dirty\nfn one() {}\nfn two() {}\n").unwrap();

    let repo = Repo::discover(root).expect("discover");
    let head = repo.resolve_rev("HEAD").expect("resolve HEAD");
    let rel = basemind::path::RelPath::from("a.rs".as_bytes());
    let result = repo
        .blame_file(&head, &rel, Some((1, 2)))
        .expect("blame committed blob");
    assert!(
        !result.hunks.is_empty(),
        "blame against HEAD must resolve even with a dirty working tree"
    );
    let first = &result.hunks[0];
    assert_eq!(
        first.start_line, 1,
        "committed line 1 must blame to line 1, not a working-tree-shifted line"
    );
    assert_eq!(first.commit_sha, head, "single-commit history blames to HEAD");
}

/// Git reads `core.eol` without regard to case, and Git for Windows ships `eol = LF` in its system
/// config; blame used to fail on it with `Invalid configuration value` (GH #137). A repository-local
/// scope carries the same value here so the machine's own config is never touched.
#[test]
fn blame_accepts_an_upper_case_core_eol() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();
    run(root, &["config", "core.eol", "LF"]);
    fs::write(root.join("a.rs"), b"fn one() {}\nfn two() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-q", "-m", "initial"]);

    let repo = Repo::discover(root).expect("discover");
    let head = repo.resolve_rev("HEAD").expect("resolve HEAD");
    let rel = basemind::path::RelPath::from("a.rs".as_bytes());
    let result = repo.blame_file(&head, &rel, None).expect("blame with core.eol = LF");
    assert_eq!(result.hunks.len(), 1, "one commit blames as one hunk");
    assert_eq!(result.hunks[0].commit_sha, head);
}

/// I5: history is by exact path and stops at renames, while blame follows them. This test
/// pins that documented asymmetry so a future change to either side is caught.
#[test]
fn log_for_path_stops_at_rename_while_blame_follows() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();
    fs::write(root.join("old.rs"), b"fn keep() {}\n").unwrap();
    run(root, &["add", "old.rs"]);
    run(root, &["commit", "-q", "-m", "add old"]);
    run(root, &["mv", "old.rs", "new.rs"]);
    run(root, &["commit", "-q", "-m", "rename to new"]);

    let repo = Repo::discover(root).expect("discover");
    let log = repo.log_for_path("new.rs", 10).expect("log new.rs");
    assert_eq!(
        log.len(),
        1,
        "log_for_path is exact-path and stops at the rename (documented asymmetry)"
    );
    assert!(
        log[0].summary.contains("rename"),
        "the single visible commit is the rename itself"
    );

    let head = repo.resolve_rev("HEAD").expect("resolve HEAD");
    let rel = basemind::path::RelPath::from("new.rs".as_bytes());
    let blame = repo.blame_file(&head, &rel, Some((1, 1))).expect("blame new.rs");
    assert!(
        !blame.hunks.is_empty(),
        "blame follows the rename and resolves the kept line"
    );
}

/// `list_local_branches` enumerates every `refs/heads/*` with its exact target sha, sorted by
/// name. Fixture: one commit on the default branch, then a second branch created from it.
#[test]
fn list_local_branches_returns_names_and_shas_sorted() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"fn a() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-q", "-m", "initial"]);
    run(root, &["branch", "-m", "main"]);
    run(root, &["branch", "feature-x"]);

    let repo = Repo::discover(root).expect("discover");
    let head = repo.resolve_rev("HEAD").expect("resolve HEAD");
    let branches = repo.list_local_branches().expect("list branches");

    let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, vec!["feature-x", "main"], "sorted by name");
    for branch in &branches {
        assert_eq!(branch.head_sha, head, "both branches point at the single commit");
        assert_eq!(branch.head_sha.len(), 40, "sha is 40-hex");
    }
}

/// `list_worktrees` reports the main worktree first, then linked worktrees sorted by name,
/// with correct roots and branches. A `--detach`ed worktree reports `detached: true`.
#[test]
fn list_worktrees_reports_main_and_linked_with_branches() {
    let parent = tempfile::tempdir().expect("tempdir");
    let root = parent.path();
    run(root, &["init", "-q", "-b", "main"]);
    run(root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("a.rs"), b"fn a() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-q", "-m", "initial"]);

    // Linked worktree on its own branch, plus a detached-HEAD linked worktree. ~keep
    let attached = root.join("wt-attached");
    let detached = root.join("wt-detached");
    run(
        root,
        &["worktree", "add", "-q", "-b", "feature", attached.to_str().unwrap()],
    );
    run(root, &["worktree", "add", "-q", "--detach", detached.to_str().unwrap()]);

    let repo = Repo::discover(root).expect("discover");
    let head = repo.resolve_rev("HEAD").expect("resolve HEAD");
    let worktrees = repo.list_worktrees().expect("list worktrees");

    assert_eq!(worktrees.len(), 3, "main + 2 linked: {worktrees:?}");

    let main = &worktrees[0];
    assert_eq!(main.name, "(main)");
    assert_eq!(main.path, root.canonicalize().unwrap(), "main root is the repo workdir");
    assert_eq!(main.branch.as_deref(), Some("main"));
    assert!(!main.detached);

    let by_name: std::collections::HashMap<&str, &basemind::git::WorktreeInfo> =
        worktrees.iter().map(|w| (w.name.as_str(), w)).collect();

    let a = by_name.get("wt-attached").expect("attached worktree present");
    assert_eq!(a.path, attached.canonicalize().unwrap());
    assert_eq!(a.branch.as_deref(), Some("feature"));
    assert!(!a.detached, "branch checkout is not detached");
    assert_eq!(a.head_sha.as_deref(), Some(head.as_str()));

    let d = by_name.get("wt-detached").expect("detached worktree present");
    assert_eq!(d.path, detached.canonicalize().unwrap());
    assert!(d.detached, "--detach worktree reports detached HEAD");
    assert_eq!(d.branch, None, "detached HEAD has no branch");
    assert_eq!(d.head_sha.as_deref(), Some(head.as_str()));
}

/// Only a working-tree pass writes grep bloom rows, so the full-pass sweep (which deletes every row no
/// manifest entry names) must not run on a git source: it would erase rows it cannot know are wanted.
#[test]
fn staged_and_rev_scans_do_not_sweep_grep_bloom_rows() {
    let (dir, cfg) = init_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"pub fn clean_one() {}\n").unwrap();
    run(root, &["add", "a.rs"]);
    run(root, &["commit", "-qm", "init"]);
    let repo = std::sync::Arc::new(Repo::discover(root).unwrap());
    let head_sha = repo.resolve_rev("HEAD").unwrap();
    let rev_view = format!("rev-{}", &head_sha[..7]);

    let revision = ScanSource::Rev {
        repo: repo.clone(),
        sha: head_sha,
    };
    let scan_view = |store: &mut Store, source| {
        let report = scan(
            root,
            store,
            &cfg,
            source,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .expect("scan view");
        assert_eq!(report.stats.scanned, 1, "the pass examined the fixture file");
        assert!(!report.cancelled && !report.cap_hit, "the pass finished");
        assert!(store.lookup("a.rs").is_some(), "the fixture file is indexed");
    };
    let has_orphan = |store: &Store| {
        store
            .index_db
            .as_ref()
            .expect("index")
            .view()
            .get(Part::GrepBloom, b"orphan")
            .expect("read orphan bloom row")
            .is_some()
    };

    let mut rev = Store::open(root, &rev_view).unwrap();
    scan_view(&mut rev, revision.clone());
    drop(rev);

    // Publish a working file map that does not reference the seeded row so a sweep can remove it. ~keep
    {
        let mut working = Store::open(root, VIEW_WORKING).unwrap();
        let mut writer = working.index_db.as_ref().expect("index").writer();
        writer.upsert_grep_bloom("orphan", basemind::index::grep_bloom::build_row(b"held by no file"));
        writer.commit().expect("commit");
        working.flush().expect("publish the working file map");
        assert!(has_orphan(&working), "the orphan row is present before any test pass");
    }

    let mut staged = Store::open(root, VIEW_STAGED).unwrap();
    assert!(has_orphan(&staged), "the staged view sees the seeded row");
    scan_view(&mut staged, ScanSource::Staged(repo));
    assert!(has_orphan(&staged), "a staged scan must not sweep");
    drop(staged);

    let mut rev = Store::open(root, &rev_view).unwrap();
    scan_view(&mut rev, revision);
    assert!(has_orphan(&rev), "a rev scan must not sweep");
    drop(rev);

    let mut working = Store::open(root, VIEW_WORKING).unwrap();
    scan_view(&mut working, ScanSource::WorkingTree);
    assert!(!has_orphan(&working), "a working-tree scan sweeps the same orphan row");
}

/// A commit the history walk cannot read ends the walk with an error. Dropped, it ended the history
/// at that commit, its ancestors never visited, and every list read as whole.
#[test]
fn a_commit_missing_from_the_object_store_fails_the_history_walk() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();
    for round in 0..3 {
        fs::write(root.join("a.rs"), format!("pub fn round_{round}() {{}}\n")).unwrap();
        run(root, &["add", "a.rs"]);
        run(root, &["commit", "-qm", &format!("round {round}")]);
    }
    let middle = basemind::testing::git_command()
        .args(["rev-parse", "HEAD~1"])
        .current_dir(root)
        .output()
        .expect("git rev-parse");
    let middle = String::from_utf8(middle.stdout).unwrap().trim().to_string();
    fs::remove_file(root.join(".git/objects").join(&middle[..2]).join(&middle[2..])).expect("a loose commit");

    let repo = std::sync::Arc::new(Repo::discover(root).expect("repo discover"));
    let head = repo.resolve_rev("HEAD").expect("HEAD");
    assert!(repo.log_paths(10, false).is_err(), "the recent-commits walk");
    assert!(repo.log_for_path("a.rs", 10).is_err(), "a file's history");
    assert!(
        repo.log_window(&head, 0, 10, false).is_err(),
        "a directory's history window"
    );
    assert!(repo.all_commit_shas().is_err(), "the git-history index build");
}

/// A commit's file list names files, never the directories they sit in: the root commit's included,
/// whose list is the whole tree rather than a diff against a parent.
#[test]
fn a_root_commit_lists_its_files_and_no_directory() {
    let (dir, _cfg) = init_repo();
    let root = dir.path();
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::write(root.join("src/nested/deep.rs"), b"pub fn deep() {}\n").unwrap();
    fs::write(root.join("top.rs"), b"pub fn top() {}\n").unwrap();
    run(root, &["add", "-A"]);
    run(root, &["commit", "-qm", "init"]);

    let repo = std::sync::Arc::new(Repo::discover(root).expect("repo discover"));
    let head = repo.resolve_rev("HEAD").unwrap();
    let files: Vec<String> = repo
        .commit_files_uncached(&head)
        .expect("file list")
        .into_iter()
        .map(|(path, kind)| format!("{path} {}", kind.as_str()))
        .collect();
    assert_eq!(files, ["src/nested/deep.rs added", "top.rs added"]);
}
