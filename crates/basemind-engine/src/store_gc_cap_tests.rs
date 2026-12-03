//! Per-workspace byte caps ([`WorkspaceCaps`]) in the budget pass: a workspace over its own cap is
//! evicted before an older workspace within its own, and without a cap the order is the age order.

use std::fs;
use std::time::Duration;

use super::tests::seed_workspace_aged;
use super::*;
use crate::store::VIEWS_DIR;

const DAY: Duration = Duration::from_secs(24 * 3600);

/// Bytes of padding in the fat workspace's view, well past [`CAP`] on any block size.
const PADDING: usize = 256 * 1024;

/// The index cap of the tests.
const CAP: u64 = 64 * 1024;

struct Machine {
    _tmp: tempfile::TempDir,
    workspaces: PathBuf,
    blobs: PathBuf,
    /// Oldest, within the cap.
    old: PathBuf,
    /// Newer than `old`, over the cap.
    fat: PathBuf,
}

/// Three workspaces: the oldest within the cap, a newer one over it, and a fresh one the pass
/// protects as the most recently used.
fn machine() -> Machine {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspaces = tmp.path().join("workspaces");
    let blobs = tmp.path().join("blobs");
    fs::create_dir_all(&blobs).expect("mk blobs");
    let old = seed_workspace_aged(&workspaces, "key-old", &"a".repeat(64), 10 * DAY);
    let fat = seed_workspace_aged(&workspaces, "key-fat", &"b".repeat(64), 5 * DAY);
    seed_workspace_aged(&workspaces, "key-mru", &"c".repeat(64), Duration::from_secs(60));
    fs::write(fat.join(VIEWS_DIR).join("working").join("pad.bin"), vec![7u8; PADDING]).expect("pad");
    Machine {
        _tmp: tmp,
        workspaces,
        blobs,
        old,
        fat,
    }
}

/// One budget pass that any single eviction satisfies.
fn evict_one(machine: &Machine, caps: WorkspaceCaps) -> EvictReport {
    let total = dir_size(&machine.workspaces).expect("size") + dir_size(&machine.blobs).expect("size");
    enforce_cache_budget_at(
        &machine.workspaces,
        &machine.blobs,
        &machine.blobs,
        crate::extract::SCHEMA_VER,
        |_| total - 1,
        &EvictionRules {
            hot_floor: Duration::ZERO,
            grace: Duration::ZERO,
            holds: &Holds::default(),
            caps,
        },
    )
    .expect("enforce")
}

#[test]
fn a_workspace_over_its_cap_goes_before_an_older_one_within_its_own() {
    let machine = machine();
    let caps = WorkspaceCaps {
        index_bytes: Some(CAP),
        vector_bytes: None,
    };

    let report = evict_one(&machine, caps);

    assert_eq!(report.evicted, 1, "{report:?}");
    assert_eq!(report.over_cap_evicted, 1, "{report:?}");
    assert!(
        !machine.fat.join(VIEWS_DIR).exists(),
        "the workspace over its cap is evicted"
    );
    assert!(
        machine.old.join(VIEWS_DIR).exists(),
        "the older workspace within its cap stays"
    );
}

#[test]
fn without_a_cap_the_oldest_workspace_goes_first() {
    let machine = machine();

    let report = evict_one(&machine, WorkspaceCaps::NONE);

    assert_eq!(report.evicted, 1, "{report:?}");
    assert_eq!(report.over_cap_evicted, 0, "{report:?}");
    assert!(!machine.old.join(VIEWS_DIR).exists(), "the oldest workspace is evicted");
    assert!(machine.fat.join(VIEWS_DIR).exists(), "the newer one stays");
}

#[test]
fn a_cap_no_workspace_exceeds_leaves_the_age_order() {
    let machine = machine();
    let caps = WorkspaceCaps {
        index_bytes: Some(u64::MAX),
        vector_bytes: Some(u64::MAX),
    };

    let report = evict_one(&machine, caps);

    assert_eq!(report.over_cap_evicted, 0, "{report:?}");
    assert!(!machine.old.join(VIEWS_DIR).exists());
    assert!(machine.fat.join(VIEWS_DIR).exists());
}
