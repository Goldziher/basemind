//! `git symbol-diff` and `outline_at` against real commits: which symbols a pair of revisions
//! changed, how, and that the answer reads the revisions' blobs, never the working tree.

use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::engine::types::symbol_diff::SymbolDiffParams;

fn git(root: &Path, args: &[&str]) {
    let status = crate::testing::git_command()
        .args(args)
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn commit(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", message]);
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().expect("parent")).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A workspace over the repository at `root`.
fn workspace(root: &Path, cache: &Path) -> Workspace {
    crate::store::init_isolated_cache();
    let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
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
            #[cfg(feature = "memory")]
            memory_owner: |_| "owner".to_string(),
        },
    )
}

fn init(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
}

const BEFORE: &str = "pub struct A;
pub struct B;

impl A {
    pub fn g(&self, a: i32) -> i32 {
        a
    }
}

pub fn body(a: i32) -> i32 {
    a + 1
}

pub fn old_name(a: i32) -> i32 {
    a * 2
}
";

/// `BEFORE` with a second `g` added above the first, `body` edited and `old_name` renamed.
const AFTER: &str = "pub struct A;
pub struct B;

impl B {
    pub fn g(&self) -> i32 {
        0
    }
}

impl A {
    pub fn g(&self, a: i32) -> i32 {
        a
    }
}

pub fn body(a: i32) -> i32 {
    a + 2
}

pub fn new_name(a: i32) -> i32 {
    a * 2
}
";

fn diff(ws: &Workspace, base: &str, to: &str) -> crate::engine::types::symbol_diff::SymbolDiffResponse {
    ws.symbol_diff(SymbolDiffParams {
        base: base.to_string(),
        to: Some(to.to_string()),
        path: None,
        max_tokens: None,
    })
    .expect("symbol_diff")
}

fn named(response: &crate::engine::types::symbol_diff::SymbolDiffResponse) -> Vec<(&str, &str)> {
    response
        .changes
        .iter()
        .map(|change| (change.name.as_str(), change.change))
        .collect()
}

#[test]
fn a_changed_body_an_added_overload_and_a_rename_are_listed_and_nothing_else() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    commit(repo.path(), "before");
    write(repo.path(), "src/lib.rs", AFTER);
    commit(repo.path(), "after");
    let ws = workspace(repo.path(), cache.path());

    let response = diff(&ws, "HEAD~1", "HEAD");

    assert_eq!(
        named(&response),
        [
            ("B", "added"),
            ("g", "added"),
            ("body", "body_changed"),
            ("new_name", "renamed")
        ]
    );
    let renamed = &response.changes[3];
    assert_eq!(renamed.old_name.as_deref(), Some("old_name"));
    assert_eq!(renamed.old_span.map(|span| span.start_line), Some(14));
    assert_eq!(renamed.new_span.map(|span| span.start_line), Some(20));
    assert!(response.unchanged >= 1, "the untouched symbols are counted");
}

#[test]
fn a_file_renamed_and_edited_pairs_its_symbols_across_the_rename() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    commit(repo.path(), "before");
    git(repo.path(), &["mv", "src/lib.rs", "src/core.rs"]);
    write(repo.path(), "src/core.rs", &BEFORE.replace("a + 1", "a + 3"));
    commit(repo.path(), "move and edit");
    let ws = workspace(repo.path(), cache.path());

    let response = diff(&ws, "HEAD~1", "HEAD");

    assert_eq!(named(&response), [("body", "body_changed")]);
    let change = &response.changes[0];
    assert_eq!(change.path, RelPath::from("src/core.rs"));
    assert_eq!(change.old_path, Some(RelPath::from("src/lib.rs")));
}

#[test]
fn a_comment_or_whitespace_edit_is_format_only() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    commit(repo.path(), "before");
    write(
        repo.path(),
        "src/lib.rs",
        &BEFORE.replace("    a + 1\n", "    // one more\n    a  +  1\n"),
    );
    commit(repo.path(), "format");
    let ws = workspace(repo.path(), cache.path());

    assert_eq!(named(&diff(&ws, "HEAD~1", "HEAD")), [("body", "format_only")]);
}

#[test]
fn the_answer_does_not_depend_on_the_working_tree() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    commit(repo.path(), "before");
    write(repo.path(), "src/lib.rs", AFTER);
    commit(repo.path(), "after");
    let ws = workspace(repo.path(), cache.path());
    let clean = serde_json::to_value(diff(&ws, "HEAD~1", "HEAD")).unwrap();

    write(repo.path(), "src/lib.rs", "pub fn unrelated() {}\n");
    git(repo.path(), &["checkout", "-q", "-b", "elsewhere"]);

    assert_eq!(serde_json::to_value(diff(&ws, "HEAD~1", "HEAD")).unwrap(), clean);
}

#[test]
fn a_path_narrows_the_diff_and_a_small_budget_truncates_it() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    write(repo.path(), "other/lib.rs", BEFORE);
    commit(repo.path(), "before");
    write(repo.path(), "src/lib.rs", AFTER);
    write(repo.path(), "other/lib.rs", AFTER);
    commit(repo.path(), "after");
    let ws = workspace(repo.path(), cache.path());

    let narrowed = ws
        .symbol_diff(SymbolDiffParams {
            base: "HEAD~1".to_string(),
            to: None,
            path: Some(RelPath::from("src")),
            max_tokens: None,
        })
        .expect("symbol_diff");
    assert_eq!(narrowed.files_changed, 1);
    assert!(
        narrowed
            .changes
            .iter()
            .all(|change| change.path == RelPath::from("src/lib.rs"))
    );

    let cut = ws
        .symbol_diff(SymbolDiffParams {
            base: "HEAD~1".to_string(),
            to: None,
            path: None,
            max_tokens: Some(1),
        })
        .expect("symbol_diff");
    assert!(cut.truncated);
    assert_eq!(cut.truncated_reason, Some("max_tokens"));
    assert!(
        cut.changes.is_empty(),
        "a change over the budget is dropped, the first included"
    );
}

#[test]
fn outline_at_reads_the_revision_and_reports_an_absent_path() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    commit(repo.path(), "before");
    write(repo.path(), "src/lib.rs", AFTER);
    commit(repo.path(), "after");
    let ws = workspace(repo.path(), cache.path());
    let path = RelPath::from("src/lib.rs");

    let names = |rev: &str| -> Vec<String> {
        ws.outline_at(rev, &path)
            .expect("outline_at")
            .expect("the file exists")
            .map
            .symbols
            .iter()
            .map(|symbol| symbol.name.clone())
            .collect()
    };
    assert!(names("HEAD~1").contains(&"old_name".to_string()));
    assert!(!names("HEAD~1").contains(&"new_name".to_string()));
    assert!(names("HEAD").contains(&"new_name".to_string()));
    assert!(
        ws.outline_at("HEAD", &RelPath::from("src/missing.rs"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_annotated_tag_names_its_commit_as_a_base_or_target() {
    let (repo, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    init(repo.path());
    write(repo.path(), "src/lib.rs", BEFORE);
    commit(repo.path(), "before");
    git(repo.path(), &["tag", "-a", "v1", "-m", "v1"]);
    write(repo.path(), "src/lib.rs", AFTER);
    commit(repo.path(), "after");
    git(repo.path(), &["tag", "-a", "v2", "-m", "v2"]);
    let ws = workspace(repo.path(), cache.path());

    let by_tag = diff(&ws, "v1", "v2");

    assert!(by_tag.notes.is_empty(), "{:?}", by_tag.notes);
    assert_eq!(named(&by_tag), named(&diff(&ws, "HEAD~1", "HEAD")));
    assert!(!by_tag.changes.is_empty());
}
