//! A watcher batch stopped before its resolve pass (a client rescan preempted it) leaves the paths it
//! indexed owed. The whole-tree pass that follows re-resolves those paths only, instead of running
//! the wholesale pass over a tree in which nothing else moved.

use crate::config::ConfigV1;
use crate::intel::resolve_state::{ResolveMode, WholesaleReason};
use crate::scanner::{EmbedMode, FileResult, FileStatus, ScanCancel, ScanObserver, ScanReport, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

/// Enough files that one owed path stays under the scoped pass's proportional bound.
const FILES: usize = 8;

/// The file the watcher batch touches.
const TOUCHED: &str = "f0.rs";

/// What the watcher batch saw happen to [`TOUCHED`].
#[derive(Clone, Copy, Debug)]
enum Touch {
    /// A fixture-specific source comment keeps its hash unique in the shared blob cache.
    Edited(&'static str),
    Deleted,
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("run git init");
    assert!(status.success());
    for i in 0..FILES {
        std::fs::write(
            dir.path().join(format!("f{i}.rs")),
            format!("pub fn f{i}() -> u32 {{ {i} }}\n"),
        )
        .expect("write");
    }
    dir
}

fn whole_tree(root: &std::path::Path, store: &mut Store) -> ScanReport {
    scan(
        root,
        store,
        &ConfigV1::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("a whole-tree scan")
}

/// Trips `cancel` once the batch has re-indexed or removed a file: the pass stops before its
/// resolve lane, as a watcher batch does when a client rescan preempts it.
struct StopAfterChange {
    cancel: ScanCancel,
    changed: usize,
}

impl ScanObserver for StopAfterChange {
    fn on_file(&mut self, result: FileResult) {
        if matches!(result.status, FileStatus::Updated { .. } | FileStatus::Removed) {
            self.changed += 1;
            self.cancel.cancel();
        }
    }
}

/// An indexed repository in which [`TOUCHED`] was edited or deleted and a watcher batch that saw it
/// was stopped before it resolved anything. Returns the edited file's new content hash, if any.
fn after_a_preempted_watcher_batch(touch: Touch) -> (tempfile::TempDir, Store, Option<String>) {
    init_isolated_cache();
    let dir = repo();
    let root = dir.path();
    let mut store = Store::open(root, VIEW_WORKING).expect("store");
    let first = whole_tree(root, &mut store);
    assert_eq!(
        first.resolve_mode,
        Some(ResolveMode::Wholesale(WholesaleReason::FirstScan))
    );

    match touch {
        Touch::Edited(marker) => {
            std::fs::write(
                root.join(TOUCHED),
                format!("pub fn f0() -> u32 {{ 4242 }}\n// {marker}\n"),
            )
            .expect("edit");
        }
        Touch::Deleted => std::fs::remove_file(root.join(TOUCHED)).expect("delete"),
    }
    let mut observer = StopAfterChange {
        cancel: ScanCancel::new(),
        changed: 0,
    };
    let cancel = observer.cancel.clone();
    let batch = crate::scanner::scan_paths_with_observer(
        root,
        &mut store,
        &ConfigV1::with_defaults(),
        &[root.join(TOUCHED)],
        EmbedMode::Deferred,
        &cancel,
        &mut observer,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("the watcher batch");
    assert!(batch.cancelled, "{touch:?}: the batch stopped before its resolve lane");
    assert_eq!(observer.changed, 1, "{touch:?}: the batch indexed the change");
    let db = store.index_db.as_ref().expect("an index handle");
    assert!(db.resolve_dirty(), "{touch:?}: the stopped batch owes a resolve");

    let hash = store.lookup(TOUCHED).map(|entry| entry.hash_hex.clone());
    if let Some(hash) = &hash {
        assert!(
            !store.blob_path_rref_hex(hash).exists(),
            "the stopped batch resolved nothing, so the edited content has no facts yet"
        );
    }
    (dir, store, hash)
}

#[test]
fn a_whole_tree_pass_after_a_preempted_watcher_batch_re_resolves_only_the_owed_path() {
    for touch in [Touch::Edited("owed-resolve-scoped"), Touch::Deleted] {
        let (dir, mut store, hash) = after_a_preempted_watcher_batch(touch);

        let verify = whole_tree(dir.path(), &mut store);
        assert_eq!(
            verify.resolve_mode,
            Some(ResolveMode::Incremental),
            "{touch:?}: the owed path is named, so the pass is scoped to it"
        );
        if let Some(hash) = hash {
            assert!(
                store.blob_path_rref_hex(&hash).exists(),
                "{touch:?}: the owed path was re-resolved"
            );
        }
        let db = store.index_db.as_ref().expect("an index handle");
        assert!(
            !db.resolve_dirty(),
            "{touch:?}: the scoped pass settled what the batch owed"
        );

        let again = whole_tree(dir.path(), &mut store);
        assert_eq!(
            again.resolve_mode,
            Some(ResolveMode::Skipped),
            "{touch:?}: an unchanged tree resolves nothing"
        );
    }
}

#[test]
fn a_mark_of_unknown_extent_still_runs_the_wholesale_pass() {
    let (dir, mut store, _hash) = after_a_preempted_watcher_batch(Touch::Edited("owed-resolve-wholesale"));
    store
        .index_db
        .as_ref()
        .expect("an index handle")
        .set_resolve_dirty(true)
        .expect("forget the owed paths");

    let verify = whole_tree(dir.path(), &mut store);
    assert_eq!(
        verify.resolve_mode,
        Some(ResolveMode::Wholesale(WholesaleReason::Interrupted))
    );
}
