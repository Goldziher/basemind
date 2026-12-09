//! `git_log` paging on the live walk (`by_path`, and the recent, file and symbol histories): what one
//! page costs, what it leaves behind, and the cursors it refuses.

use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::engine::cursor::Cursor;
use crate::engine::types::git::{GitLogParams, GitLogResult};
use crate::git::FILE_LISTINGS;
use crate::path::RelPath;

/// Commits after the first: the odd ones touch `dir/`, the even ones a file beside it.
const COMMITS: usize = 6;
const WINDOW: u32 = 2;

fn git(root: &Path, args: &[&str]) {
    let status = crate::testing::git_command()
        .args(args)
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A repository of `COMMITS + 1` commits, and a workspace over it whose git cache persists to
/// the returned directory. No git-history index: every page is the live walk.
fn workspace(root: &Path, cache: &Path) -> Workspace {
    crate::store::init_isolated_cache();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README"), "r\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    std::fs::create_dir_all(root.join("dir")).unwrap();
    for round in 1..=COMMITS {
        let file = if round % 2 == 1 {
            format!("dir/f{round}")
        } else {
            format!("top{round}")
        };
        std::fs::write(root.join(file), format!("{round}\n")).unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", &format!("round {round}")]);
    }
    workspace_over(root, cache)
}

/// A workspace over the repository at `root`, whose git cache persists to `cache`.
fn workspace_over(root: &Path, cache: &Path) -> Workspace {
    workspace_with_index(root, cache, None)
}

/// [`workspace_over`] with `git_history` as its git-history index.
fn workspace_with_index(
    root: &Path,
    cache: &Path,
    git_history: Option<Arc<crate::git_history::GitHistoryIndex>>,
) -> Workspace {
    let store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
    let repo = crate::git::Repo::discover(root).expect("repo");
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        Some(Arc::new(repo)),
        Arc::new(crate::git_cache::GitCache::open(cache, 4, true).expect("git cache")),
        git_history,
        crate::engine::workspace::OpenOptions {
            background: true,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
}

fn params(window: Option<u32>, limit: Option<u32>, cursor: Option<Cursor>) -> FindCommitsByPathParams {
    FindCommitsByPathParams {
        pattern: "^dir/".to_string(),
        window,
        limit,
        cursor,
        max_tokens: None,
        include_files: true,
    }
}

fn files_under(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() { files_under(&path) } else { 1 }
            })
            .sum()
    })
}

/// A page walks to its window without listing the files of the commits before it, and keeps no log
/// per page: a later page costs what the first does, and the disk cache does not grow with paging.
#[test]
fn a_later_page_lists_only_its_own_window_and_caches_nothing() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());

    let mut cursor = None;
    let mut matched = Vec::new();
    let mut pages = 0;
    loop {
        FILE_LISTINGS.with(|listed| listed.set(0));
        let page = by_path(&ws, "git_by_path", params(Some(WINDOW), None, cursor.take())).expect("page");
        pages += 1;
        let listed = FILE_LISTINGS.with(std::cell::Cell::get);
        assert!(
            listed <= WINDOW as usize + 1,
            "page {pages} listed the files of {listed} commits; its window is {WINDOW} plus one"
        );
        matched.extend(page.response.commits.iter().map(|commit| commit.summary.clone()));
        match page.response.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
        assert!(pages <= COMMITS + 1, "paging must end");
    }
    assert_eq!(pages, (COMMITS + 1).div_ceil(WINDOW as usize), "one page per window");
    assert_eq!(matched, ["round 5", "round 3", "round 1"], "every match, newest first");
    assert_eq!(files_under(cache_dir.path()), 0, "no log is written to disk per page");
}

/// A window or page of 0 would hand back the offset it was given, so a caller following
/// `next_cursor` would never stop.
#[test]
fn a_zero_window_or_page_is_refused() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());

    let window = by_path(&ws, "git_by_path", params(Some(0), None, None))
        .err()
        .expect("window 0");
    assert!(window.to_string().contains("`window` must be at least 1"), "{}", window);
    let limit = by_path(&ws, "git_by_path", params(None, Some(0), None))
        .err()
        .expect("limit 0");
    assert!(limit.to_string().contains("`limit` must be at least 1"), "{}", limit);
}

/// A cursor counts in the list it was issued on. One from the git-history index is refused by the
/// live walk, and the other way round, with the reason and the way out.
#[test]
fn a_cursor_from_the_other_walk_is_refused_with_a_restart() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());

    let first = by_path(&ws, "git_log", params(Some(WINDOW), None, None)).expect("first page");
    let issued = first.response.next_cursor.expect("history goes on");
    let (offset, snapshot) = issued.decode_in_memory().expect("in-memory cursor");
    assert_eq!(snapshot & LIVE_WALK, LIVE_WALK, "issued on the live walk");
    by_path(&ws, "git_log", params(Some(WINDOW), None, Some(issued))).expect("the live walk resumes it");

    let from_index = Cursor::encode_in_memory(offset, snapshot & !LIVE_WALK);
    let refused = by_path(&ws, "git_log", params(Some(WINDOW), None, Some(from_index)))
        .err()
        .expect("an index cursor on the live walk");
    assert!(
        refused.to_string().contains("git-history index") && refused.to_string().contains("without `cursor`"),
        "{}",
        refused
    );
}

/// A repository whose odd rounds change `tracked` in `src/lib.rs` and whose even rounds add a file
/// beside it, and a workspace over it. No git-history index: every page is the live walk.
fn history_workspace(root: &Path, cache: &Path) -> Workspace {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README"), "r\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    for round in 1..=COMMITS {
        if round % 2 == 1 {
            std::fs::write(
                root.join("src/lib.rs"),
                format!("pub fn tracked() -> u32 {{\n    {round}\n}}\n"),
            )
            .unwrap();
        } else {
            std::fs::write(root.join(format!("top{round}")), "t\n").unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", &format!("round {round}")]);
    }
    workspace_over(root, cache)
}

fn log(path: Option<&str>, symbol: Option<&str>, cursor: Option<Cursor>) -> GitLogParams {
    GitLogParams {
        path: path.map(|path| RelPath::from(path.as_bytes())),
        query: None,
        author: None,
        since: None,
        until: None,
        symbol: symbol.map(str::to_string),
        line: None,
        rev: None,
        limit: Some(LIMIT),
        cursor,
        max_tokens: None,
        encoding: Default::default(),
        files: true,
        hash_mode: None,
        follow_moves: false,
    }
}

const LIMIT: u32 = 1;

fn json_of(result: &GitLogResult) -> serde_json::Value {
    serde_json::to_value(result).expect("a git_log answer serializes")
}

/// The key a `git_log` list's entries are under, and the arguments of its page at a cursor.
type List = (&'static str, fn(Option<Cursor>) -> GitLogParams);

/// The three lists `git_log` pages one window at a time: recent commits, a file's, a symbol's.
fn lists() -> [List; 3] {
    [
        ("commits", |cursor| log(None, None, cursor)),
        ("commits", |cursor| log(Some("src/lib.rs"), None, cursor)),
        ("history", |cursor| log(Some("src/lib.rs"), Some("tracked"), cursor)),
    ]
}

/// A page walks to its window without listing the files of the commits before it, and keeps no log
/// per page: a later page costs what the first does, and the disk cache does not grow with paging.
#[test]
fn every_git_log_list_lists_only_its_own_page_and_caches_nothing() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = history_workspace(repo_dir.path(), cache_dir.path());
    let expected: [&[&str]; 3] = [
        &["round 6", "round 5", "round 4", "round 3", "round 2", "round 1", "init"],
        &["round 5", "round 3", "round 1"],
        &["round 5", "round 3", "round 1"],
    ];

    for ((key, params), expected) in lists().into_iter().zip(expected) {
        let mut cursor = None;
        let mut summaries = Vec::new();
        for page in 1.. {
            FILE_LISTINGS.with(|listed| listed.set(0));
            let body = json_of(&ws.git_log(params(cursor.take())).expect("page"));
            let listed = FILE_LISTINGS.with(std::cell::Cell::get);
            assert!(
                listed <= LIMIT as usize + 1,
                "{key} page {page} listed the files of {listed} commits: {body}"
            );
            for entry in body[key].as_array().expect("list") {
                let row = match entry.get("subject").and_then(serde_json::Value::as_str) {
                    Some(subject) => subject,
                    None => {
                        entry
                            .as_str()
                            .expect("a `<sha> <summary>` row")
                            .split_once(' ')
                            .expect("sha")
                            .1
                    }
                };
                let summary = row
                    .strip_prefix("[introduced] ")
                    .or(row.strip_prefix("[removed] "))
                    .unwrap_or(row);
                summaries.push(summary.to_string());
            }
            match body.get("next_cursor") {
                Some(next) => cursor = Some(serde_json::from_value(next.clone()).expect("cursor")),
                None => break,
            }
            assert!(page <= COMMITS + 1, "paging must end");
        }
        assert_eq!(summaries, expected, "every entry once, newest first");
    }
    assert_eq!(files_under(cache_dir.path()), 0, "no log is written to disk per page");
}

/// A cursor of the recent, file or symbol history counts in the list it was issued on. One from the
/// git-history index is refused by the live walk with the reason and the way out.
#[test]
fn a_cursor_of_any_git_log_list_from_the_other_walk_is_refused() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = history_workspace(repo_dir.path(), cache_dir.path());

    for (key, params) in lists() {
        let first = json_of(&ws.git_log(params(None)).expect("first page"));
        let issued: Cursor = serde_json::from_value(first["next_cursor"].clone()).expect("history goes on");
        let (offset, snapshot) = issued.decode_in_memory().expect("in-memory cursor");
        assert_eq!(snapshot & LIVE_WALK, LIVE_WALK, "{key}: issued on the live walk");
        ws.git_log(params(Some(issued))).expect("the live walk resumes it");

        let from_index = Cursor::encode_in_memory(offset, snapshot & !LIVE_WALK);
        let refused = ws
            .git_log(params(Some(from_index)))
            .expect_err("an index cursor on the live walk");
        assert!(
            refused.to_string().contains("git-history index") && refused.to_string().contains("without `cursor`"),
            "{key}: {}",
            refused
        );
    }
}

/// A directory's history holds the commit that moved its last file out: the move lists its source
/// as deleted, where it listed only the destination.
#[test]
fn a_directory_history_holds_the_commit_that_moved_a_file_out() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    crate::store::init_isolated_cache();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("old")).unwrap();
    std::fs::write(root.join("old/a.rs"), "pub fn moved() -> u32 {\n    42\n}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "add"]);
    git(root, &["mv", "old", "new"]);
    git(root, &["commit", "-qm", "move"]);
    let ws = workspace_over(root, cache_dir.path());

    let mut moved = params(None, None, None);
    moved.pattern = "^old/".to_string();
    let page = by_path(&ws, "git_log", moved).expect("page");
    let summaries: Vec<&str> = page
        .response
        .commits
        .iter()
        .map(|commit| commit.summary.as_str())
        .collect();
    assert_eq!(summaries, ["move", "add"], "the move out of `old/` touches it");
}

/// A page says how many commits the walk has gone through, so a caller paging a rarely touched
/// directory can tell progress from a stall. The live walk has no total.
#[test]
fn a_live_page_reports_how_far_into_the_history_it_reached() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());

    let mut cursor = None;
    let mut reached = Vec::new();
    loop {
        let page = by_path(&ws, "git_by_path", params(Some(WINDOW), None, cursor.take())).expect("page");
        assert_eq!(
            page.response.total_commits, None,
            "the live walk counts nothing it has not walked"
        );
        reached.push(page.response.commits_reached);
        match page.response.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(
        reached,
        [2, 4, 6, 7],
        "each page ends where the next begins; the last at the history's end"
    );
}

/// A page cut short by `limit` stops at the first match it left out, not at the end of its window.
#[test]
fn a_page_cut_by_its_limit_reports_the_offset_of_the_first_match_it_left_out() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());

    let page = by_path(&ws, "git_by_path", params(Some(6), Some(1), None)).expect("page");
    let summaries: Vec<&str> = page.response.commits.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(summaries, ["round 5"]);
    assert_eq!(
        page.response.commits_reached, 3,
        "round 3 is the next match, at offset 3"
    );
}

/// With the git-history index serving the page, the total is the commits HEAD reaches.
#[test]
fn an_indexed_page_reports_the_total_commit_count() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());
    drop(ws);
    let history_dir = tempfile::tempdir().unwrap();
    let index = crate::git_history::GitHistoryIndex::open(history_dir.path()).expect("open the index");
    let repo = crate::git::Repo::discover(repo_dir.path()).expect("repo");
    crate::git_history::builder::sync(&index, &repo, history_dir.path()).expect("build the index");
    let ws = workspace_with_index(repo_dir.path(), cache_dir.path(), Some(Arc::new(index)));

    let page = by_path(&ws, "git_by_path", params(Some(WINDOW), None, None)).expect("page");
    assert_eq!(page.response.total_commits, Some(COMMITS as u64 + 1));
    assert_eq!(page.response.commits_reached, 2);
}

/// A control that stops a build before its first chunk of commits.
struct StopAtOnce;

impl crate::git_history::builder::BuildControl for StopAtOnce {
    fn stop(&self) -> bool {
        true
    }
}

/// While the git-history build a scan handed to the background is pending (begun and not finished,
/// or killed), a history call answers from the live walk, with the matches it gives without the
/// index, instead of failing or serving the half-built index.
#[test]
fn a_pending_history_build_is_answered_by_the_live_walk() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = workspace(repo_dir.path(), cache_dir.path());
    let summaries = |page: &crate::engine::types::git::FindCommitsByPathResponse| -> Vec<String> {
        page.commits.iter().map(|c| c.summary.clone()).collect()
    };
    let live = by_path(&ws, "git_by_path", params(Some(COMMITS as u32 + 1), None, None)).expect("live page");
    drop(ws);
    let history_dir = tempfile::tempdir().unwrap();
    let index = crate::git_history::GitHistoryIndex::open(history_dir.path()).expect("open the index");
    let repo = crate::git::Repo::discover(repo_dir.path()).expect("repo");
    let stopped = crate::git_history::builder::sync_with(&index, &repo, history_dir.path(), &StopAtOnce);
    assert!(
        matches!(stopped, Err(crate::git_history::GitHistoryError::Cancelled)),
        "{stopped:?}"
    );
    assert!(index.build_interrupted(), "the build is pending");
    let ws = workspace_with_index(repo_dir.path(), cache_dir.path(), Some(Arc::new(index)));

    let pending = by_path(&ws, "git_by_path", params(Some(COMMITS as u32 + 1), None, None)).expect("page");
    assert_eq!(summaries(&pending.response), ["round 5", "round 3", "round 1"]);
    assert_eq!(summaries(&pending.response), summaries(&live.response));
    assert_eq!(
        pending.response.total_commits, None,
        "the live walk answered, not the index"
    );
}

#[test]
fn a_pattern_compiling_past_the_size_limit_is_an_invalid_argument() {
    let refused = compile_pattern("(?:[a-z]{1000}){100}").expect_err("over the size limit");
    assert!(matches!(refused, EngineError::InvalidArgument(_)), "{refused}");
    compile_pattern(r"fix(es)?\s+#\d+").expect("an ordinary pattern compiles");
}

/// More commits than one window inspects: the directory's are the early ones, `DIR_ROUNDS` of them,
/// then filler; the last two move one of its files out and delete another.
const FILLER: usize = 230;
const DIR_ROUNDS: usize = 5;

/// A repository whose directory `dir/` is touched sparsely, then renamed away; returns the
/// summaries `git log -- dir/` lists, newest first.
fn sparse_directory_repo(root: &Path) -> Vec<String> {
    crate::store::init_isolated_cache();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::write(root.join("README"), "r\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    for round in 1..=FILLER {
        if round <= DIR_ROUNDS {
            std::fs::write(root.join(format!("dir/f{round}")), format!("{round}\n")).unwrap();
            git(root, &["add", "-A"]);
            git(root, &["commit", "-qm", &format!("dir {round}")]);
        } else {
            git(
                root,
                &["commit", "-q", "--allow-empty", "-m", &format!("filler {round}")],
            );
        }
    }
    git(root, &["mv", "dir/f1", "moved"]);
    git(root, &["commit", "-qm", "move out"]);
    git(root, &["rm", "-q", "dir/f2"]);
    git(root, &["commit", "-qm", "delete"]);
    let listed = crate::testing::git_command()
        .args(["log", "--format=%s", "--", "dir/"])
        .current_dir(root)
        .output()
        .expect("git log");
    String::from_utf8(listed.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn indexed_workspace(root: &Path, cache: &Path) -> Workspace {
    let history_dir = tempfile::tempdir().unwrap();
    let index = crate::git_history::GitHistoryIndex::open(history_dir.path()).expect("open the index");
    let repo = crate::git::Repo::discover(root).expect("repo");
    crate::git_history::builder::sync(&index, &repo, history_dir.path()).expect("build the index");
    let ws = workspace_with_index(root, cache, Some(Arc::new(index)));
    std::mem::forget(history_dir);
    ws
}

/// A directory whose commits are sparse in a long history fills every page but the last from the
/// per-path postings, and the walk lists exactly what `git log -- dir/` does, the commits that moved
/// or deleted a file under it included.
#[test]
fn a_directory_log_with_a_fresh_index_fills_the_page_from_the_path_postings() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let expected = sparse_directory_repo(repo_dir.path());
    assert!(expected.len() >= 7, "the fixture has a sparse directory: {expected:?}");
    let ws = indexed_workspace(repo_dir.path(), cache_dir.path());

    let mut cursor = None;
    let mut pages = Vec::new();
    for _ in 0..expected.len() {
        let mut next = log(Some("dir/"), None, cursor.take());
        next.limit = Some(3);
        let body = json_of(&ws.git_log(next).expect("page"));
        let page: Vec<String> = body["commits"]
            .as_array()
            .expect("commits")
            .iter()
            .map(|c| c["subject"].as_str().expect("subject").to_string())
            .collect();
        pages.push(page);
        match body.get("next_cursor") {
            Some(c) => cursor = Some(serde_json::from_value(c.clone()).expect("cursor")),
            None => break,
        }
    }
    assert_eq!(pages[0].len(), 3, "the first page is full: {pages:?}");
    assert!(pages[..pages.len() - 1].iter().all(|page| page.len() == 3), "{pages:?}");
    assert_eq!(pages.concat(), expected);
}
