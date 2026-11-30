//! `code_read` and `code_grep` in a revision view answer from the revision's git objects, whatever
//! the working tree holds now; in the working view they still read the working tree.

use std::sync::Arc;

use crate::config::Config;
use crate::engine::rev_source::tests::{commit, empty_repo};
use crate::engine::types::code::CodeReadResult;
use crate::engine::workspace::{OpenOptions, Workspace};
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache, view_name_for_rev};

const FILE: &str = "src/lib.rs";
/// Lines: 1 header, 2 the function, 3 the marker, 4 its end.
const V1: &str = "// header\npub fn alpha() -> u32 {\n    1 // MARKER_V1\n}\n";
/// Three lines longer, so every line and byte offset of `V1` points somewhere else.
const V2: &str = "// one\n// two\n// three\n// header\npub fn alpha() -> u32 {\n    2 // MARKER_V2\n}\n";
const ALPHA_V1: &str = "pub fn alpha() -> u32 {\n    1 // MARKER_V1\n}";

/// What became of the file in the working tree after the revision was committed and indexed.
#[derive(Clone, Copy, Debug)]
enum Since {
    Edited,
    Deleted,
}

/// A workspace over the revision view of a repository whose only commit holds `V1`, with the working
/// tree changed `since` that commit and not committed.
fn rev_view(since: Since) -> (tempfile::TempDir, Workspace) {
    init_isolated_cache();
    let dir = empty_repo();
    let root = dir.path().to_path_buf();
    let root = root.as_path();
    commit(root, &[(FILE, V1.as_bytes())], "v1");
    let repo = crate::git::Repo::discover(root).expect("repo");
    let sha = repo.resolve_rev("HEAD").expect("head");
    let mut store = Store::open(root, &view_name_for_rev(&sha[..7])).expect("open the rev view");
    scan(
        root,
        &mut store,
        &Config::with_defaults(),
        ScanSource::Rev {
            repo: &repo,
            sha: sha.clone(),
        },
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::inert(),
    )
    .expect("scan the revision");
    match since {
        Since::Edited => std::fs::write(root.join(FILE), V2).expect("edit"),
        Since::Deleted => std::fs::remove_file(root.join(FILE)).expect("delete"),
    }
    let workspace = workspace(store, root, Some(Arc::new(repo)));
    (dir, workspace)
}

/// A workspace over the working view of a one-file repository whose file holds `V2`, committed as `V1`.
fn working_view() -> (tempfile::TempDir, Workspace) {
    init_isolated_cache();
    let dir = empty_repo();
    let root = dir.path().to_path_buf();
    let root = root.as_path();
    commit(root, &[(FILE, V1.as_bytes())], "v1");
    std::fs::write(root.join(FILE), V2).expect("edit");
    let mut store = Store::open(root, VIEW_WORKING).expect("open the working view");
    scan(
        root,
        &mut store,
        &Config::with_defaults(),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::inert(),
    )
    .expect("scan the working tree");
    let repo = crate::git::Repo::discover(root).expect("repo");
    let workspace = workspace(store, root, Some(Arc::new(repo)));
    (dir, workspace)
}

fn workspace(store: Store, root: &std::path::Path, repo: Option<Arc<crate::git::Repo>>) -> Workspace {
    Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(Config::with_defaults()),
        repo,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            #[cfg(feature = "memory")]
            memory_owner: |_| "owner".to_string(),
        },
    )
}

fn read(ws: &Workspace, args: serde_json::Value) -> Result<CodeReadResult, crate::engine::error::EngineError> {
    ws.code_read(serde_json::from_value(args).expect("code_read arguments"))
}

fn grep_lines(ws: &Workspace, pattern: &str) -> (Vec<u32>, usize, Vec<String>) {
    let response = ws
        .code_grep(serde_json::from_value(serde_json::json!({ "pattern": pattern })).expect("code_grep arguments"))
        .expect("code_grep");
    let lines = response.hits.0.iter().map(|hit| hit.line).collect();
    let stale = response.stale.iter().map(ToString::to_string).collect();
    (lines, response.skipped_files, stale)
}

/// Before the fix, an edited file answered `V2`'s lines and a deleted one failed with "can no longer
/// be read".
#[test]
fn a_line_span_of_a_revision_view_is_the_revisions_not_the_working_trees() {
    let spans = [
        (1, 1, "// header"),
        (3, 3, "    1 // MARKER_V1"),
        (2, 4, "pub fn alpha() -> u32 {\n    1 // MARKER_V1\n}"),
    ];
    for since in [Since::Edited, Since::Deleted] {
        let (_dir, ws) = rev_view(since);
        for (line, end_line, expected) in spans {
            let args = serde_json::json!({ "path": FILE, "line": line, "end_line": end_line });
            let Ok(CodeReadResult::Span(span)) = read(&ws, args) else {
                panic!("{since:?}: lines {line}..{end_line} did not read");
            };
            assert_eq!(span.body, expected, "{since:?}: lines {line}..{end_line}");
            assert_eq!(span.total_lines, 4, "{since:?}: the revision's line count");
        }
    }
}

/// Before the fix, an edited file was reparsed from the working tree (so `alpha` came back from
/// `V2`, flagged stale) and a deleted one failed.
#[test]
fn a_symbol_of_a_revision_view_is_the_revisions_body_and_is_never_stale() {
    for since in [Since::Edited, Since::Deleted] {
        let (_dir, ws) = rev_view(since);
        let args = serde_json::json!({ "path": FILE, "symbol": "alpha" });
        let Ok(CodeReadResult::Symbol(symbol)) = read(&ws, args) else {
            panic!("{since:?}: alpha did not read");
        };
        assert_eq!(symbol.body, ALPHA_V1, "{since:?}");
        assert_eq!((symbol.line, symbol.end_line), (2, 4), "{since:?}");
        assert!(!symbol.stale, "{since:?}: a commit's blob is the indexed content");
    }
}

/// Before the fix, `MARKER_V1` found nothing and `MARKER_V2` found line 6 in an edited file, and a
/// deleted one was skipped as unavailable.
#[test]
fn a_grep_of_a_revision_view_matches_the_revisions_lines() {
    let patterns: [(&str, Vec<u32>); 3] = [("MARKER_V1", vec![3]), ("MARKER_V2", vec![]), ("header", vec![1])];
    for since in [Since::Edited, Since::Deleted] {
        let (_dir, ws) = rev_view(since);
        for (pattern, expected) in &patterns {
            let (lines, skipped, stale) = grep_lines(&ws, pattern);
            assert_eq!(&lines, expected, "{since:?}: {pattern}");
            assert_eq!(skipped, 0, "{since:?}: {pattern} skips no file");
            assert!(stale.is_empty(), "{since:?}: {pattern} is not stale: {stale:?}");
        }
    }
}

/// The working view keeps reading the working tree: this fails if the fix moved every view onto git.
#[test]
fn the_working_view_still_reads_the_working_tree() {
    let (_dir, ws) = working_view();
    let Ok(CodeReadResult::Span(span)) = read(&ws, serde_json::json!({ "path": FILE, "line": 6 })) else {
        panic!("line 6 did not read");
    };
    assert_eq!(span.body, "    2 // MARKER_V2");
    assert_eq!(grep_lines(&ws, "MARKER_V2").0, vec![6]);
    assert_eq!(
        grep_lines(&ws, "MARKER_V1").0,
        Vec::<u32>::new(),
        "the commit's text is not searched"
    );
}

#[test]
fn a_path_the_revision_view_does_not_index_is_refused_by_name() {
    let (_dir, ws) = rev_view(Since::Edited);
    std::fs::write(ws.root.join("src/later.rs"), "pub fn later() {}\n").expect("write");
    let error = read(&ws, serde_json::json!({ "path": "src/later.rs", "line": 1 }))
        .expect_err("not in the revision")
        .to_string();
    assert!(error.contains("`src/later.rs` is not indexed in revision "), "{error}");
}
