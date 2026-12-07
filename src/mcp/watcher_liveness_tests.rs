//! A dead or lossy watcher must not look like success.
//!
//! The engine tests drive the watch health state by hand. These start the serve watcher on a real
//! fixture repository, stop it, edit a file, and check what a reader sees: the `watch_degraded`
//! notice on the next read, cleared only by a whole-tree rescan. A second test makes the same
//! observation through the drift janitor, which finds an edit the watcher never reported.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use super::background::janitor_pass;
use super::params::{CodeOutlineParams, IndexRescanParams};
use super::{BasemindServer, Workspace};
use crate::config::ConfigV1;
use crate::engine::ops::index::RescanProgress;
use crate::git_cache::GitCache;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

/// How long a state the test waits for may take to arrive.
const SETTLE: Duration = Duration::from_secs(30);

struct Quiet;
impl RescanProgress for Quiet {}

/// Scan a one-file fixture into `root`, leaving an index the workspace opens as already built.
fn scanned_fixture(root: &std::path::Path) -> (Store, Arc<ConfigV1>, Arc<GitCache>) {
    crate::store::init_isolated_cache();
    std::fs::write(root.join("a.rs"), b"pub fn alpha_marker() {}\n").expect("a.rs");
    let config = ConfigV1::with_defaults();
    {
        let mut store = Store::open(root, VIEW_WORKING).expect("open rw");
        scan(
            root,
            &mut store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Inline,
            crate::retrieval_wiring::backend(),
        )
        .expect("scan");
    }
    let store = Store::open(root, VIEW_WORKING).expect("reopen rw");
    let git_cache = Arc::new(GitCache::open(&store.basemind_dir, 16, false).expect("git cache"));
    (store, Arc::new(config), git_cache)
}

/// The lifecycle notice a read of `a.rs` carries, by its state tag.
fn read_notice(ws: &Workspace) -> Option<String> {
    let outline = ws
        .code_outline(CodeOutlineParams {
            path: crate::path::RelPath::from("a.rs"),
            limit: None,
            cursor: None,
            max_tokens: None,
            encoding: Default::default(),
            metrics: None,
        })
        .expect("outline");
    outline.notice.map(|notice| notice.state)
}

/// Poll until a read of `a.rs` carries `want`, failing with the last state seen after [`SETTLE`].
async fn wait_for_notice(ws: &Workspace, want: Option<&str>) {
    let deadline = Instant::now() + SETTLE;
    loop {
        let seen = read_notice(ws);
        if seen.as_deref() == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "a read never carried the notice {want:?}; it carried {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn whole_tree_rescan(ws: &Workspace) {
    ws.index_rescan(IndexRescanParams::default(), &mut Quiet, Workspace::rescan_own_store)
        .expect("whole-tree rescan");
}

/// Stopping the serve watcher leaves the next read carrying `watch_degraded` even though a file
/// was edited afterwards and nothing reported it; a whole-tree rescan clears the notice.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_serve_watcher_marks_reads_until_a_whole_tree_rescan() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, config, git_cache) = scanned_fixture(dir.path());
    let server = BasemindServer::new(store, dir.path().to_path_buf(), config, None, git_cache);
    let ws = Arc::clone(&server.state.shared);

    wait_for_notice(&ws, None).await;
    assert!(
        !ws.index_status(super::params::IndexStatusParams {})
            .expect("status")
            .watch_degraded,
        "a running watcher is not degraded"
    );

    drop(server);
    wait_for_notice(&ws, Some("watch_degraded")).await;
    std::fs::write(
        dir.path().join("a.rs"),
        b"pub fn alpha_marker() {}\npub fn edited_after() {}\n",
    )
    .expect("edit");
    assert_eq!(
        read_notice(&ws).as_deref(),
        Some("watch_degraded"),
        "the edit stays unseen"
    );
    assert!(
        ws.index_status(super::params::IndexStatusParams {})
            .expect("status")
            .watch_degraded
    );

    whole_tree_rescan(&ws);
    wait_for_notice(&ws, None).await;
}

/// An edit made while no watcher runs is found by a janitor walk through the same path: the walk
/// marks the workspace degraded, and a whole-tree rescan clears it.
#[tokio::test(flavor = "multi_thread")]
async fn a_janitor_walk_finds_an_edit_no_watcher_reported() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, config, git_cache) = scanned_fixture(dir.path());
    let server = BasemindServer::new_oneshot(store, dir.path().to_path_buf(), config, None, git_cache);
    let ws = Arc::clone(&server.state.shared);
    wait_for_notice(&ws, None).await;

    std::fs::write(
        dir.path().join("a.rs"),
        b"pub fn alpha_marker() {}\npub fn edited_unseen() {}\n",
    )
    .expect("edit");
    let weak = Arc::downgrade(&ws);
    let stopping = Arc::new(AtomicBool::new(false));
    tokio::task::spawn_blocking(move || janitor_pass(&weak, &stopping, 0))
        .await
        .expect("janitor pass");

    assert_eq!(read_notice(&ws).as_deref(), Some("watch_degraded"));
    whole_tree_rescan(&ws);
    wait_for_notice(&ws, None).await;
}
