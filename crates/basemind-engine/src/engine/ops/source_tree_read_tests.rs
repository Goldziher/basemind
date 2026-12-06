//! `code_read`, `code_grep` and `code_outline` answer from the tree a workspace was opened over,
//! whatever the directory at its root holds, when the workspace carries a custom source tree.

use std::sync::Arc;

use crate::config::Config;
use crate::engine::types::code::CodeReadResult;
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::source_tree::MemTreeSource;
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};

const FILE: &str = "src/lib.rs";
/// The tree's content: the marker is on line 3.
const TREE: &str = "// tree header\npub fn alpha() -> u32 {\n    1 // MARKER_TREE\n}\n";
/// What the directory at the workspace root holds instead; three lines longer, so every offset differs.
const DISK: &str = "// disk\n// disk\n// disk\n// disk\npub fn alpha() -> u32 {\n    2 // MARKER_DISK\n}\n";

fn workspace_over_tree() -> (tempfile::TempDir, Workspace) {
    init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    let tree = MemTreeSource::new([(FILE, TREE)]);
    let mut store = Store::open(&root, VIEW_WORKING).expect("open the store");
    scan(
        &root,
        &mut store,
        &Config::with_defaults(),
        ScanSource::Custom(Arc::new(MemTreeSource::new([(FILE, TREE)]))),
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan the tree");
    // The directory at the root now holds other bytes for the same path.
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    std::fs::write(root.join(FILE), DISK).expect("write the disk copy");
    let repo = None;
    let workspace = Workspace::new(
        store,
        root.clone(),
        Arc::new(Config::with_defaults()),
        repo,
        Arc::new(crate::git_cache::GitCache::open(&root, 1, false).expect("git cache")),
        None,
        OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            memory_owner: |_| "owner".to_string(),
        },
    )
    .with_source_tree(Arc::new(tree));
    (dir, workspace)
}

fn read(ws: &Workspace, args: serde_json::Value) -> CodeReadResult {
    ws.code_read(serde_json::from_value(args).expect("code_read arguments"))
        .expect("code_read")
}

#[test]
fn a_source_tree_workspace_reads_the_trees_line_span_not_the_disk() {
    let (_dir, ws) = workspace_over_tree();
    let CodeReadResult::Span(span) = read(&ws, serde_json::json!({ "path": FILE, "line": 3 })) else {
        panic!("line 3 did not read");
    };
    assert_eq!(span.body, "    1 // MARKER_TREE");
    assert_eq!(span.total_lines, 4, "the tree's line count");
}

#[test]
fn a_source_tree_workspace_reads_the_trees_symbol_body() {
    let (_dir, ws) = workspace_over_tree();
    let CodeReadResult::Symbol(symbol) = read(&ws, serde_json::json!({ "path": FILE, "symbol": "alpha" })) else {
        panic!("alpha did not read");
    };
    assert_eq!(symbol.body, "pub fn alpha() -> u32 {\n    1 // MARKER_TREE\n}");
    assert!(!symbol.stale, "the tree's bytes are the indexed content");
}

#[test]
fn a_source_tree_workspace_greps_the_trees_lines() {
    let (_dir, ws) = workspace_over_tree();
    let hits = |pattern: &str| {
        ws.code_grep(serde_json::from_value(serde_json::json!({ "pattern": pattern })).expect("code_grep arguments"))
            .expect("code_grep")
            .hits
            .0
            .iter()
            .map(|hit| hit.line)
            .collect::<Vec<_>>()
    };
    assert_eq!(hits("MARKER_TREE"), vec![3]);
    assert!(hits("MARKER_DISK").is_empty(), "the disk copy is not searched");
}

#[test]
fn a_source_tree_workspace_outlines_the_trees_line_spans() {
    let (_dir, ws) = workspace_over_tree();
    let outline = ws
        .code_outline(serde_json::from_value(serde_json::json!({ "path": FILE })).expect("code_outline arguments"))
        .expect("code_outline");
    let alpha = outline
        .symbols
        .iter()
        .find(|symbol| symbol.name == "alpha")
        .expect("alpha is outlined");
    assert_eq!((alpha.line, alpha.end_line), (2, 4), "the tree's spans");
    assert!(!outline.stale, "the tree's bytes are the indexed content");
}
