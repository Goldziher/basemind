use std::fs;

use super::*;

#[test]
fn a_cap_is_read_in_mebibytes_and_garbage_means_none() {
    assert_eq!(cap_bytes_from(Some("2")), Some(2 * MIB));
    assert_eq!(cap_bytes_from(Some(" 512 ")), Some(512 * MIB));
    assert_eq!(cap_bytes_from(Some("0")), None, "0 is no cap");
    assert_eq!(cap_bytes_from(Some("")), None);
    assert_eq!(cap_bytes_from(Some("lots")), None);
    assert_eq!(cap_bytes_from(None), None);
}

#[test]
fn a_cap_is_exceeded_only_past_a_cap_that_is_set() {
    let usage = WorkspaceUsage {
        index_bytes: 100,
        vector_bytes: 50,
    };
    let caps = |index, vector| WorkspaceCaps {
        index_bytes: index,
        vector_bytes: vector,
    };

    assert!(!WorkspaceCaps::NONE.exceeded_by(usage), "no cap, never exceeded");
    assert!(!caps(Some(100), Some(50)).exceeded_by(usage), "at the cap is within it");
    assert!(caps(Some(99), None).exceeded_by(usage), "index over");
    assert!(caps(None, Some(49)).exceeded_by(usage), "vectors over");
    assert!(!caps(None, Some(50)).exceeded_by(usage));
}

#[test]
fn usage_counts_the_views_and_the_lance_stores_apart() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path().join("key-a");
    fs::create_dir_all(workspace.join(VIEWS_DIR).join("working")).expect("mk view");
    fs::create_dir_all(workspace.join("lance")).expect("mk lance");
    fs::write(
        workspace.join(VIEWS_DIR).join("working").join("index.msgpack"),
        vec![1u8; 100_000],
    )
    .expect("index");

    let usage = workspace_usage(&workspace).expect("usage");

    assert!(usage.index_bytes >= 100_000, "{usage:?}");
    assert!(usage.vector_bytes < usage.index_bytes, "{usage:?}");
    assert!(!is_over_cap(&workspace, WorkspaceCaps::NONE));
    assert!(is_over_cap(
        &workspace,
        WorkspaceCaps {
            index_bytes: Some(1000),
            vector_bytes: None
        }
    ));
}
