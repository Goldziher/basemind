//! Which named rescan paths survive resolution: a file deleted from a workspace stored under a
//! host-supplied identity is still indexed there, and its rescan is how it is pruned.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::config::Config;
use crate::engine::workspace::{ConfigSource, Workspace, WorkspaceSpec};
use crate::engine::{Engine, scan::resolve_rescan_paths, scan::resolve_rescan_paths_in};
use crate::workspace_id::{GroupId, StoreIdentity, WorkspaceId};

/// A fresh identity per workspace: tests run in parallel and one identity holds one store lock.
static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

fn engine() -> Engine {
    crate::store::init_isolated_cache();
    Engine::new(crate::config::engine::EngineConfig::clone(
        &crate::config::engine::current(),
    ))
    .expect("an engine on the process configuration")
}

fn fixture_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("fixture repository");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status();
    assert!(init.expect("run git").success());
    std::fs::write(repo.path().join("gone.rs"), "pub fn gone() {}\n").expect("write gone.rs");
    std::fs::write(repo.path().join("kept.rs"), "pub fn kept() {}\n").expect("write kept.rs");
    repo
}

/// A workspace stored under a host-supplied identity, as a daemon host opens one, fully scanned.
fn hosted_workspace(root: &Path) -> Workspace {
    let spec = WorkspaceSpec::path(root)
        .config(ConfigSource::Explicit(Arc::new(Config::with_defaults())))
        .workspace_id(
            WorkspaceId::new(&format!("host-ws-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))).expect("workspace id"),
        )
        .group_id(GroupId::new("host-group").expect("group id"));
    let workspace = Workspace::open(&engine(), spec).expect("open");
    workspace
        .rescan_own(crate::engine::types::index::IndexRescanParams { paths: None })
        .expect("scan the tree");
    workspace
}

fn gone(root: &Path) -> String {
    root.join("gone.rs").to_string_lossy().into_owned()
}

/// The index of a workspace under a host-supplied identity is read from that identity: the path of a
/// deleted, indexed file stays in the rescan. Read under the identity derived from the root it found
/// no index at all and dropped every deleted path.
#[test]
fn a_deleted_indexed_file_of_a_hosted_workspace_stays_in_the_rescan() {
    let repo = fixture_repo();
    let workspace = hosted_workspace(repo.path());
    assert_ne!(workspace.identity, StoreIdentity::from_root(repo.path()));
    std::fs::remove_file(repo.path().join("gone.rs")).expect("delete gone.rs");

    let named = [gone(repo.path())];
    let resolved = resolve_rescan_paths_in(&workspace.root, &workspace.identity, &named).expect("resolve");
    assert_eq!(resolved, vec![workspace.root.join("gone.rs")]);

    let by_root = resolve_rescan_paths(&workspace.root, &named).expect("resolve by root");
    assert!(by_root.is_empty(), "{by_root:?}");
}

/// The rescan that names the deleted file prunes it, though the workspace is stored under a
/// host-supplied identity.
#[test]
fn rescanning_a_deleted_file_of_a_hosted_workspace_prunes_it() {
    let repo = fixture_repo();
    let workspace = hosted_workspace(repo.path());
    assert!(workspace.store_read().lookup("gone.rs").is_some(), "indexed before");
    std::fs::remove_file(repo.path().join("gone.rs")).expect("delete gone.rs");

    let response = workspace
        .rescan_own(crate::engine::types::index::IndexRescanParams {
            paths: Some(vec![gone(repo.path()), "kept.rs".to_string()]),
        })
        .expect("rescan the named paths");

    assert_eq!(response.removed, 1, "{response:?}");
    assert!(workspace.store_read().lookup("gone.rs").is_none(), "pruned");
    assert!(workspace.store_read().lookup("kept.rs").is_some(), "the rest stays");
}

/// A path that is gone and was never indexed is still left out.
#[test]
fn a_missing_path_the_index_never_held_is_left_out() {
    let repo = fixture_repo();
    let workspace = hosted_workspace(repo.path());
    let named = [repo.path().join("never.rs").to_string_lossy().into_owned()];
    let resolved = resolve_rescan_paths_in(&workspace.root, &workspace.identity, &named).expect("resolve");
    assert!(resolved.is_empty(), "{resolved:?}");
}

/// An index that cannot be read says nothing about a path: the missing path is kept, never dropped.
#[test]
fn a_missing_path_is_kept_when_the_index_cannot_be_read() {
    let repo = fixture_repo();
    let workspace = hosted_workspace(repo.path());
    let view_dir = workspace.store_read().view_dir.clone();
    std::fs::write(view_dir.join(crate::store::INDEX_FILE), b"not a file map").expect("damage the file map");
    std::fs::remove_file(repo.path().join("gone.rs")).expect("delete gone.rs");

    let resolved =
        resolve_rescan_paths_in(&workspace.root, &workspace.identity, &[gone(repo.path())]).expect("resolve");
    assert_eq!(resolved, vec![workspace.root.join("gone.rs")]);
}

/// An unreadable index cannot confirm an absolute path outside the repository as an indexed extra
/// root, so the path is refused rather than accepted as a target.
#[test]
fn an_external_path_is_refused_when_the_index_cannot_be_read() {
    let repo = fixture_repo();
    let outside = tempfile::tempdir().expect("outside dir");
    let external = outside.path().join("extra.rs");
    std::fs::write(&external, "pub fn extra() {}\n").expect("write extra.rs");
    let workspace = hosted_workspace(repo.path());
    let view_dir = workspace.store_read().view_dir.clone();
    std::fs::write(view_dir.join(crate::store::INDEX_FILE), b"not a file map").expect("damage the file map");

    let named = [external.to_string_lossy().into_owned()];
    let error = resolve_rescan_paths_in(&workspace.root, &workspace.identity, &named).expect_err("refused");
    assert!(error.contains("outside the repository"), "{error}");
}
