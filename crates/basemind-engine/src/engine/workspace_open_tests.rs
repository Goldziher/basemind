use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::data_root::DataRoot;
use crate::engine::workspace::{BootScan, ConfigSource, Hooks, OpenOptions, Workspace, WorkspaceSource, WorkspaceSpec};
use crate::engine::{Engine, EngineError};

fn fixture_repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("fixture repository");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.path())
        .status();
    assert!(init.expect("run git").success());
    std::fs::write(repo.path().join("lib.rs"), "pub fn helper() {}\n").expect("write the fixture");
    repo
}

fn process_engine() -> Engine {
    crate::store::init_isolated_cache();
    Engine::new(crate::config::engine::EngineConfig::clone(
        &crate::config::engine::current(),
    ))
    .expect("an engine on the process configuration")
}

fn spec(root: &Path) -> WorkspaceSpec {
    WorkspaceSpec::path(root).config(ConfigSource::Explicit(Arc::new(crate::config::Config::with_defaults())))
}

#[test]
fn open_options_default_to_a_quiet_writable_host() {
    let options = OpenOptions::default();
    assert!(!options.background && !options.read_only && !options.forwards_writes && !options.lazy_cache);
    assert!(options.history_sync.is_none());
    assert_eq!((options.memory_owner)(Path::new("/repo")), "local");
}

#[test]
fn chained_setters_set_exactly_the_named_fields() {
    let options = OpenOptions::default().background(true).read_only(true).lazy_cache(true);
    assert!(options.background && options.read_only && options.lazy_cache);
    assert!(!options.forwards_writes);
}

#[test]
fn a_workspace_spec_names_its_source_and_defaults_to_the_working_view() {
    let spec = WorkspaceSpec::path("/repo");
    assert_eq!(spec.source, WorkspaceSource::Path("/repo".into()));
    assert_eq!(spec.view, crate::store::VIEW_WORKING);
    assert!(!spec.run_boot_scan);
}

#[test]
fn open_leaves_the_initial_scan_to_the_caller_unless_asked() {
    let (repo, engine) = (fixture_repo(), process_engine());
    let (workspace, owed) = Workspace::open_with_plan(&engine, spec(repo.path())).expect("open");
    assert_eq!(owed, BootScan::Initial);
    assert!(workspace.store_read().index.files.is_empty(), "nothing is indexed yet");
}

#[test]
fn open_runs_the_boot_scan_when_the_spec_asks() {
    let (repo, engine) = (fixture_repo(), process_engine());
    let (workspace, owed) = Workspace::open_with_plan(&engine, spec(repo.path()).run_boot_scan(true)).expect("open");
    assert_eq!(owed, BootScan::None);
    assert_eq!(
        workspace.store_read().index.files.len(),
        1,
        "the fixture file is indexed"
    );
}

#[test]
fn a_hook_that_captures_state_runs_on_a_history_sync_request() {
    let (repo, engine) = (fixture_repo(), process_engine());
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let hooks = Hooks::default().history_sync(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let workspace = Workspace::open(&engine, spec(repo.path()).hooks(hooks)).expect("open");
    workspace.request_history_sync();
    workspace.request_history_sync();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn an_engine_on_another_data_home_cannot_open_a_workspace() {
    crate::store::init_isolated_cache();
    let (repo, elsewhere) = (fixture_repo(), tempfile::tempdir().expect("data home"));
    let engine = Engine::unchecked_for_test(crate::config::engine::EngineConfig::new(DataRoot::new(
        elsewhere.path(),
    )));
    let refused = Workspace::open(&engine, spec(repo.path()));
    assert!(
        matches!(refused, Err(EngineError::Unavailable(_))),
        "{:?}",
        refused.err()
    );
}

#[test]
fn a_background_open_over_an_index_leaves_the_warm_to_the_caller() {
    let (repo, engine) = (fixture_repo(), process_engine());
    drop(Workspace::open(&engine, spec(repo.path()).run_boot_scan(true)).expect("index the fixture"));
    let options = OpenOptions::default().background(true);
    let workspace = Workspace::open(&engine, spec(repo.path()).options(options)).expect("reopen");
    assert!(workspace.cache_warming.load(Ordering::Relaxed), "the map is still owed");
    assert_eq!(workspace.cache.load().len(), 0, "open built no map");

    workspace.warm();

    assert!(!workspace.cache_warming.load(Ordering::Relaxed));
    assert_eq!(workspace.cache.load().len(), 1, "the warm built the map");
}

#[test]
fn a_default_open_keeps_the_history_index_its_own_writer_lock_guards() {
    let (repo, engine) = (fixture_repo(), process_engine());
    let dir = crate::git_history::shared_history_basemind_dir(repo.path());
    std::fs::create_dir_all(&dir).expect("cache directory");
    drop(crate::git_history::GitHistoryIndex::open(&dir).expect("create the history index"));

    let workspace = Workspace::open(&engine, spec(repo.path())).expect("open");

    assert!(workspace.git_history.is_some(), "the index is served, not live-walked");
}

#[test]
fn a_supplied_identity_names_the_cache_directory_and_index_status_reports_it() {
    use crate::engine::types::index::IndexStatusParams;
    use crate::workspace_id::{GroupId, WorkspaceId};

    let (repo, engine) = (fixture_repo(), process_engine());
    let spec = spec(repo.path())
        .workspace_id(WorkspaceId::new("host-ws").expect("workspace id"))
        .group_id(GroupId::new("host-group").expect("group id"));
    let workspace = Workspace::open(&engine, spec).expect("open");

    let status = workspace.index_status(IndexStatusParams {}).expect("status");
    assert_eq!(status.workspace_id, "host-ws");
    assert_eq!(status.group_id, "host-group");
    assert!(status.cache_dir.ends_with("host-ws"), "{}", status.cache_dir);
    let marker_root = std::path::PathBuf::from(status.last_root.expect("a marker names the last root"));
    assert_eq!(marker_root, repo.path().canonicalize().expect("canonical root"));
}

#[test]
fn an_unsupplied_identity_is_derived_from_the_root() {
    let (repo, engine) = (fixture_repo(), process_engine());
    let workspace = Workspace::open(&engine, spec(repo.path())).expect("open");
    assert_eq!(
        workspace.identity,
        crate::workspace_id::StoreIdentity::from_root(repo.path())
    );
}
