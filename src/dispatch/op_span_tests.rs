//! The `op` span a dispatched call opens: its fields, and that the blocking thread running the call
//! stays under it.

use std::sync::Arc;

use super::LocalEngine;
use super::span_recorder_tests::{self as recorder, SpanRecord};
use crate::engine::EngineError;
use crate::git_cache::GitCache;
use crate::spans::{FIELD_LANE, FIELD_OP, FIELD_WORKSPACE, OP, SCAN_LANE};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

const PROBE_LANE: &str = "dispatch_probe_lane";

fn engine(root: &std::path::Path) -> LocalEngine {
    init_isolated_cache();
    let store = Store::open(root, VIEW_WORKING).expect("open store");
    let cache = Arc::new(GitCache::open(&store.basemind_dir, 4, false).expect("git cache"));
    LocalEngine::open(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::default_for_root(root)),
        None,
        cache,
        false,
        true,
    )
}

fn op_of(name: &str, workspace: &str) -> SpanRecord {
    recorder::named(OP)
        .into_iter()
        .find(|span| span.field(FIELD_OP) == name && span.field(FIELD_WORKSPACE) == workspace)
        .unwrap_or_else(|| panic!("no `op` span `{name}` of workspace {workspace}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dispatched_call_runs_on_its_blocking_thread_under_an_op_span_of_its_name() {
    recorder::install();
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = crate::store_layout::workspace_key(dir.path());
    let local = engine(dir.path());

    let answer = local
        .cli_op("dispatch_probe", 0_u8, |_ws, _params| {
            drop(crate::spans::scan_lane(PROBE_LANE));
            Ok::<_, EngineError>(1_u32)
        })
        .await
        .expect("the probe answers");
    assert_ne!(answer.is_error, Some(true));

    let op = op_of("dispatch_probe", &workspace);
    let lane = recorder::named(SCAN_LANE)
        .into_iter()
        .find(|span| span.field(FIELD_LANE) == PROBE_LANE)
        .expect("the closure opened its lane span on the blocking thread");
    assert_eq!(lane.parent, Some(op.id), "the blocking thread stayed under the op span");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_calls_open_two_op_spans_that_are_not_nested() {
    recorder::install();
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = crate::store_layout::workspace_key(dir.path());
    let local = engine(dir.path());

    for name in ["dispatch_first", "dispatch_second"] {
        local
            .cli_op(name, 0_u8, |_ws, _params| Ok::<_, EngineError>(1_u32))
            .await
            .expect("the probe answers");
    }

    assert_eq!(op_of("dispatch_first", &workspace).parent, None);
    assert_eq!(op_of("dispatch_second", &workspace).parent, None);
}
