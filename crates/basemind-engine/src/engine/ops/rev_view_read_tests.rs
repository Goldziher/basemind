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
    let repo = Arc::new(crate::git::Repo::discover(root).expect("repo"));
    let sha = repo.resolve_rev("HEAD").expect("head");
    let mut store = Store::open(root, &view_name_for_rev(&sha[..7])).expect("open the rev view");
    scan(
        root,
        &mut store,
        &Config::with_defaults(),
        ScanSource::Rev {
            repo: repo.clone(),
            sha: sha.clone(),
        },
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan the revision");
    match since {
        Since::Edited => std::fs::write(root.join(FILE), V2).expect("edit"),
        Since::Deleted => std::fs::remove_file(root.join(FILE)).expect("delete"),
    }
    let workspace = workspace(store, root, Some(repo));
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
        crate::scan_retrieval::Retrieval::none(),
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

/// Before the fix, `code_symbols` re-read the working tree: `alpha` came back at the edited file's
/// line 5, flagged stale, where the revision has it at line 2.
#[test]
fn code_symbols_in_a_revision_view_keep_the_revisions_line_and_are_never_stale() {
    let (_dir, ws) = rev_view(Since::Edited);
    let response = ws
        .code_symbols(serde_json::from_value(serde_json::json!({ "name": "alpha" })).expect("code_symbols arguments"))
        .expect("code_symbols");
    let rows: Vec<(u32, bool)> = response.results.iter().map(|hit| (hit.line, hit.stale)).collect();
    assert_eq!(rows, vec![(2, false)]);
    assert!(response.stale.is_empty(), "{:?}", response.stale);
}

#[test]
fn code_outline_in_a_revision_view_ignores_working_tree_edits() {
    let (_dir, ws) = rev_view(Since::Edited);
    let response = ws
        .code_outline(serde_json::from_value(serde_json::json!({ "path": FILE })).expect("code_outline arguments"))
        .expect("code_outline");
    let text = serde_json::to_string(&response).expect("serialize");
    assert!(text.contains("alpha"), "{text}");
    assert!(!text.contains("\"stale\":true"), "{text}");
}

#[test]
fn find_files_in_a_revision_view_lists_the_revisions_tree_not_the_git_index() {
    let (_dir, ws) = rev_view(Since::Edited);
    commit(&ws.root, &[("src/later.rs", b"pub fn later() {}\n")], "later");
    let response = ws
        .find_files(serde_json::from_value(serde_json::json!({})).expect("find_files arguments"))
        .expect("find_files");
    let text = serde_json::to_string(&response.files).expect("serialize");
    assert!(text.contains(FILE), "{text}");
    assert!(
        !text.contains("src/later.rs"),
        "a file of a later commit is not in the revision: {text}"
    );
}

#[test]
fn code_refs_reads_a_certified_revision_without_retaining_a_query_lease() {
    use crate::api::{Engine, EngineConfig, WorkspaceSpec};
    use crate::engine::error::EngineError;
    use crate::engine::types::refs::CodeRefsResult;

    init_isolated_cache();
    let repo = empty_repo();
    let root = repo.path();
    const CALL_PREFIX: &str = "pub fn caller() { /*é*/ ";
    commit(
        root,
        &[(
            FILE,
            format!("pub fn alpha() {{}}\n{CALL_PREFIX}alpha(); }}\n").as_bytes(),
        )],
        "indexed call",
    );
    let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
    let revision = crate::git::Repo::discover(root).unwrap().resolve_rev("HEAD").unwrap();
    let view = view_name_for_rev(&revision[..7]);
    let scan = || {
        Workspace::open(&engine, WorkspaceSpec::path(root))
            .unwrap()
            .index_revision(&revision)
            .unwrap();
    };
    scan();
    std::fs::write(root.join(FILE), "pub fn replacement() {}\n").unwrap();

    let open = || Workspace::open(&engine, WorkspaceSpec::path(root).view(&view)).unwrap();
    let query = |reader: &Workspace| reader.code_refs(serde_json::from_str(r#"{"name":"alpha"}"#).unwrap());
    let assert_call = |reader| {
        let CodeRefsResult::References(answer) = query(reader).expect("query the certified revision") else {
            panic!("expected references");
        };
        let hits: Vec<_> = answer
            .hits
            .iter()
            .map(|hit| (hit.path.as_str(), hit.line, hit.stale))
            .collect();
        assert_eq!(hits, [(Some(FILE), 2, false)]);
    };
    let reader = open();
    assert!(reader.store_read().read_index_view().is_none());
    assert!(matches!(
        crate::engine::refs::calls::index_for_refs(&reader.store_read()),
        Err(EngineError::Busy(_))
    ));
    assert_call(&reader);
    let CodeRefsResult::References(answer) = reader
        .code_refs(serde_json::from_str(r#"{"name":"alpha","encoding":"utf16"}"#).unwrap())
        .expect("encode columns from the committed bytes")
    else {
        panic!("expected references");
    };
    assert_eq!(answer.hits.len(), 1);
    assert_eq!(answer.hits[0].column as usize, CALL_PREFIX.encode_utf16().count());
    let CodeRefsResult::Callers(answer) = reader
        .code_refs(serde_json::from_value(serde_json::json!({"name": "alpha", "path": FILE})).unwrap())
        .expect("query callers using the committed definition")
    else {
        panic!("expected callers");
    };
    let hits: Vec<_> = answer
        .hits
        .iter()
        .map(|hit| (hit.path.as_str(), hit.line, hit.stale))
        .collect();
    assert_eq!(hits, [(Some(FILE), 2, false)]);
    assert!(reader.store_read().read_index_view().is_none());

    crate::scanner_source::mark_revision_in_progress(&reader.store_read().view_dir).unwrap();
    assert!(matches!(query(&reader), Err(EngineError::IndexUnavailable(_))));
    scan();
    assert!(matches!(query(&reader), Err(EngineError::IndexUnavailable(_))));
    assert_call(&open());
}

#[test]
fn code_refs_reads_a_certified_http_route_definition() {
    use crate::api::{Engine, EngineConfig, WorkspaceSpec};
    use crate::engine::types::refs::{CodeRefsResult, Resolution};

    init_isolated_cache();
    let repo = empty_repo();
    let root = repo.path();
    commit(
        root,
        &[
            (
                "server.rs",
                b"pub fn app() -> Router {\n    Router::new().route(\"/users/{id}\", get(show_user))\n}\n",
            ),
            (
                "client.rs",
                b"pub async fn call() {\n    reqwest::get(\"https://example.invalid/users/42\").await;\n}\n",
            ),
        ],
        "indexed route",
    );
    let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
    let revision = crate::git::Repo::discover(root).unwrap().resolve_rev("HEAD").unwrap();
    Workspace::open(&engine, WorkspaceSpec::path(root))
        .unwrap()
        .index_revision(&revision)
        .unwrap();
    std::fs::write(root.join("client.rs"), b"// request removed from checkout\n").unwrap();
    std::fs::write(root.join("server.rs"), b"// route removed from checkout\n").unwrap();
    let view = view_name_for_rev(&revision[..7]);
    let reader = Workspace::open(&engine, WorkspaceSpec::path(root).view(&view)).unwrap();
    assert!(reader.store_read().read_index_view().is_none());

    let CodeRefsResult::Definition(answer) = reader
        .code_refs(
            serde_json::from_str(r#"{"name":"GET /users/42","relation":"definition","path":"client.rs","line":2}"#)
                .unwrap(),
        )
        .expect("query the certified HTTP route")
    else {
        panic!("expected a route definition");
    };
    let definition = answer.definition.expect("the committed route");
    assert_eq!(definition.path.as_str(), Some("server.rs"));
    assert_eq!(definition.line, 2);
    assert_eq!(answer.resolution, Some(Resolution::PathMatch));
    assert!(answer.resolution_note.is_none());
    assert!(answer.notes.is_empty());
    assert!(reader.store_read().read_index_view().is_none());
}

#[test]
fn code_refs_reads_a_certified_definition_from_the_commit() {
    use crate::api::{Engine, EngineConfig, WorkspaceSpec};
    use crate::engine::types::refs::CodeRefsResult;

    init_isolated_cache();
    let repo = empty_repo();
    let root = repo.path();
    commit(
        root,
        &[(
            "tools.py",
            b"def run(value):\n    total = value + 1\n    return total\n",
        )],
        "indexed definition",
    );
    let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
    let revision = crate::git::Repo::discover(root).unwrap().resolve_rev("HEAD").unwrap();
    let query = |ws: &Workspace| {
        ws.code_refs(
            serde_json::from_str(r#"{"name":"total","relation":"definition","path":"tools.py","line":3}"#).unwrap(),
        )
    };
    let writer = Workspace::open(&engine, WorkspaceSpec::path(root)).unwrap();
    // The working-tree resolver writes the content-addressed facts a revision query can reuse.
    writer.rescan(None, EmbedMode::Deferred, false).unwrap();
    let CodeRefsResult::Definition(baseline) = query(&writer).expect("query the working-tree definition") else {
        panic!("expected a working-tree definition");
    };
    let target = baseline
        .definition
        .expect("the working-tree scan resolved the variable");
    assert_eq!(target.path.as_str(), Some("tools.py"));
    assert_eq!((target.name.as_str(), target.line, target.column), ("total", 2, 5));
    writer.index_revision(&revision).unwrap();
    drop(writer);
    std::fs::write(root.join("tools.py"), b"# definition removed from checkout\n").unwrap();
    let view = view_name_for_rev(&revision[..7]);
    let reader = Workspace::open(&engine, WorkspaceSpec::path(root).view(&view)).unwrap();

    let CodeRefsResult::Definition(answer) = query(&reader).expect("query the certified local definition") else {
        panic!("expected a local definition");
    };
    assert_eq!((answer.line, answer.column), (3, 12));
    let definition = answer.definition.expect("the committed variable");
    assert_eq!(definition.path.as_str(), Some("tools.py"));
    assert_eq!(definition.name, "total");
    assert_eq!((definition.line, definition.column), (2, 5));
    assert!(answer.notes.is_empty());
    assert!(reader.store_read().read_index_view().is_none());
}

fn fresh_certified_revision(contents: &str) -> (tempfile::TempDir, Workspace) {
    use crate::api::{Engine, EngineConfig, WorkspaceSpec};

    init_isolated_cache();
    let repo = empty_repo();
    let root = repo.path();
    commit(root, &[(FILE, contents.as_bytes())], "indexed revision");
    let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
    let revision = crate::git::Repo::discover(root).unwrap().resolve_rev("HEAD").unwrap();
    Workspace::open(&engine, WorkspaceSpec::path(root))
        .unwrap()
        .index_revision(&revision)
        .unwrap();

    let view = view_name_for_rev(&revision[..7]);
    let reader = Workspace::open(&engine, WorkspaceSpec::path(root).view(&view)).unwrap();
    assert!(reader.store_read().read_index_view().is_none());
    (repo, reader)
}

#[test]
#[cfg(feature = "code-search")]
fn code_search_reads_certified_keyword_and_exact_lanes() {
    use crate::engine::error::EngineError;

    let (_repo, reader) = fresh_certified_revision("pub fn alpha() -> u32 { 42 }\n");
    let search = |lane| {
        let args = serde_json::from_value(serde_json::json!({"query": "alpha", "lane": lane})).unwrap();
        reader.code_search(args, &|| false)
    };

    let keyword = search("keyword").expect("read the certified keyword index");
    assert_eq!(keyword.ranking.lanes_ran, ["keyword"]);
    assert_eq!(keyword.ranking.hits.len(), 1);
    assert_eq!(keyword.ranking.hits[0].path, FILE);
    assert_eq!(keyword.ranking.hits[0].keyword_rank, Some(1));

    let hybrid = search("hybrid").expect("read the certified exact index");
    assert_eq!(hybrid.ranking.lanes_ran, ["keyword", "exact"]);
    assert_eq!(hybrid.ranking.hits.len(), 1);
    assert_eq!(hybrid.ranking.hits[0].path, FILE);
    assert_eq!(hybrid.ranking.hits[0].exact_rank, Some(1));
    assert!(reader.store_read().read_index_view().is_none());

    crate::scanner_source::mark_revision_in_progress(&reader.store_read().view_dir).unwrap();
    assert!(matches!(search("keyword"), Err(EngineError::IndexUnavailable(_))));
    assert!(matches!(search("hybrid"), Err(EngineError::IndexUnavailable(_))));
}

#[test]
fn code_impact_reads_the_symbol_and_calls_of_a_certified_revision() {
    use crate::engine::error::EngineError;

    let (repo, reader) =
        fresh_certified_revision("pub fn beta() {}\npub fn alpha() { beta(); }\npub fn caller() { alpha(); }\n");
    std::fs::write(
        repo.path().join(FILE),
        "pub fn gamma() {}\npub fn alpha() { gamma(); }\npub fn caller() { alpha(); }\n",
    )
    .unwrap();
    let args = || serde_json::from_str(r#"{"symbol":"alpha"}"#).unwrap();
    let answer = reader.code_impact(args()).expect("read certified symbol impact");
    let definitions: Vec<_> = answer
        .definitions
        .iter()
        .map(|hit| (hit.path.as_str(), hit.line))
        .collect();
    assert_eq!(definitions, [(Some(FILE), 2)]);
    let callers: Vec<_> = answer.callers.iter().map(|hit| (hit.path.as_str(), hit.line)).collect();
    assert_eq!(callers, [(Some(FILE), 3)]);
    let callees: Vec<_> = answer.calls.iter().map(|hit| hit.name.as_str()).collect();
    assert_eq!(callees, ["beta"]);
    assert!(reader.store_read().read_index_view().is_none());

    crate::scanner_source::mark_revision_in_progress(&reader.store_read().view_dir).unwrap();
    assert!(matches!(
        reader.code_impact(args()),
        Err(EngineError::IndexUnavailable(_))
    ));
}

/// A workspace over the staged view: the git index holds `STAGED`, the working tree `V2`.
fn staged_view() -> (tempfile::TempDir, Workspace) {
    init_isolated_cache();
    let dir = empty_repo();
    let root = dir.path().to_path_buf();
    commit(&root, &[(FILE, V1.as_bytes())], "v1");
    std::fs::write(root.join(FILE), STAGED).expect("stage content");
    let added = crate::testing::git_command()
        .args(["add", FILE])
        .current_dir(&root)
        .status()
        .expect("git in PATH");
    assert!(added.success());
    std::fs::write(root.join(FILE), V2).expect("working tree content");
    let repo = Arc::new(crate::git::Repo::discover(&root).expect("repo"));
    let mut store = Store::open(&root, crate::store::VIEW_STAGED).expect("open the staged view");
    scan(
        &root,
        &mut store,
        &Config::with_defaults(),
        ScanSource::Staged(repo.clone()),
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan the staged index");
    let workspace = workspace(store, &root, Some(repo));
    (dir, workspace)
}

/// The git index's content: the marker is on line 3, as in `V1`.
const STAGED: &str = "// header\npub fn alpha() -> u32 {\n    7 // MARKER_STAGED\n}\n";

/// Before the fix, the staged view read the working tree: the symbol body held `MARKER_V2` and the
/// grep for `MARKER_STAGED` found nothing.
#[test]
fn a_symbol_of_the_staged_view_is_the_index_blob_not_the_working_tree() {
    let (_dir, ws) = staged_view();
    let Ok(CodeReadResult::Symbol(symbol)) = read(&ws, serde_json::json!({ "path": FILE, "symbol": "alpha" })) else {
        panic!("alpha did not read");
    };
    assert!(symbol.body.contains("MARKER_STAGED"), "{}", symbol.body);
    assert!(!symbol.stale);
}

#[test]
fn a_grep_of_the_staged_view_matches_the_staged_lines() {
    let (_dir, ws) = staged_view();
    assert_eq!(grep_lines(&ws, "MARKER_STAGED").0, vec![3]);
    assert_eq!(grep_lines(&ws, "MARKER_V2").0, Vec::<u32>::new());
}

#[test]
fn code_refs_in_the_staged_view_still_checks_working_tree_freshness() {
    let (_dir, ws) = staged_view();
    let result = ws.code_refs(
        serde_json::from_value(serde_json::json!({
            "name": "alpha",
            "relation": "definition",
            "path": FILE,
            "line": 2,
            "encoding": "utf16",
        }))
        .unwrap(),
    );
    assert!(matches!(
        result,
        Err(crate::engine::error::EngineError::InvalidArgument(message))
            if message.contains("changed since it was indexed")
    ));
}
