//! A symbol named in the working tree is looked up in the file as it is now, not in whatever the
//! index holds for it: the watcher rescans after a commit, so a call can land while the index has
//! no entry for the file yet, or one for older content.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use super::*;
use crate::engine::types::SPAN_LIMIT;
use crate::engine::types::git::{SymbolHistoryParams, SymbolHistoryResponse};
use crate::path::RelPath;

use super::super::symbol_history::run_symbol_history;

const STEADY_RS: &str = "pub fn stable() -> u32 {\n    7\n}\n\npub fn churn() -> u32 {\n    0\n}\n";

fn git_command(root: &Path, args: &[&str]) -> Command {
    let mut command = crate::testing::git_command();
    command.args(args).current_dir(root);
    command
}

fn run(mut command: Command, args: &[&str]) {
    let status = command.status().expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn git(root: &Path, args: &[&str]) {
    run(git_command(root, args), args);
}

/// [`git`] dated `seconds` after the epoch, so the walk's commit-time order is the order written.
fn git_at(root: &Path, args: &[&str], seconds: u64) {
    let date = format!("@{seconds} +0000");
    let mut command = git_command(root, args);
    command.env("GIT_AUTHOR_DATE", &date).env("GIT_COMMITTER_DATE", &date);
    run(command, args);
}

/// A repository whose first commit holds `src/steady.rs`, and a workspace over it that has
/// scanned nothing: the store has no entry for the file, as between a commit and its rescan.
fn unscanned(root: &Path, cache: &Path) -> Workspace {
    committed(root, cache, &[], &[("src/steady.rs", STEADY_RS)])
}

/// A repository with `config` set in its own config and a first commit holding `files`, and a
/// workspace over it that has scanned nothing.
fn committed(root: &Path, cache: &Path, config: &[(&str, &str)], files: &[(&str, &str)]) -> Workspace {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    for &(key, value) in config {
        git(root, &["config", key, value]);
    }
    for &(name, content) in files {
        let file = root.join(name);
        std::fs::create_dir_all(file.parent().expect("parent")).unwrap();
        std::fs::write(file, content).unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    workspace_over(root, cache)
}

/// [`unscanned`] after a scan: the index describes the first commit's `src/steady.rs`.
fn scanned(root: &Path, cache: &Path) -> Workspace {
    drop(unscanned(root, cache));
    let mut store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
    crate::scanner::scan(
        root,
        &mut store,
        &crate::config::default_for_root(root),
        crate::scanner::ScanSource::WorkingTree,
        crate::scanner::EmbedMode::Inline,
        crate::retrieval_wiring::backend(),
    )
    .expect("scan");
    assert!(
        store.lookup(RelPath::from("src/steady.rs")).is_some(),
        "the scan indexed the file"
    );
    drop(store);
    workspace_over(root, cache)
}

fn workspace_over(root: &Path, cache: &Path) -> Workspace {
    let store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
    let repo = crate::git::Repo::discover(root).expect("repo");
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        Some(Arc::new(repo)),
        Arc::new(crate::git_cache::GitCache::open(cache, 4, true).expect("git cache")),
        None,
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

fn history(ws: &Workspace, name: &str) -> Result<SymbolHistoryResponse, EngineError> {
    history_at(ws, "src/steady.rs", name, false, None, None)
}

fn history_at(
    ws: &Workspace,
    path: &str,
    name: &str,
    follow_moves: bool,
    limit: Option<u32>,
    cursor: Option<crate::engine::cursor::Cursor>,
) -> Result<SymbolHistoryResponse, EngineError> {
    run_symbol_history(
        ws,
        SymbolHistoryParams {
            path: RelPath::from(path),
            name: name.to_string(),
            kind: None,
            line: None,
            limit,
            hash_mode: None,
            follow_moves,
            max_tokens: None,
            cursor,
            encoding: Default::default(),
        },
    )
}

fn changes(response: &SymbolHistoryResponse) -> Vec<(&str, &str)> {
    response
        .history
        .iter()
        .map(|entry| (entry.change.as_str(), entry.summary.as_str()))
        .collect()
}

#[test]
fn a_mistyped_symbol_in_a_file_not_yet_indexed_lists_the_live_file_s_symbols() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let ws = unscanned(repo_dir.path(), cache_dir.path());

    let error = history(&ws, "stabel")
        .expect_err("no commit defines `stabel`")
        .to_string();
    assert!(error.contains("no symbol `stabel` in `src/steady.rs`"), "{error}");
    assert!(
        error.contains("it defines:") && error.contains("stable") && error.contains("churn"),
        "the candidates are the working tree's: {error}"
    );

    let stable = history(&ws, "stable").expect("`stable` is defined");
    assert_eq!(changes(&stable), [("introduced", "init")]);
    assert_eq!(stable.unmatched, None);
}

#[test]
fn the_working_tree_outline_is_the_file_as_it_is_now() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = unscanned(root, cache_dir.path());
    std::fs::write(
        root.join("src/steady.rs"),
        format!("{STEADY_RS}\npub fn fresh() {{}}\n"),
    )
    .unwrap();
    git(root, &["commit", "-qam", "add fresh"]);

    let fresh = history(&ws, "fresh").expect("`fresh` is defined");
    assert_eq!(changes(&fresh), [("introduced", "add fresh")]);
    let error = history(&ws, "frsh").expect_err("a typo").to_string();
    assert!(error.contains("fresh"), "{error}");
}

#[test]
fn a_structural_diff_compares_the_file_as_it_is_now() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = unscanned(root, cache_dir.path());
    std::fs::write(
        root.join("src/steady.rs"),
        format!("{STEADY_RS}\npub fn fresh() {{}}\n"),
    )
    .unwrap();

    let structural = run_diff_outline(
        &ws,
        DiffOutlineParams {
            path: RelPath::from("src/steady.rs"),
            rev: None,
        },
    )
    .expect("diff outline");
    let added: Vec<&str> = structural.added.iter().map(|symbol| symbol.name.as_str()).collect();
    assert_eq!(added, ["fresh"], "{:?}", structural.note);
    assert!(structural.removed.is_empty());
    assert_eq!(structural.common, 2);
    assert_eq!(structural.note, None);
}

/// The structural diff of `src/steady.rs` against HEAD as its added and removed names, its
/// common count and its note.
fn structural_against_head(ws: &Workspace) -> (Vec<String>, Vec<String>, usize, Option<String>) {
    let diff = run_diff_outline(
        ws,
        DiffOutlineParams {
            path: RelPath::from("src/steady.rs"),
            rev: None,
        },
    )
    .expect("diff outline");
    let names =
        |symbols: Vec<DiffSymbolView>| -> Vec<String> { symbols.into_iter().map(|symbol| symbol.name).collect() };
    (names(diff.added), names(diff.removed), diff.common, diff.note)
}

#[test]
fn a_structural_diff_of_a_crlf_checkout_under_text_auto_is_unchanged() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = committed(
        root,
        cache_dir.path(),
        &[],
        &[(".gitattributes", "* text=auto\n"), ("src/steady.rs", STEADY_RS)],
    );
    std::fs::write(root.join("src/steady.rs"), STEADY_RS.replace('\n', "\r\n")).unwrap();

    assert_eq!(structural_against_head(&ws), (Vec::new(), Vec::new(), 2, None));
}

/// The fake driver stands in for Git LFS: git stores `pointer` where the working tree holds
/// `payload`, so the working tree's names differ from the blob's until it is in its git form.
#[test]
fn a_structural_diff_of_a_clean_filtered_file_compares_its_git_form() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = committed(
        root,
        cache_dir.path(),
        &[("filter.fake.clean", "sed s/payload/pointer/")],
        &[
            (".gitattributes", "*.rs filter=fake\n"),
            ("src/steady.rs", "pub fn payload() {}\n"),
        ],
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/steady.rs")).unwrap(),
        "pub fn payload() {}\n",
        "the working tree keeps the unfiltered text"
    );

    assert_eq!(structural_against_head(&ws), (Vec::new(), Vec::new(), 1, None));
}

#[test]
fn a_file_the_working_tree_no_longer_has_still_has_a_symbol_history() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = unscanned(root, cache_dir.path());
    git(root, &["rm", "-q", "src/steady.rs"]);
    git(root, &["commit", "-qm", "drop steady"]);

    let stable = history(&ws, "stable").expect("`stable` has a history");
    assert_eq!(changes(&stable), [("removed", "drop steady"), ("introduced", "init")]);
    let never = history(&ws, "never_defined")
        .expect_err("no commit defines it")
        .to_string();
    assert!(never.contains("no symbol `never_defined`"), "{never}");
}

#[test]
fn a_working_tree_file_over_the_scan_limit_is_refused_with_the_fix() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = unscanned(root, cache_dir.path());
    let max = ws.config.scan.max_file_bytes as usize;
    std::fs::write(root.join("src/steady.rs"), format!("{STEADY_RS}{}", "/".repeat(max))).unwrap();

    let error = history(&ws, "stable").expect_err("too large to parse").to_string();
    assert!(error.contains("`scan.max_file_bytes`"), "{error}");
}

#[test]
fn an_indexed_file_is_judged_by_its_live_content() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = scanned(root, cache_dir.path());

    let error = history(&ws, "stabel").expect_err("a typo").to_string();
    assert!(error.contains("stable") && error.contains("churn"), "{error}");

    // Edited after the scan, not rescanned: the candidates are the file's now, not the index's.
    std::fs::write(root.join("src/steady.rs"), STEADY_RS.replace("churn", "churned")).unwrap();
    let error = history(&ws, "churnd").expect_err("a typo").to_string();
    assert!(error.contains("churned"), "{error}");
    let renamed = history(&ws, "churned").expect("defined in the working tree");
    assert_eq!(changes(&renamed), Vec::<(&str, &str)>::new(), "no commit has it yet");
    assert_eq!(renamed.unmatched, None, "the working tree defines it");
}

/// Newest first: `later`, the merge of an unrelated `side` branch that keeps trunk's file,
/// `modify churn`, `side` (which has no `src/steady.rs`) and `introduce`.
fn merged_history(root: &Path) {
    git(root, &["init", "-q", "-b", "trunk"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/steady.rs"), STEADY_RS).unwrap();
    git(root, &["add", "-A"]);
    git_at(root, &["commit", "-qm", "introduce"], 1_000);
    git(root, &["checkout", "-q", "--orphan", "side"]);
    git(root, &["rm", "-rqf", "."]);
    std::fs::write(root.join("other.txt"), "side\n").unwrap();
    git(root, &["add", "-A"]);
    git_at(root, &["commit", "-qm", "side"], 2_000);
    git(root, &["checkout", "-q", "trunk"]);
    std::fs::write(root.join("src/steady.rs"), STEADY_RS.replace("    0\n", "    1\n")).unwrap();
    git_at(root, &["commit", "-qam", "modify churn"], 3_000);
    git_at(
        root,
        &["merge", "-q", "--allow-unrelated-histories", "--no-edit", "side"],
        4_000,
    );
    std::fs::write(root.join("other.txt"), "later\n").unwrap();
    git_at(root, &["commit", "-qam", "later"], 5_000);
}

/// A span that runs out right after a change compares it with its commit's parent, not with the
/// commit the span left untested, which here is the merged branch's and has no file; a span that
/// runs out before any change says `span_limit` too.
#[test]
fn a_span_that_runs_out_compares_the_oldest_change_with_its_parent() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    merged_history(root);
    let ws = workspace_over(root, cache_dir.path());
    let span = |commits: usize| super::super::common::LIVE_WALK_SPAN.with(|cell| cell.set(Some(commits)));

    span(3);
    let page = history(&ws, "churn").expect("`churn` is defined");
    assert_eq!(changes(&page), [("modified", "modify churn")]);
    assert_eq!(page.truncated_reason, Some(SPAN_LIMIT.to_string()));
    assert!(page.next_cursor.is_some(), "the history goes on");

    span(1);
    let page = history(&ws, "churn").expect("`churn` is defined");
    assert_eq!(changes(&page), Vec::<(&str, &str)>::new());
    assert_eq!(page.truncated_reason, Some(SPAN_LIMIT.to_string()));
    assert!(page.next_cursor.is_some(), "the history goes on");
}

const ONLY_B: &str = "impl B {\n    pub fn new() -> u32 {\n        1\n    }\n}\n";
const A_ABOVE_B: &str = "impl A {\n    pub fn new(a: u32) -> u32 {\n        a\n    }\n}\n\nimpl B {\n    pub fn new() -> u32 {\n        1\n    }\n}\n";

/// A same-named definition added above the one followed is not that definition's change, and does
/// not move the introduction of the followed one to the commit that added its neighbour.
#[test]
fn a_same_named_definition_inserted_above_does_not_change_the_commits_listed() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    let write = |text: &str| {
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/steady.rs"), text).unwrap();
    };
    write(ONLY_B);
    git(root, &["add", "-A"]);
    git_at(root, &["commit", "-qm", "introduce"], 1_000);
    write(A_ABOVE_B);
    git_at(root, &["commit", "-qam", "add the other new"], 2_000);
    write(&A_ABOVE_B.replace("        1\n", "        2\n"));
    git_at(root, &["commit", "-qam", "change B"], 3_000);
    let ws = workspace_over(root, cache_dir.path());

    // Line 8 of the working tree is inside `B::new`, the second of the two `new`.
    let response = run_symbol_history(
        &ws,
        SymbolHistoryParams {
            path: RelPath::from("src/steady.rs"),
            name: "new".to_string(),
            kind: None,
            line: Some(8),
            limit: None,
            hash_mode: None,
            follow_moves: false,
            max_tokens: None,
            cursor: None,
            encoding: Default::default(),
        },
    )
    .expect("`B::new` has a history");

    assert_eq!(
        changes(&response),
        [("modified", "change B"), ("introduced", "introduce")]
    );
}

/// A repository whose `src/steady.rs` is edited, renamed to `src/moved.rs`, then edited again: the
/// edits are both sides of a rename whose commit itself changed only the name.
fn renamed_history(root: &Path) -> String {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "diff.renames", "true"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/steady.rs"), STEADY_RS).unwrap();
    git(root, &["add", "-A"]);
    git_at(root, &["commit", "-qm", "introduce"], 1_000);
    std::fs::write(root.join("src/steady.rs"), STEADY_RS.replace("    7\n", "    8\n")).unwrap();
    git_at(root, &["commit", "-qam", "edit before"], 2_000);
    git(root, &["mv", "src/steady.rs", "src/moved.rs"]);
    git_at(root, &["commit", "-qam", "rename steady"], 3_000);
    std::fs::write(root.join("src/moved.rs"), STEADY_RS.replace("    7\n", "    9\n")).unwrap();
    git_at(root, &["commit", "-qam", "edit after"], 4_000);
    git_output(root, &["rev-parse", "HEAD~1"])
}

/// `git <args>` in `root`, returning its trimmed stdout.
fn git_output(root: &Path, args: &[&str]) -> String {
    let output = git_command(root, args).output().expect("git in PATH");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A symbol's history follows its file across a rename: both edits and the introduction are
/// listed, and the rename itself is not an introduction or a removal.
#[test]
fn a_symbol_history_follows_its_file_across_a_rename() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let rename = renamed_history(root);
    let ws = workspace_over(root, cache_dir.path());

    let response = history_at(&ws, "src/moved.rs", "stable", false, None, None)
        .expect("`stable` has a history on both sides of the rename");
    assert_eq!(
        changes(&response),
        [
            ("modified", "edit after"),
            ("modified", "edit before"),
            ("introduced", "introduce"),
        ],
        "note: {:?}",
        response.notes
    );

    // Paging with a limit of one crosses the rename: every page continues where the last stopped,
    // and the pages list each change once.
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = history_at(&ws, "src/moved.rs", "stable", false, Some(1), cursor).expect("a page of the history");
        seen.extend(
            changes(&page)
                .into_iter()
                .map(|(change, summary)| (change.to_string(), summary.to_string())),
        );
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let expected: Vec<(&str, &str)> = vec![
        ("modified", "edit after"),
        ("modified", "edit before"),
        ("introduced", "introduce"),
    ];
    assert_eq!(
        seen,
        expected
            .into_iter()
            .map(|(change, summary)| (change.to_string(), summary.to_string()))
            .collect::<Vec<_>>()
    );

    // The rename commit names the path it came from.
    let repo = ws.repo.as_ref().expect("a repository");
    assert_eq!(
        repo.renamed_from(&rename, &RelPath::from("src/moved.rs"))
            .expect("rename detection"),
        Some(RelPath::from("src/steady.rs")),
        "the rename commit names its source"
    );
}

/// A repository where `stable` lives in `src/lib.rs`, whose body is edited, then moved to
/// `src/other.rs`, whose body is edited again.
fn moved_symbol_history(root: &Path) {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn stable() -> u32 {\n    7\n}\n\npub fn keep() -> u32 {\n    1\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("src/other.rs"), "pub fn untouched() -> u32 {\n    0\n}\n").unwrap();
    git(root, &["add", "-A"]);
    git_at(root, &["commit", "-qm", "introduce"], 1_000);
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn stable() -> u32 {\n    8\n}\n\npub fn keep() -> u32 {\n    1\n}\n",
    )
    .unwrap();
    git_at(root, &["commit", "-qam", "edit before"], 2_000);
    // Move the definition: lib.rs keeps `keep`, other.rs gains `stable`.
    std::fs::write(root.join("src/lib.rs"), "pub fn keep() -> u32 {\n    1\n}\n").unwrap();
    std::fs::write(
        root.join("src/other.rs"),
        "pub fn untouched() -> u32 {\n    0\n}\n\npub fn stable() -> u32 {\n    8\n}\n",
    )
    .unwrap();
    git_at(root, &["commit", "-qam", "move stable"], 3_000);
    std::fs::write(
        root.join("src/other.rs"),
        "pub fn untouched() -> u32 {\n    0\n}\n\npub fn stable() -> u32 {\n    9\n}\n",
    )
    .unwrap();
    git_at(root, &["commit", "-qam", "edit after"], 4_000);
}

#[test]
fn follow_moves_follows_a_definition_into_another_file() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    moved_symbol_history(root);
    let ws = workspace_over(root, cache_dir.path());

    let followed = history_at(&ws, "src/other.rs", "stable", true, None, None)
        .expect("`stable` has a history on both sides of the move");
    assert_eq!(
        changes(&followed),
        [
            ("modified", "edit after"),
            ("modified", "edit before"),
            ("introduced", "introduce"),
        ],
        "note: {:?}",
        followed.notes
    );
}

#[test]
fn without_follow_moves_the_history_ends_at_the_move_and_says_so() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    moved_symbol_history(root);
    let ws = workspace_over(root, cache_dir.path());

    let stopped =
        history_at(&ws, "src/other.rs", "stable", false, None, None).expect("`stable` has a history where it moved to");
    assert_eq!(
        changes(&stopped),
        [("modified", "edit after"), ("introduced", "move stable")],
        "off by default, the older side of the move is not walked"
    );
    let note = stopped.notes.expect("the answer says why it stops");
    assert!(
        note.contains("follow_moves") && note.contains("src/lib.rs"),
        "the note names the flag and the file the definition came from: {note}"
    );
}

/// [`moved_symbol_history`] with the file the definition left edited after the move: the edits on
/// both sides of the move must still pair as before/after, with no removal on the old file.
fn moved_symbol_history_edited_source_after(root: &Path) {
    moved_symbol_history(root);
    std::fs::write(root.join("src/lib.rs"), "pub fn keep() -> u32 {\n    2\n}\n").unwrap();
    git_at(root, &["commit", "-qam", "edit source after"], 5_000);
}

/// A moved definition's history walks only the commits before the move on the file it came from: a
/// commit that touched that file after the move is the other file's state, not a removal.
#[test]
fn a_source_edit_after_the_move_is_not_reported_on_the_file_it_came_from() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    moved_symbol_history_edited_source_after(root);
    let ws = workspace_over(root, cache_dir.path());

    let followed = history_at(&ws, "src/other.rs", "stable", true, None, None)
        .expect("`stable` has a history on both sides of the move");
    assert_eq!(
        changes(&followed),
        [
            ("modified", "edit after"),
            ("modified", "edit before"),
            ("introduced", "introduce"),
        ],
        "nothing after the move is compared against the pre-move file: note: {:?}",
        followed.notes
    );
}

/// A TypeScript definition moves from `src/lib.ts` to `src/other.ts` while an identical JavaScript
/// body disappears from `src/decoy.js` in the same commit: only the language tells them apart.
fn cross_language_move_history(root: &Path) {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let lib = "function stable() {\n    return 1;\n}\n\nfunction keep() {\n    return 0;\n}\n";
    let decoy = "function stable() {\n    return 2;\n}\n";
    std::fs::write(root.join("src/lib.ts"), lib).unwrap();
    std::fs::write(root.join("src/decoy.js"), decoy).unwrap();
    std::fs::write(root.join("src/other.ts"), "function untouched() {\n    return 0;\n}\n").unwrap();
    git(root, &["add", "-A"]);
    git_at(root, &["commit", "-qm", "introduce"], 1_000);
    std::fs::write(root.join("src/decoy.js"), decoy.replace("return 2;", "return 8;")).unwrap();
    git_at(root, &["commit", "-qam", "decoy tweak"], 2_000);
    std::fs::write(root.join("src/lib.ts"), lib.replace("return 1;", "return 8;")).unwrap();
    git_at(root, &["commit", "-qam", "edit before"], 3_000);
    std::fs::write(root.join("src/lib.ts"), "function keep() {\n    return 0;\n}\n").unwrap();
    std::fs::write(
        root.join("src/other.ts"),
        "function untouched() {\n    return 0;\n}\n\nfunction stable() {\n    return 8;\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("src/decoy.js"), "function stable() {\n    return 9;\n}\n").unwrap();
    git_at(root, &["commit", "-qam", "move stable"], 4_000);
    std::fs::write(
        root.join("src/other.ts"),
        "function untouched() {\n    return 0;\n}\n\nfunction stable() {\n    return 9;\n}\n",
    )
    .unwrap();
    git_at(root, &["commit", "-qam", "edit after"], 5_000);
}

/// An identical body in another language is not the definition that moved: the walk follows the
/// TypeScript file, not the JavaScript body that disappeared in the same commit.
#[test]
fn a_move_is_not_followed_to_an_identical_body_in_another_language() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    cross_language_move_history(root);
    let ws = workspace_over(root, cache_dir.path());

    let followed = history_at(&ws, "src/other.ts", "stable", true, None, None)
        .expect("`stable` has a history on both sides of the move");
    assert_eq!(
        changes(&followed),
        [
            ("modified", "edit after"),
            ("modified", "edit before"),
            ("introduced", "introduce"),
        ],
        "the JavaScript body is not this definition: note: {:?}",
        followed.notes
    );
}

/// A merge that already has the path from one branch did not create it by rename, even when the
/// other branch deleted a file similar enough to pair with it.
fn merge_with_a_similar_deletion(root: &Path) -> String {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn keep() -> u32 {\n    0\n}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    let body = "pub fn stable() -> u32 {\n    8\n}\n";
    git(root, &["checkout", "-q", "-b", "side"]);
    std::fs::write(root.join("src/old.rs"), body).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "side adds old"]);
    git(root, &["checkout", "-q", "-"]);
    std::fs::write(root.join("src/new.rs"), body).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "main adds new"]);
    git(root, &["merge", "--no-commit", "--no-ff", "side"]);
    git(root, &["rm", "-q", "-f", "src/old.rs"]);
    git(root, &["commit", "-qm", "merge"]);
    git_output(root, &["rev-parse", "HEAD"])
}

#[test]
fn a_merge_that_keeps_the_path_is_not_a_rename_into_it() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let merge = merge_with_a_similar_deletion(root);
    let ws = workspace_over(root, cache_dir.path());
    let repo = ws.repo.as_ref().expect("a repository");

    assert_eq!(
        repo.renamed_from(&merge, &RelPath::from("src/new.rs"))
            .expect("rename detection"),
        None,
        "the merge took `src/new.rs` from one branch; the other branch's deletion is not its source"
    );
}

/// A copy leaves its source in place, and a swap leaves both paths in place: neither is a rename
/// into the path.
#[test]
fn a_copy_or_a_swap_is_not_a_rename() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "pub fn a() -> u32 {\n    0\n}\n").unwrap();
    std::fs::write(root.join("src/b.rs"), "pub fn b() -> u32 {\n    1\n}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    std::fs::copy(root.join("src/a.rs"), root.join("src/copy.rs")).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "copy"]);
    let copy = git_output(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("src/a.rs"), "pub fn b() -> u32 {\n    1\n}\n").unwrap();
    std::fs::write(root.join("src/b.rs"), "pub fn a() -> u32 {\n    0\n}\n").unwrap();
    git(root, &["commit", "-qam", "swap"]);
    let swap = git_output(root, &["rev-parse", "HEAD"]);
    let ws = workspace_over(root, cache_dir.path());
    let repo = ws.repo.as_ref().expect("a repository");

    assert_eq!(
        repo.renamed_from(&copy, &RelPath::from("src/copy.rs"))
            .expect("copy detection"),
        None,
        "the source of a copy stays where it was"
    );
    assert_eq!(
        repo.renamed_from(&swap, &RelPath::from("src/a.rs"))
            .expect("swap detection"),
        None,
        "both paths exist in the parent, so neither was renamed"
    );
    assert_eq!(
        repo.renamed_from(&swap, &RelPath::from("src/b.rs"))
            .expect("swap detection"),
        None,
        "both paths exist in the parent, so neither was renamed"
    );
}

/// Paging with a limit of one follows the move across pages: the cursor carries the file the walk
/// followed back to, so the next page reads the pre-move file.
#[test]
fn follow_moves_pages_across_the_move_in_the_source_file() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    moved_symbol_history(root);
    let ws = workspace_over(root, cache_dir.path());

    let mut seen = Vec::new();
    let mut cursor = None;
    let mut first_cursor = None;
    loop {
        let page = history_at(&ws, "src/other.rs", "stable", true, Some(1), cursor).expect("a page");
        if first_cursor.is_none() {
            first_cursor = page.next_cursor.clone();
        }
        seen.extend(
            changes(&page)
                .into_iter()
                .map(|(change, summary)| (change.to_string(), summary.to_string())),
        );
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    let expected = [
        ("modified", "edit after"),
        ("modified", "edit before"),
        ("introduced", "introduce"),
    ];
    assert_eq!(
        seen,
        expected
            .into_iter()
            .map(|(change, summary)| (change.to_string(), summary.to_string()))
            .collect::<Vec<_>>()
    );

    let (_, _, segment) = first_cursor
        .expect("the first page continues")
        .decode_in_memory_at()
        .expect("decode");
    assert_eq!(
        segment.expect("the cursor names the file it followed").path,
        RelPath::from("src/lib.rs"),
        "the page after the first reads the pre-move file"
    );
}

/// A cursor minted before the walk carried a segment (the old in-memory shape) still decodes and
/// resumes the history.
#[test]
fn an_old_format_cursor_resumes_a_history() {
    let repo_dir = tempfile::tempdir().unwrap();
    let cache_dir = tempfile::tempdir().unwrap();
    let root = repo_dir.path();
    let ws = unscanned(root, cache_dir.path());
    for (seconds, value) in [(2_000, "8"), (3_000, "9")] {
        std::fs::write(
            root.join("src/steady.rs"),
            STEADY_RS.replace("    7\n", &format!("    {value}\n")),
        )
        .unwrap();
        git_at(root, &["commit", "-qam", &format!("value {value}")], seconds);
    }
    // The snapshot a page's cursor carries is the list the walk paged, index or live; reuse it so
    // this old-format (no-segment) cursor is held to the same list.
    let first = history_at(&ws, "src/steady.rs", "stable", false, Some(1), None).expect("a page");
    let (_, snapshot, _) = first
        .next_cursor
        .expect("the first page continues")
        .decode_in_memory_at()
        .expect("decode");
    // Offset 2 is the oldest of the three commits touching the file: the introduction.
    let cursor = crate::engine::cursor::Cursor::encode_in_memory(2, snapshot);
    let page = history_at(&ws, "src/steady.rs", "stable", false, None, Some(cursor)).expect("a page");
    assert_eq!(changes(&page), [("introduced", "init")]);
}
