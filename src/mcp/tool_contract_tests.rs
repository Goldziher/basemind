//! The verb-tool contract on a one-shot server: an empty index is never an ordinary empty result,
//! and a failure names the next call to make.

use std::sync::Arc;

use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::Value;

use super::BasemindServer;
use super::params::{
    CodeGrepParams, CodeOutlineParams, CodeReadParams, CodeSymbolsParams, FindFilesToolParams, parse_args,
};
use super::tool_contract::into_tool_result;
use crate::config::ConfigV1;
use crate::git_cache::GitCache;
use crate::scanner::{EmbedMode, ScanSource, scan};
use crate::store::{Store, VIEW_WORKING};

/// A one-shot server over `root`, scanned first when `scanned` is set.
fn server(root: &std::path::Path, scanned: bool) -> BasemindServer {
    server_with(root, scanned, ConfigV1::with_defaults())
}

fn server_with(root: &std::path::Path, scanned: bool, config: ConfigV1) -> BasemindServer {
    server_over(root, scanned, config, |root| {
        Store::open_read_only(root, VIEW_WORKING).expect("open ro")
    })
}

/// A one-shot server over `root` scanned first, its store opened as a CLI command opens it, with
/// the index the keyword lane reads.
#[cfg(feature = "code-search")]
fn query_server(root: &std::path::Path, config: ConfigV1) -> BasemindServer {
    server_over(root, true, config, |root| {
        Store::open_for_query(root, VIEW_WORKING).expect("open for query")
    })
}

fn server_over(
    root: &std::path::Path,
    scanned: bool,
    config: ConfigV1,
    open: impl FnOnce(&std::path::Path) -> Store,
) -> BasemindServer {
    crate::store::init_isolated_cache();
    // The document tier's LanceDB writes `block_on` internally, which panics inside the test's
    // tokio runtime; scan on a plain thread.
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut store = Store::open(root, VIEW_WORKING).expect("open rw");
            if scanned {
                scan(
                    root,
                    &mut store,
                    &config,
                    ScanSource::WorkingTree,
                    EmbedMode::Inline,
                    crate::retrieval_wiring::backend(),
                )
                .expect("scan");
            } else {
                store.flush().expect("persist the empty file map");
            }
        })
        .join()
        .expect("scan thread");
    });
    let store = open(root);
    let git_cache = Arc::new(GitCache::open(&store.basemind_dir, 16, false).expect("git cache"));
    BasemindServer::new_oneshot(store, root.to_path_buf(), Arc::new(config), None, git_cache)
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .find_map(|content| match content {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn json_of(result: &CallToolResult) -> Value {
    assert_ne!(
        result.is_error,
        Some(true),
        "unexpected tool error: {}",
        text_of(result)
    );
    crate::wire::decode(&text_of(result)).expect("tool payload reads back")
}

fn symbols(name: &str) -> CodeSymbolsParams {
    parse_args(serde_json::json!({ "name": name })).expect("valid arguments")
}

fn outline(path: &str) -> CodeOutlineParams {
    parse_args(serde_json::json!({ "path": path })).expect("valid arguments")
}

#[tokio::test]
async fn an_empty_index_attaches_a_notice_to_every_list() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    let server = server(tmp.path(), false);

    let found = json_of(&server.code_symbols_call(symbols("alpha")).await.expect("code_symbols"));
    assert_eq!(found["results"], serde_json::json!([]), "{found}");
    assert_eq!(found["notice"]["state"], "empty_index", "{found}");
    assert!(
        found["notice"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("index_rescan")),
        "the notice must name the fix: {found}"
    );

    let grep: CodeGrepParams = parse_args(serde_json::json!({ "pattern": "alpha" })).expect("valid arguments");
    let grepped = json_of(&server.code_grep_call(grep).await.expect("code_grep"));
    assert_eq!(grepped["notice"]["state"], "empty_index", "{grepped}");

    let files: FindFilesToolParams = parse_args(serde_json::json!({})).expect("valid arguments");
    let listed = json_of(&server.find_files_call(files).await.expect("find_files"));
    assert_eq!(listed["notice"]["state"], "empty_index", "{listed}");
}

#[tokio::test]
async fn a_path_tool_on_an_empty_index_is_an_error_naming_the_rescan() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    let server = server(tmp.path(), false);

    let result = into_tool_result(server.code_outline_call(outline("a.rs")).await);
    assert_eq!(result.is_error, Some(true));
    let text = text_of(&result);
    assert!(text.contains("the index is empty"), "{text}");
    assert!(text.contains("index_rescan"), "{text}");
}

#[tokio::test]
async fn a_populated_index_carries_no_empty_index_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    let server = server(tmp.path(), true);

    let found = json_of(&server.code_symbols_call(symbols("alpha")).await.expect("code_symbols"));
    assert_eq!(
        found["results"],
        serde_json::json!(["a.rs:1: pub fn alpha()"]),
        "{found}"
    );
    assert!(found.get("notice").is_none(), "{found}");
}

/// The `index_rebuilding` notice every verb tool attaches while the last scan is partial.
#[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
fn index_rebuilding_notice() -> Value {
    serde_json::json!({
        "state": "index_rebuilding",
        "message": "index rebuilding — results incomplete. A full scan is rebuilding the symbol / reference \
                    index; an empty `references` / `callers` / `implementations` answer does not mean there \
                    are none. Call `index_status {}` until `degraded` clears, then retry.",
        "retry": true,
    })
}

/// Record the workspace's last scan as stopped short, as an interrupted first build leaves it.
#[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
fn mark_scan_partial(root: &std::path::Path) {
    crate::store::write_status_sidecar(
        &crate::store::workspace_cache_dir(root),
        1,
        1,
        &crate::store::ScanHealth::partial("interrupted", 1, 2),
    );
}

/// `code_search` answers a complete index without a notice and a partial one with the same
/// `index_rebuilding` notice as the other verb tools, even when the ranking is served from the
/// one kept for the first call.
#[cfg(feature = "code-search")]
#[tokio::test]
async fn code_search_reports_a_partial_index_with_the_lifecycle_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    let server = query_server(tmp.path(), ConfigV1::with_defaults());
    let search = || -> crate::engine::types::search::CodeSearchParams {
        parse_args(serde_json::json!({ "query": "alpha", "lane": "keyword" })).expect("valid arguments")
    };

    let complete = json_of(&server.code_search_call(search()).await.expect("code_search"));
    assert_eq!(complete["hits"][0]["path"], "a.rs", "{complete}");
    assert!(complete.get("notice").is_none(), "{complete}");

    mark_scan_partial(tmp.path());
    let partial = json_of(&server.code_search_call(search()).await.expect("code_search"));
    assert_eq!(partial["hits"][0]["path"], "a.rs", "{partial}");
    assert_eq!(partial["notice"], index_rebuilding_notice(), "{partial}");
}

/// `docs_search` answers a complete index without a notice and a partial one with the same
/// `index_rebuilding` notice as the other verb tools, even when the ranking is served from the
/// one kept for the first call.
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[tokio::test]
async fn docs_search_reports_a_partial_index_with_the_lifecycle_notice() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("guide.md"),
        "# Guide\n\nHow the harbour is run, long enough to index as a document.\n",
    )
    .expect("guide.md");
    let mut config = ConfigV1::with_defaults();
    config.documents.enabled = true;
    config.documents.embed = false;
    let server = server_with(tmp.path(), true, config);
    let search = || -> crate::engine::types::search::DocsSearchParams {
        parse_args(serde_json::json!({ "query": "harbour" })).expect("valid arguments")
    };

    let complete = json_of(&server.docs_search_call(search()).await.expect("docs_search"));
    assert_eq!(complete["hits"][0]["path"], "guide.md", "{complete}");
    assert!(complete.get("notice").is_none(), "{complete}");

    mark_scan_partial(tmp.path());
    let partial = json_of(&server.docs_search_call(search()).await.expect("docs_search"));
    assert_eq!(partial["hits"][0]["path"], "guide.md", "{partial}");
    assert_eq!(partial["notice"], index_rebuilding_notice(), "{partial}");
}

/// While documents still owe their vectors to the background embedding pass, `docs_search` serves
/// the keyword lane and carries a notice saying so, even when the ranking is the one kept for the
/// first call; the notice goes with the record once the pass finishes.
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[tokio::test]
async fn docs_search_says_embeddings_are_pending_until_the_background_pass_finishes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("guide.md"),
        "# Guide\n\nHow the harbour is run, long enough to index as a document.\n",
    )
    .expect("guide.md");
    let mut config = ConfigV1::with_defaults();
    config.documents.enabled = true;
    config.documents.embed = false;
    let server = server_with(tmp.path(), true, config);
    let search = || -> crate::engine::types::search::DocsSearchParams {
        parse_args(serde_json::json!({ "query": "harbour" })).expect("valid arguments")
    };
    let cache_dir = crate::store::workspace_cache_dir(tmp.path());

    let settled = json_of(&server.docs_search_call(search()).await.expect("docs_search"));
    assert!(settled.get("notice").is_none(), "{settled}");

    crate::embed_progress::record_owed(&cache_dir, 4);
    let pending = json_of(&server.docs_search_call(search()).await.expect("docs_search"));
    assert_eq!(
        pending["hits"][0]["path"], "guide.md",
        "keyword hits still come: {pending}"
    );
    assert_eq!(pending["lanes_ran"], serde_json::json!(["lexical"]), "{pending}");
    let notice = pending["notice"].as_str().expect("a notice");
    assert!(
        notice.contains("embeddings are pending (0 of 4 documents embedded)"),
        "{notice}"
    );

    crate::embed_progress::clear(&cache_dir);
    let finished = json_of(&server.docs_search_call(search()).await.expect("docs_search"));
    assert!(finished.get("notice").is_none(), "{finished}");
}

#[tokio::test]
async fn a_file_that_is_not_indexed_says_what_to_do_about_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    let server = server(tmp.path(), true);

    std::fs::write(tmp.path().join("late.rs"), "pub fn late() {}\n").expect("late.rs");
    let unscanned = text_of(&into_tool_result(server.code_outline_call(outline("late.rs")).await));
    assert!(unscanned.contains("exists but is not indexed"), "{unscanned}");
    assert!(unscanned.contains("Run `index_rescan` with this path"), "{unscanned}");

    let missing = text_of(&into_tool_result(server.code_outline_call(outline("nope.rs")).await));
    assert!(missing.contains("no file `nope.rs`"), "{missing}");
    assert!(missing.contains("find_files"), "{missing}");

    let read: CodeReadParams =
        parse_args(serde_json::json!({ "path": "nope.rs", "symbol": "x" })).expect("valid arguments");
    let unread = into_tool_result(server.code_read_call(read).await);
    assert_eq!(unread.is_error, Some(true));
    assert!(text_of(&unread).contains("find_files"));
}

/// A file the map lists whose blob cannot be read is indexed, over a cache entry that is lost. That
/// is a different answer from "not indexed", and the rescan it names must be the one that fixes it.
#[tokio::test]
async fn an_indexed_file_whose_blob_is_unreadable_says_so_and_the_rescan_it_names_rebuilds_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn unreadable_blob_fixture() {}\n").expect("a.rs");
    std::fs::write(tmp.path().join("b.rs"), "pub fn beta() {}\n").expect("b.rs");
    let config = ConfigV1::with_defaults();
    crate::store::init_isolated_cache();
    {
        let mut store = Store::open(tmp.path(), VIEW_WORKING).expect("open rw");
        scan(
            tmp.path(),
            &mut store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Inline,
            crate::retrieval_wiring::backend(),
        )
        .expect("scan");
        let hash_hex = store.lookup("a.rs").expect("entry").hash_hex.clone();
        let blob = store.blob_path_fm_hex(&hash_hex);
        let whole = std::fs::read(&blob).expect("read blob");
        std::fs::write(&blob, &whole[..whole.len() / 2]).expect("tear the blob");
    }
    let store = Store::open_read_only(tmp.path(), VIEW_WORKING).expect("open ro");
    let git_cache = Arc::new(GitCache::open(&store.basemind_dir, 16, false).expect("git cache"));
    let server = BasemindServer::new_oneshot(store, tmp.path().to_path_buf(), Arc::new(config), None, git_cache);

    let refused = into_tool_result(server.code_outline_call(outline("a.rs")).await);

    assert_eq!(refused.is_error, Some(true));
    let text = text_of(&refused);
    assert!(text.contains("missing or damaged"), "{text}");
    assert!(text.contains("Run `index_rescan` with this path"), "{text}");
    assert!(!text.contains("is not indexed"), "{text}");

    // What `index_rescan {"paths":["a.rs"]}` runs.
    let named = Some(vec![tmp.path().join("a.rs")]);
    let ws = Arc::clone(&server.state.shared);
    tokio::task::spawn_blocking(move || ws.rescan(named, EmbedMode::Deferred, true))
        .await
        .expect("join")
        .expect("rescan the named path");
    let served = into_tool_result(server.code_outline_call(outline("a.rs")).await);
    assert_ne!(served.is_error, Some(true), "{}", text_of(&served));
    assert!(text_of(&served).contains("unreadable_blob_fixture"));
}

/// The three tools that report a symbol's position must agree on it: an outline span is what
/// `code_read` returns and what `git_blame` blames.
#[tokio::test]
async fn outline_lines_are_one_based_and_agree_with_code_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("a.rs"),
        "// header\n\npub fn alpha() {\n    let _ = 1;\n}\n\npub fn beta() {}\n",
    )
    .expect("a.rs");
    let server = server(tmp.path(), true);

    let outlined = json_of(&server.code_outline_call(outline("a.rs")).await.expect("code_outline"));
    let alpha = outlined["symbols"]
        .as_array()
        .expect("symbols")
        .iter()
        .find(|symbol| symbol["name"] == "alpha")
        .expect("alpha in the outline")
        .clone();
    assert_eq!(
        (alpha["line"].as_u64(), alpha["end_line"].as_u64()),
        (Some(3), Some(5)),
        "{alpha}"
    );
    assert!(
        alpha.get("start_row").is_none(),
        "the 0-based row must be gone: {alpha}"
    );

    let by_symbol: CodeReadParams =
        parse_args(serde_json::json!({ "path": "a.rs", "symbol": "alpha" })).expect("valid arguments");
    let body = json_of(&server.code_read_call(by_symbol).await.expect("code_read symbol"));
    assert_eq!(
        (body["line"].as_u64(), body["end_line"].as_u64()),
        (Some(3), Some(5)),
        "{body}"
    );

    let by_span: CodeReadParams =
        parse_args(serde_json::json!({ "path": "a.rs", "line": 3, "end_line": 5 })).expect("valid arguments");
    let span = json_of(&server.code_read_call(by_span).await.expect("code_read span"));
    assert_eq!(
        span["body"], body["body"],
        "the outline span must read back the symbol's body"
    );
    assert_eq!(span["body"], "pub fn alpha() {\n    let _ = 1;\n}");
}

#[tokio::test]
async fn grep_is_literal_unless_regex_is_set() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("a.rs"),
        "pub fn cache_root() {}\npub fn caller() { cache_root(); }\n",
    )
    .expect("a.rs");
    let server = server(tmp.path(), true);

    let literal: CodeGrepParams = parse_args(serde_json::json!({ "pattern": "cache_root(" })).expect("valid arguments");
    let hits = json_of(
        &server
            .code_grep_call(literal)
            .await
            .expect("a literal `(` is not a regex error"),
    );
    assert_eq!(grep_rows(&hits), 2, "{hits}");
    assert!(hits.get("pattern").is_none(), "the call is not echoed back: {hits}");

    let as_regex: CodeGrepParams =
        parse_args(serde_json::json!({ "pattern": "cache_root(", "regex": true })).expect("valid arguments");
    let refused = into_tool_result(server.code_grep_call(as_regex).await);
    assert_eq!(refused.is_error, Some(true));
    assert!(text_of(&refused).contains("invalid regex"), "{}", text_of(&refused));

    let regex: CodeGrepParams =
        parse_args(serde_json::json!({ "pattern": "fn c\\w+r\\b", "regex": true })).expect("valid arguments");
    let matched = json_of(&server.code_grep_call(regex).await.expect("regex grep"));
    assert_eq!(grep_rows(&matched), 1, "{matched}");

    let dotted: CodeGrepParams = parse_args(serde_json::json!({ "pattern": "c.che_root" })).expect("valid arguments");
    let none = json_of(&server.code_grep_call(dotted).await.expect("literal grep"));
    assert_eq!(
        grep_rows(&none),
        0,
        "a literal `.` must not match any character: {none}"
    );

    let glob: CodeGrepParams =
        parse_args(serde_json::json!({ "pattern": "cache_root", "path": "*.rs" })).expect("valid arguments");
    let globbed = json_of(&server.code_grep_call(glob).await.expect("a path with `*` is a glob"));
    assert!(grep_rows(&globbed) > 0, "a path with `*` matches as a glob: {globbed}");
}

/// Matching lines in a `code_grep` answer: its rows under every file and symbol, less context rows.
fn grep_rows(body: &serde_json::Value) -> usize {
    body["hits"]
        .as_object()
        .into_iter()
        .flat_map(|files| files.values())
        .filter_map(serde_json::Value::as_object)
        .flat_map(|groups| groups.values())
        .filter_map(serde_json::Value::as_array)
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|row| row.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(':'))
        .count()
}

#[cfg(unix)]
const LINKED_RS: &str = "pub fn linked_needle() {}\n";

/// A repository with `linked.rs` pointing at a file in a sibling directory, and that directory.
#[cfg(unix)]
fn repo_with_outside_link() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).expect("repo");
    std::fs::create_dir_all(tmp.path().join("outside")).expect("outside");
    std::fs::write(root.join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    std::fs::write(tmp.path().join("outside/linked.rs"), LINKED_RS).expect("linked.rs");
    (tmp, root)
}

/// With `scan.follow_symlinks` the scan indexes a link whose target is outside the root, and
/// `code_grep` reads it. The tools that read one indexed file used to refuse the same path, so a
/// grep hit could not be opened.
#[cfg(unix)]
#[tokio::test]
async fn a_followed_symlink_the_scan_indexed_is_readable_by_every_tool() {
    let (tmp, root) = repo_with_outside_link();
    std::os::unix::fs::symlink(tmp.path().join("outside/linked.rs"), root.join("linked.rs")).expect("symlink");
    let mut config = ConfigV1::with_defaults();
    config.scan.follow_symlinks = true;
    let server = server_with(&root, true, config);

    let grep: CodeGrepParams = parse_args(serde_json::json!({ "pattern": "linked_needle" })).expect("valid arguments");
    let hits = json_of(&server.code_grep_call(grep).await.expect("code_grep"));
    assert!(
        hits["hits"]["linked.rs"].is_object(),
        "the scan indexed the link: {hits}"
    );

    let read: CodeReadParams =
        parse_args(serde_json::json!({ "path": "linked.rs", "symbol": "linked_needle" })).expect("valid arguments");
    let body = json_of(&into_tool_result(server.code_read_call(read).await));
    assert_eq!(body["body"], "pub fn linked_needle() {}", "{body}");

    let span: CodeReadParams =
        parse_args(serde_json::json!({ "path": "linked.rs", "line": 1 })).expect("valid arguments");
    let line = json_of(&into_tool_result(server.code_read_call(span).await));
    assert_eq!(line["body"], "pub fn linked_needle() {}", "{line}");

    let outlined = json_of(&into_tool_result(server.code_outline_call(outline("linked.rs")).await));
    assert_eq!(outlined["symbols"][0]["name"], "linked_needle", "{outlined}");
    assert!(outlined.get("stale").is_none(), "the file was read: {outlined}");

    // The grant covers what the scan indexed, not every link in the tree.
    std::os::unix::fs::symlink(tmp.path().join("outside/linked.rs"), root.join("late.rs")).expect("symlink");
    let unindexed: CodeReadParams =
        parse_args(serde_json::json!({ "path": "late.rs", "line": 1 })).expect("valid arguments");
    let refused = into_tool_result(server.code_read_call(unindexed).await);
    assert_eq!(refused.is_error, Some(true));
    assert!(!text_of(&refused).contains("linked_needle"), "{}", text_of(&refused));
}

/// Without the grant, an indexed file replaced by a link out of the repository is not read by any
/// tool. `code_outline` derives its line spans from the file, so it refuses like `code_read`.
#[cfg(unix)]
#[tokio::test]
async fn an_indexed_file_replaced_by_an_outside_link_is_neither_outlined_nor_read() {
    let (tmp, root) = repo_with_outside_link();
    std::fs::write(root.join("linked.rs"), "pub fn indexed_before() {}\n").expect("linked.rs");
    let server = server(&root, true);
    std::fs::remove_file(root.join("linked.rs")).expect("remove");
    std::os::unix::fs::symlink(tmp.path().join("outside/linked.rs"), root.join("linked.rs")).expect("symlink");

    let outlined = into_tool_result(server.code_outline_call(outline("linked.rs")).await);
    assert_eq!(outlined.is_error, Some(true));
    let text = text_of(&outlined);
    assert!(text.contains("outside this repository"), "{text}");
    assert!(!text.contains("linked_needle"), "{text}");

    for arguments in [
        serde_json::json!({ "path": "linked.rs", "line": 1 }),
        serde_json::json!({ "path": "linked.rs", "symbol": "indexed_before" }),
    ] {
        let read: CodeReadParams = parse_args(arguments).expect("valid arguments");
        let refused = into_tool_result(server.code_read_call(read).await);
        assert_eq!(refused.is_error, Some(true));
        let text = text_of(&refused);
        assert!(text.contains("outside this repository"), "{text}");
        assert!(!text.contains("linked_needle"), "{text}");
    }
}

/// A store failure reaches the agent as an `index_unavailable` result naming the repair, and the
/// text of any failure names a data-home path `$BASEMIND_DATA_HOME/…` and a repository path relative
/// to the repository.
#[tokio::test]
async fn a_failure_is_reported_without_host_paths() {
    use rmcp::ErrorData as McpError;

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.rs"), "pub fn alpha() {}\n").expect("a.rs");
    let server = server(tmp.path(), true);
    let blob = crate::data_root::DataRoot::current()
        .path()
        .join("cache")
        .join("blobs")
        .join("cdef");

    let corrupt_blob = blob.clone();
    let corrupt = server
        .answer(super::strict::Strict(Ok(outline("a.rs"))), |_| async move {
            Err(crate::dispatch::mcp_error(crate::engine::EngineError::Store(
                crate::store::StoreError::CorruptBlob { path: corrupt_blob },
            )))
        })
        .await
        .expect("a tool result");
    assert_eq!(corrupt.is_error, Some(true));
    assert_eq!(
        text_of(&corrupt),
        format!("a stored blob is corrupt: {}", crate::engine::error::BLOB_REPAIR)
    );
    assert_eq!(
        corrupt.structured_content,
        Some(serde_json::json!({ "error": "index_unavailable", "retryable": true }))
    );

    let file = tmp.path().join("a.rs");
    let named = server
        .answer(super::strict::Strict(Ok(outline("a.rs"))), |_| async move {
            Err(McpError::internal_error(
                format!("read {} into {}", file.display(), blob.display()),
                None,
            ))
        })
        .await
        .expect("a tool result");
    let separator = std::path::MAIN_SEPARATOR;
    assert_eq!(
        text_of(&named),
        format!("read a.rs into $BASEMIND_DATA_HOME/cache{separator}blobs{separator}cdef")
    );
    assert_eq!(
        named.structured_content,
        Some(serde_json::json!({ "error": "internal", "retryable": false }))
    );
}

mod error_mapping {
    use rmcp::ErrorData as McpError;
    use rmcp::model::ErrorCode;
    use serde_json::json;

    use super::super::tool_contract::{kind_of, kind_structured, scrub};
    use crate::dispatch::kind_data;
    use crate::engine::error_kind::{ALL_KINDS, ERROR_KEY, ErrorKind};
    use crate::engine::redaction::Redaction;

    #[test]
    fn a_marked_error_keeps_its_kind_whatever_its_json_rpc_code() {
        for kind in ALL_KINDS {
            let error = McpError::invalid_request("marked", Some(kind_data(kind)));
            assert_eq!(kind_of(&error), kind, "{}", kind.code());
        }
    }

    #[test]
    fn an_unmarked_error_is_read_off_its_json_rpc_code() {
        let cases = [
            (McpError::invalid_params("bad", None), ErrorKind::InvalidArgument),
            (McpError::invalid_request("no git", None), ErrorKind::Unavailable),
            (
                McpError::invalid_request("held", Some(json!({ super::super::BUSY_DATA: true }))),
                ErrorKind::Busy,
            ),
            (super::super::tasks::request_cancelled(), ErrorKind::Cancelled),
            (McpError::internal_error("broken", None), ErrorKind::Internal),
            (McpError::new(ErrorCode(-32002), "timeout", None), ErrorKind::Internal),
            (
                McpError::internal_error("unknown mark", Some(json!({ ERROR_KEY: "no_such_code" }))),
                ErrorKind::Internal,
            ),
        ];
        for (error, kind) in cases {
            assert_eq!(kind_of(&error), kind, "{}", error.message);
        }
    }

    fn redaction() -> Redaction {
        Redaction::new(
            std::path::Path::new("/home/someone/code/repo"),
            std::path::Path::new("/home/someone/.local/share/basemind"),
            Some(std::path::Path::new("/home/someone")),
        )
    }

    #[test]
    fn a_message_without_host_paths_is_unchanged() {
        let text = "`code_outline`: no file `src/x.rs` in this repository";
        assert_eq!(scrub(&redaction(), McpError::invalid_params(text, None)).message, text);
    }

    #[test]
    fn scrubbing_keeps_the_code_and_data_and_redacts_the_message() {
        let error = McpError::invalid_request(
            "another basemind process holds the lock on /home/someone/.local/share/basemind/cache/workspaces/k/.lock",
            Some(json!({ "busy": true })),
        );
        let scrubbed = scrub(&redaction(), error);
        assert_eq!(scrubbed.code, ErrorCode::INVALID_REQUEST);
        assert_eq!(
            scrubbed.message,
            "another basemind process holds the lock on $BASEMIND_DATA_HOME/cache/workspaces/k/.lock"
        );
        assert_eq!(scrubbed.data, Some(json!({ "busy": true })));
    }

    #[test]
    fn the_structured_content_names_the_code_and_the_retry_flag() {
        assert_eq!(
            kind_structured(ErrorKind::IndexUnavailable),
            json!({ "error": "index_unavailable", "retryable": true })
        );
        assert_eq!(
            kind_structured(ErrorKind::InvalidArgument),
            json!({ "error": "invalid_argument", "retryable": false })
        );
    }
}

mod single_payload {
    use rmcp::model::{CallToolResult, ContentBlock};
    use serde_json::json;

    use super::super::tool_contract::{single_payload, tool_error};
    use crate::engine::error_kind::ErrorKind;

    #[test]
    fn a_successful_answer_keeps_its_text_and_drops_the_structured_copy() {
        let answered = single_payload(CallToolResult::structured(json!({ "total": 2, "hits": [1, 2] })));
        assert_eq!(answered.structured_content, None);
        let [ContentBlock::Text(text)] = answered.content.as_slice() else {
            panic!("one text block: {:?}", answered.content);
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text.text).expect("JSON text"),
            json!({ "total": 2, "hits": [1, 2] })
        );
    }

    #[test]
    fn a_refusal_keeps_its_code_and_retry_flag() {
        let refused = single_payload(tool_error(ErrorKind::Busy, "busy"));
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(
            refused.structured_content,
            Some(json!({ "error": "busy", "retryable": true }))
        );
    }

    #[test]
    fn an_answer_with_no_text_block_keeps_its_structured_content() {
        let mut bare = CallToolResult::structured(json!({ "total": 1 }));
        bare.content.clear();
        assert_eq!(single_payload(bare).structured_content, Some(json!({ "total": 1 })));
    }
}

/// A malformed request for a standard MCP method falls through rmcp's untagged request union to
/// the catch-all. The method exists, so the answer is invalid params naming the shape, never
/// "method not found" (which a client reads as "this server has no tools"). A method this server
/// does not implement keeps the default.
#[test]
fn tools_call_with_malformed_params_is_invalid_params() {
    use rmcp::model::{CustomRequest, ErrorCode};
    let error = |method: &str, params: Option<Value>| {
        super::server_handler::custom_request_error(&CustomRequest::new(method, params))
    };

    let missing_name = error("tools/call", Some(serde_json::json!({"arguments": {}})));
    assert_eq!(missing_name.code, ErrorCode::INVALID_PARAMS, "{missing_name:?}");
    assert!(missing_name.message.contains("`name`"), "{missing_name:?}");

    for (method, params) in [
        (
            "tools/call",
            Some(serde_json::json!({"name": "code_symbols", "arguments": [1]})),
        ),
        (
            "tools/call",
            Some(serde_json::json!({"name": "code_symbols", "arguments": "x"})),
        ),
        ("tools/call", None),
        ("tools/call", Some(Value::Null)),
        ("tools/list", Some(serde_json::json!({"cursor": 1}))),
        ("resources/read", Some(serde_json::json!({"uri": 7}))),
        ("prompts/get", Some(serde_json::json!({"name": 3}))),
        ("completion/complete", Some(serde_json::json!({}))),
        ("initialize", Some(serde_json::json!({}))),
        ("tasks/get", Some(serde_json::json!({}))),
        ("tasks/update", Some(serde_json::json!({}))),
        ("tasks/cancel", Some(serde_json::json!({}))),
        ("server/discover", Some(serde_json::json!([]))),
        ("server/discover", Some(serde_json::json!({"_meta": 5}))),
    ] {
        let refused = error(method, params);
        assert_eq!(refused.code, ErrorCode::INVALID_PARAMS, "{method}: {refused:?}");
    }

    // A well-formed standard request never reaches the catch-all; if its params do parse, the
    // helper leaves the catch-all's answer in place rather than inventing one.
    let discover = error(
        "server/discover",
        Some(serde_json::json!({"_meta": {"progressToken": 1}})),
    );
    assert_eq!(discover.code, ErrorCode::METHOD_NOT_FOUND, "{discover:?}");

    // A method this server does not implement keeps -32601.
    let unknown = error("basemind/does-not-exist", Some(serde_json::json!({})));
    assert_eq!(unknown.code, ErrorCode::METHOD_NOT_FOUND);
    assert_eq!(unknown.message, "basemind/does-not-exist");

    // Neither a megabyte method name nor a megabyte value in the params comes back whole (issue #893).
    let long_method = error(&"m".repeat(1_000_000), None);
    assert_eq!(long_method.code, ErrorCode::METHOD_NOT_FOUND);
    assert!(long_method.message.len() < 1_000, "{} bytes", long_method.message.len());
    let long_value = error(
        "prompts/get",
        Some(serde_json::json!({"name": "onboard-repo", "arguments": "y".repeat(1_000_000)})),
    );
    assert_eq!(long_value.code, ErrorCode::INVALID_PARAMS);
    assert!(long_value.message.len() < 5_000, "{} bytes", long_value.message.len());
}
