//! What a one-shot engine opens for a command.

use std::sync::Arc;

use super::LocalEngine;
use crate::git::Repo;
use crate::git_cache::GitCache;
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

fn engine(root: &std::path::Path, with_history: bool) -> LocalEngine {
    init_isolated_cache();
    let store = Store::open_for_query(root, VIEW_WORKING).expect("open store");
    let cache = Arc::new(GitCache::open(&store.basemind_dir, 4, false).expect("git cache"));
    let repo = Arc::new(Repo::discover(root).expect("a repository"));
    LocalEngine::open(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::default_for_root(root)),
        Some(repo),
        cache,
        false,
        with_history,
    )
}

fn repository_with_history_index() -> tempfile::TempDir {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("run git");
    assert!(init.success());
    let history_dir = crate::git_history::shared_history_basemind_dir(dir.path());
    std::fs::create_dir_all(&history_dir).expect("history directory");
    drop(crate::git_history::GitHistoryIndex::open(&history_dir).expect("create the history index"));
    dir
}

#[test]
fn a_command_that_reads_history_opens_the_history_index() {
    let repo = repository_with_history_index();
    assert!(engine(repo.path(), true).workspace.git_history.is_some());
}

#[test]
fn a_command_that_never_reads_history_leaves_its_keyspace_unopened() {
    let repo = repository_with_history_index();
    let local = engine(repo.path(), false);
    assert!(local.workspace.git_history.is_none());
    assert!(
        local.history_notice.is_none(),
        "no live-walk notice for an unopened index"
    );
}
