//! No caller-supplied value is echoed back in full: a one-million-character argument yields a small
//! answer, whether the call is refused or answered.
//!
//! The hardening sweep (`scripts/hardening/functional_sweep.py`) found errors and results that
//! carried the offending argument whole, so a stray pasted log cost the caller its context window.
//! The bound is a quote, not a cut: the first [`EXCERPT_CHARS`](basemind_engine::engine::quote::EXCERPT_CHARS) characters with an ellipsis and the
//! real length, so the caller can still see what it sent without paying for all of it (#893).

use std::path::Path;

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::ServiceExt as _;
use serde_json::{Value, json};
use tempfile::TempDir;

/// A hostile value far past any answer budget; the sweep used one million characters, which costs
/// minutes here because the tools walk the value, so the test uses a tenth of it.
const BIG: usize = 100_000;
/// A refused argument's answer must stay well under this; the old answers were 1 to 3 MB.
const ANSWER_CEILING: usize = 4096;

fn big() -> String {
    "x".repeat(BIG)
}

fn git(root: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A small committed repository: the git tools need a HEAD, and every tool needs an index.
fn fixture() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    std::fs::write(root.join("src/outline.rs"), "pub fn f() -> u32 {\n    1\n}\n").expect("write");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    dir
}

fn scan(root: &Path) {
    let cfg = basemind::config::default_for_root(root);
    let _ = basemind::lang::ensure_grammars().expect("grammar bootstrap");
    let mut store = basemind::store::Store::open(root, basemind::store::VIEW_WORKING).expect("open store");
    basemind::scanner::scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .expect("scan");
}

async fn serve(root: &Path) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let transport = basemind::mcp::serve_in_memory_frozen(root, "working")
        .await
        .expect("in-memory serve");
    ().serve(transport).await.expect("rmcp handshake")
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

async fn call_text(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &'static str,
    arguments: Value,
) -> String {
    match client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments.as_object().cloned().expect("object")))
        .await
    {
        Ok(result) => text_of(&result),
        // A refusal at the transport is an answer too: it must not carry the value either.
        Err(error) => format!("{tool}: {error}"),
    }
}

/// The hostile call for each tool and argument named by the sweep, then the successful echoes.
fn hostile_cases() -> Vec<(&'static str, Value)> {
    let big = big();
    vec![
        ("code_grep", json!({ "pattern": "fn", "path": big })),
        ("code_grep", json!({ "pattern": "fn", "language": big })),
        ("code_grep", json!({ "pattern": "fn", "changed": big })),
        ("code_outline", json!({ "path": big })),
        ("code_read", json!({ "path": big, "line": 1 })),
        ("code_refs", json!({ "name": "f", "path": big })),
        ("code_refs", json!({ "name": "f", "resolution": big })),
        ("code_refs", json!({ "name": "f", "changed": big })),
        ("code_search", json!({ "query": "fn", "path": big })),
        ("code_search", json!({ "query": "fn", "changed": big })),
        ("code_symbols", json!({ "name": "f", "kind": big })),
        ("code_symbols", json!({ "name": "f", "path": big })),
        ("code_symbols", json!({ "name": "f", "language": big })),
        ("code_symbols", json!({ "name": "f", "changed": big })),
        ("docs_search", json!({ "query": "x", "format": big })),
        ("find_files", json!({ "query": "x", "path": big })),
        ("find_files", json!({ "query": "x", "language": big })),
        ("find_files", json!({ "query": "x", "changed": big })),
        ("git_blame", json!({ "path": big })),
        ("git_blame", json!({ "path": "src/outline.rs", "rev": big })),
        ("git_diff", json!({ "path": big })),
        ("git_diff", json!({ "from": big })),
        ("git_diff", json!({ "to": big })),
        ("git_log", json!({ "path": big })),
        ("git_log", json!({ "symbol": big, "path": "src/outline.rs" })),
        ("git_log", json!({ "rev": big })),
        ("code_read", json!({ "path": "src/outline.rs", "symbol": big })),
        (
            "code_read",
            json!({ "path": "src/outline.rs", "symbol": "f", "kind": big }),
        ),
        ("git_blame", json!({ "path": "src/outline.rs", "symbol": big })),
        ("git_blame", json!({ "path": big, "symbol": "f" })),
        ("git_log", json!({ "path": big, "symbol": "f" })),
        ("git_diff", json!({ "path": big, "structural": true })),
        ("code_grep", json!({ "pattern": "fn", "path": format!("{big}*[") })),
        // Seven, so the refusal's "and N more" branch is exercised.
        ("index_rescan", json!({ "paths": vec![big.clone(); 7] })),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hostile_argument_is_quoted_not_echoed() {
    let dir = fixture();
    scan(dir.path());
    let client = serve(dir.path()).await;

    let mut leaked = Vec::new();
    for (tool, arguments) in hostile_cases() {
        let text = call_text(&client, tool, arguments.clone()).await;
        // The hostile value is a run of one character: any long run of it is the echo, whatever
        // message carried it.
        let field = arguments
            .as_object()
            .and_then(|object| {
                object
                    .iter()
                    .find(|(_, value)| value.as_str().is_some_and(|v| v.len() >= BIG))
            })
            .map(|(key, _)| key.clone())
            .unwrap_or_default();
        let past_the_quote = "x".repeat(basemind::engine::quote::EXCERPT_CHARS + 1);
        if text.len() > ANSWER_CEILING || text.contains(&past_the_quote) {
            leaked.push(format!(
                "{tool} `{field}` answered {} bytes: {}",
                text.len(),
                text.chars().take(160).collect::<String>()
            ));
        }
    }
    assert!(leaked.is_empty(), "arguments echoed whole:\n{}", leaked.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_successful_search_echoes_a_bounded_query() {
    let dir = fixture();
    scan(dir.path());
    let client = serve(dir.path()).await;

    for (tool, arguments) in [
        ("code_search", json!({ "query": big() })),
        ("docs_search", json!({ "query": big() })),
        ("memory_search", json!({ "query": big() })),
    ] {
        let text = call_text(&client, tool, arguments).await;
        assert!(
            text.len() <= ANSWER_CEILING,
            "{tool} echoed its query: {} bytes",
            text.len()
        );
        // Either the feature is not built (the refusal names it and is short), or the answer's
        // echoed query is bounded: the skip must not let a full query through.
        let Ok(value) = basemind::wire::decode(&text) else {
            // The only non-JSON answer here is the refusal naming the missing feature.
            assert!(
                text.contains("Cargo feature"),
                "{tool} answered neither JSON nor a feature refusal: {text}"
            );
            continue;
        };
        if let Some(query) = value.get("query").and_then(Value::as_str) {
            assert!(
                query.chars().count() <= basemind::engine::quote::EXCERPT_CHARS,
                "{tool} echoed a {} character query",
                query.chars().count()
            );
        }
    }
}
