//! `git_log`, `git_blame` and `git_diff` answer byte for byte, and `basemind git churn` / `git by-path`
//! print the same JSON: the responses over a repository whose commits carry fixed dates (so their
//! shas never change), and every refusal's exact words.
//!
//! The tool bodies move from the MCP adapter into the engine; these pin what an agent reads so the
//! move (and any later one) cannot change a response or an error text unnoticed.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;

#[cfg(unix)]
use super::call;
use super::{
    Client, call_err, call_raw, call_until, json_of, serve_synced, started_uncommitted, started_with, text_of,
};

const LIB_V1: &str = "pub fn alpha() -> u32 {\n    1\n}\n\npub fn beta() -> u32 {\n    2\n}\n";
const LIB_V2: &str = "pub fn alpha() -> u32 {\n    10\n}\n\npub fn beta() -> u32 {\n    2\n}\n";
const GAMMA: &str = "pub fn gamma() {}\n";

/// `git` with a fixed author, committer and date, so a commit's sha is the same on every run.
fn git_at(repo: &Path, date: &str, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn commit(repo: &Path, date: &str, message: &str) {
    git_at(repo, date, &["add", "-A"]);
    git_at(repo, date, &["commit", "-qm", message]);
}

/// Three dated commits: `init` (`src/lib.rs`, `notes/readme.txt`), `tune alpha`, `add gamma`.
fn dated_repo() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git_at(root, "2024-01-01T00:00:00Z", &["init", "-q", "-b", "main"]);
    git_at(root, "2024-01-01T00:00:00Z", &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("src/lib.rs"), LIB_V1).unwrap();
    std::fs::write(root.join("notes/readme.txt"), "hello\n").unwrap();
    commit(root, "2024-01-01T00:00:00Z", "init");
    std::fs::write(root.join("src/lib.rs"), LIB_V2).unwrap();
    commit(root, "2024-01-02T00:00:00Z", "tune alpha");
    std::fs::write(root.join("src/gamma.rs"), GAMMA).unwrap();
    commit(root, "2024-01-03T00:00:00Z", "add gamma");
    dir
}

async fn dated() -> (TempDir, Client) {
    serve_synced(dated_repo()).await
}

/// `text` with every measured `elapsed_us` zeroed, the one field that varies per call.
fn zero_elapsed(text: &str) -> String {
    let key = "\"elapsed_us\":";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(key) {
        let (head, tail) = rest.split_at(at + key.len());
        out.push_str(head);
        let digits = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
        out.push('0');
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

/// The tool's answer as JSON, `elapsed_us` zeroed.
async fn answer(client: &Client, tool: &'static str, arguments: Value) -> String {
    let result = call_raw(client, tool, arguments.clone()).await;
    assert_ne!(
        result.is_error,
        Some(true),
        "{tool} {arguments} failed: {}",
        text_of(&result)
    );
    zero_elapsed(&json_of(tool, &result))
}

/// Compare every `(label, actual, expected)` at once, so one run shows each drifted answer.
fn assert_all(rows: &[(String, String, String)]) {
    let drifted: Vec<String> = rows
        .iter()
        .filter(|(_, actual, expected)| actual != expected)
        .map(|(label, actual, expected)| format!("{label}\n  actual:   {actual}\n  expected: {expected}"))
        .collect();
    assert!(
        drifted.is_empty(),
        "{} answers drifted:\n{}",
        drifted.len(),
        drifted.join("\n")
    );
}

/// A repository with no commits is a new project, not a server fault: `git_log` answers an empty
/// page with a note, and `git_blame` refuses with a message that names the state and the way out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_log_and_git_blame_in_a_repository_without_commits_explain_themselves() {
    let (_dir, client) = started_uncommitted(&[("src/lib.rs", "pub fn alpha() {}\n")]).await;

    let result = call_raw(&client, "git_log", json!({})).await;
    assert_ne!(result.is_error, Some(true), "git_log failed: {}", text_of(&result));
    let log = basemind::wire::decode(&text_of(&result)).expect("git_log json");
    assert_eq!(log["commits"], json!([]), "{log}");
    assert_eq!(log["note"], "this repository has no commits yet", "{log}");

    // The kind is the property: a refusal that only reworded an internal error would pass a text
    // check, because the code lives in structuredContent, not in the text.
    let refused = call_raw(&client, "git_blame", json!({ "path": "src/lib.rs" })).await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert_eq!(
        refused.structured_content,
        Some(json!({ "error": "unavailable", "retryable": false })),
        "a new project is not a server fault"
    );
    let text = text_of(&refused);
    assert!(text.contains("no commits yet"), "{text}");
    assert!(text.contains("basemind scan"), "the refusal names no next step: {text}");
}

/// With no commit there is no `HEAD` to diff, blame or show against: every revision-taking shape
/// refuses as `unavailable` and names the state, never as the caller's invalid argument.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revision_shapes_in_a_repository_without_commits_refuse_as_unavailable() {
    let (_dir, client) = started_uncommitted(&[("src/lib.rs", "pub fn alpha() {}\n")]).await;
    let cases = [
        ("git_diff", json!({ "path": "src/lib.rs" })),
        (
            "git_diff",
            json!({ "path": "src/lib.rs", "from": "HEAD", "to": "HEAD" }),
        ),
        ("git_diff", json!({ "path": "src/lib.rs", "structural": true })),
        ("git_blame", json!({ "path": "src/lib.rs", "rev": "HEAD" })),
        ("git_blame", json!({ "path": "src/lib.rs", "symbol": "alpha" })),
        ("git_log", json!({ "rev": "HEAD" })),
    ];
    for (tool, arguments) in cases {
        let refused = call_raw(&client, tool, arguments.clone()).await;
        assert_eq!(refused.is_error, Some(true), "{tool} {arguments}: {refused:?}");
        assert_eq!(
            refused.structured_content,
            Some(json!({ "error": "unavailable", "retryable": false })),
            "{tool} {arguments}: a new project is not the caller's invalid argument"
        );
        let text = text_of(&refused);
        assert!(text.contains("no commits yet"), "{tool} {arguments}: {text}");
        assert!(
            !text.contains("rev-spec"),
            "{tool} {arguments}: gix text leaked: {text}"
        );
    }
}

/// A cursor issued before the repository lost its HEAD is refused as stale (or answered with
/// `cursor_invalidated`), never served as a fresh empty page: the HEAD it was bound to is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_git_log_cursor_from_before_the_head_was_deleted_is_refused() {
    let (dir, client) = started_with(&[]).await;
    basemind::testing::git_command()
        .args(["commit", "--allow-empty", "-qm", "second"])
        .current_dir(dir.path())
        .status()
        .expect("git in PATH");
    let first = call_raw(&client, "git_log", json!({ "limit": 1 })).await;
    let first = basemind::wire::decode(&text_of(&first)).expect("git_log json");
    let cursor = first["next_cursor"].as_str().expect("a second page").to_string();
    let branch = String::from_utf8(
        basemind::testing::git_command()
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(dir.path())
            .output()
            .expect("git in PATH")
            .stdout,
    )
    .expect("utf8")
    .trim()
    .to_string();
    let deleted = basemind::testing::git_command()
        .args(["update-ref", "-d", &format!("refs/heads/{branch}")])
        .current_dir(dir.path())
        .status()
        .expect("git in PATH");
    assert!(deleted.success(), "the branch ref was deleted");

    let result = call_raw(&client, "git_log", json!({ "limit": 1, "cursor": cursor })).await;
    let text = text_of(&result);
    if result.is_error == Some(true) {
        assert!(text.contains("cursor"), "the stale cursor is refused: {text}");
    } else {
        let log = basemind::wire::decode(&text).expect("git_log json");
        assert_eq!(log["cursor_invalidated"], true, "{log}");
        assert_eq!(log["commits"], json!([]), "{log}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_log_answers_byte_for_byte() {
    let (_dir, client) = dated().await;
    let cases = [
        (
            json!({}),
            r#"{"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"},{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}]}"#,
        ),
        (
            json!({ "files": true }),
            r#"{"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"},{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}],"files":{"c48e32cbf7dd":{"src/gamma.rs":"added"},"0c2fe19c38a2":{"src/lib.rs":"modified"},"3f38556b6d45":{"notes/readme.txt":"added","src/lib.rs":"added"}}}"#,
        ),
        (
            json!({ "path": "src/lib.rs" }),
            r#"{"commits":[{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}]}"#,
        ),
        (
            json!({ "query": "alpha" }),
            r#"{"commits":[{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"}]}"#,
        ),
        (
            json!({ "author": "t", "limit": 1 }),
            r#"{"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"}],"next_cursor":"03020ab9.kgHOxI4yyw"}"#,
        ),
        (
            json!({ "rev": "HEAD~1" }),
            r#"{"commit":{"sha":"0c2fe19c38a28e34c3b8c415828fb9f16d695dad","summary":"tune alpha","author":"t","author_email":"t@e.x","author_time_unix":1704153600},"files":{"src/lib.rs":"modified"}}"#,
        ),
        (
            json!({ "path": "src/" }),
            r#"{"window_inspected":3,"commits_reached":3,"total_commits":3,"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"},{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}]}"#,
        ),
        (
            json!({ "path": "src/", "files": true }),
            r#"{"window_inspected":3,"commits_reached":3,"total_commits":3,"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"},{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}],"files":{"c48e32cbf7dd":{"src/gamma.rs":"added"},"0c2fe19c38a2":{"src/lib.rs":"modified"},"3f38556b6d45":{"notes/readme.txt":"added","src/lib.rs":"added"}}}"#,
        ),
        (
            json!({ "path": "src" }),
            r#"{"window_inspected":3,"commits_reached":3,"total_commits":3,"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"},{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}]}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "symbol": "alpha" }),
            r#"{"symbol_id":"1656f5fe7ddd9367f1247986e14f7366","qualified_name":"alpha","span":{"start_line":1,"start_col":1,"end_line":3,"end_col":2},"history":["0c2fe19c38a2 tune alpha","3f38556b6d45 [introduced] init"]}"#,
        ),
        (
            json!({ "limit": 1 }),
            r#"{"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"}],"next_cursor":"fc82f23e.kgHOxI4yyg"}"#,
        ),
    ];
    let mut rows = Vec::new();
    for (arguments, expected) in cases {
        let actual = answer(&client, "git_log", arguments.clone()).await;
        rows.push((format!("git_log {arguments}"), actual, expected.to_string()));
    }
    assert_all(&rows);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_blame_answers_byte_for_byte() {
    let (_dir, client) = dated().await;
    let cases = [
        (
            json!({ "path": "src/lib.rs" }),
            r#"{"hunks":["1 3f38556b6d45","2 0c2fe19c38a2","3-7 3f38556b6d45"],"commits":{"3f38556b6d45":{"author":"t","time":1704067200,"summary":"init"},"0c2fe19c38a2":{"author":"t","time":1704153600,"summary":"tune alpha"}},"elapsed_us":0}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "line": 2, "end_line": 6 }),
            r#"{"hunks":["2 0c2fe19c38a2","3-6 3f38556b6d45"],"commits":{"0c2fe19c38a2":{"author":"t","time":1704153600,"summary":"tune alpha"},"3f38556b6d45":{"author":"t","time":1704067200,"summary":"init"}},"elapsed_us":0}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "symbol": "alpha" }),
            r#"{"line":1,"end_line":3,"hunks":["1 3f38556b6d45","2 0c2fe19c38a2","3 3f38556b6d45"],"commits":{"3f38556b6d45":{"author":"t","time":1704067200,"summary":"init"},"0c2fe19c38a2":{"author":"t","time":1704153600,"summary":"tune alpha"}},"elapsed_us":0}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "symbol": "beta", "rev": "HEAD~2" }),
            r#"{"line":5,"end_line":7,"hunks":["5-7 3f38556b6d45"],"commits":{"3f38556b6d45":{"author":"t","time":1704067200,"summary":"init"}},"elapsed_us":0}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "limit": 1 }),
            r#"{"hunks":["1 3f38556b6d45"],"commits":{"3f38556b6d45":{"author":"t","time":1704067200,"summary":"init"}},"next_cursor":"55dbd757.kgHOxI4yyw","elapsed_us":0}"#,
        ),
    ];
    let mut rows = Vec::new();
    for (arguments, expected) in cases {
        let actual = answer(&client, "git_blame", arguments.clone()).await;
        rows.push((format!("git_blame {arguments}"), actual, expected.to_string()));
    }
    assert_all(&rows);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_diff_answers_byte_for_byte() {
    let (dir, client) = dated().await;
    let mut rows = Vec::new();
    let clean = answer(&client, "git_diff", json!({})).await;
    // The text an agent reads is TOON (ADR-0053); the rows below pin its JSON.
    let raw = call_raw(&client, "git_diff", json!({})).await;
    assert_eq!(text_of(&raw), "is_clean: true");
    rows.push((
        "git_diff {} (clean)".to_string(),
        clean,
        r#"{"is_clean":true}"#.to_string(),
    ));

    std::fs::write(dir.path().join("src/lib.rs"), LIB_V2.replace("2\n}", "20\n}")).unwrap();
    std::fs::write(dir.path().join("notes/new.txt"), "new\n").unwrap();
    call_until(&client, "git_diff", json!({}), |status| status["is_clean"] == false).await;
    let cases = [
        (
            json!({}),
            r#"{"modified":["src/lib.rs"],"untracked":["notes/new.txt"],"is_clean":false}"#,
        ),
        (
            json!({ "path": "notes/" }),
            r#"{"untracked":["notes/new.txt"],"path":"notes/","is_clean":false}"#,
        ),
        (
            json!({ "path": "src/lib.rs" }),
            r#"{"path":"src/lib.rs","from":"c48e32cbf7dde9e9c1a4ee2a1decb1560000d2d6","to":"working tree","hunks":[{"old_line_start":6,"old_line_count":1,"new_line_start":6,"new_line_count":1,"text":"-    2\n+    20\n"}]}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "from": "HEAD~2", "to": "HEAD~1" }),
            r#"{"path":"src/lib.rs","from":"3f38556b6d45ba5d791d423ebd10c305c5cc37e3","to":"0c2fe19c38a28e34c3b8c415828fb9f16d695dad","hunks":[{"old_line_start":2,"old_line_count":1,"new_line_start":2,"new_line_count":1,"text":"-    1\n+    10\n"}]}"#,
        ),
        (
            json!({ "path": "src/gamma.rs", "from": "HEAD~1" }),
            r#"{"path":"src/gamma.rs","from":"0c2fe19c38a28e34c3b8c415828fb9f16d695dad","to":"working tree","present_at_from":false,"hunks":[{"old_line_start":1,"old_line_count":0,"new_line_start":1,"new_line_count":1,"text":"pub fn gamma() {}\n"}]}"#,
        ),
        (
            json!({ "path": "src/lib.rs", "structural": true, "from": "HEAD~2" }),
            r#"{"path":"src/lib.rs","rev":"3f38556b6d45ba5d791d423ebd10c305c5cc37e3","added":[],"removed":[],"common":2}"#,
        ),
        (
            json!({ "path": "src/gamma.rs", "structural": true, "from": "HEAD~1" }),
            r#"{"path":"src/gamma.rs","rev":"0c2fe19c38a28e34c3b8c415828fb9f16d695dad","added":[{"name":"gamma","kind":"function"}],"removed":[],"common":0,"note":"path absent at HEAD~1; entire file treated as added"}"#,
        ),
    ];
    for (arguments, expected) in cases {
        let actual = answer(&client, "git_diff", arguments.clone()).await;
        rows.push((format!("git_diff {arguments}"), actual, expected.to_string()));
    }
    assert_all(&rows);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_git_refusal_keeps_its_exact_words() {
    let (_dir, client) = dated().await;
    let cases: [(&'static str, Value, &str); 37] = [
        (
            "git_log",
            json!({ "rev": "HEAD", "path": "src/lib.rs" }),
            r#"`git_log`: `rev` shows one commit and combines with no other filter; accepted shapes: {} (recent commits), {path} (commits touching a file, or a directory when it ends with `/`), {query} and/or {author} (search messages / authors), {path, symbol} (when a symbol's body changed; add `line` when several there share the name, or pass a `symbol_id` as `symbol` alone), {rev} (one commit in full); `limit`, `cursor` and `max_tokens` page every list"#,
        ),
        (
            "git_log",
            json!({ "rev": "HEAD", "limit": 1 }),
            r#"`git_log`: `rev` shows one commit and takes no `limit` or `cursor`; accepted shapes: {} (recent commits), {path} (commits touching a file, or a directory when it ends with `/`), {query} and/or {author} (search messages / authors), {path, symbol} (when a symbol's body changed; add `line` when several there share the name, or pass a `symbol_id` as `symbol` alone), {rev} (one commit in full); `limit`, `cursor` and `max_tokens` page every list"#,
        ),
        (
            "git_log",
            json!({ "symbol": "alpha" }),
            r#"`git_log`: `symbol` needs the `path` of the file defining it; accepted shapes: {} (recent commits), {path} (commits touching a file, or a directory when it ends with `/`), {query} and/or {author} (search messages / authors), {path, symbol} (when a symbol's body changed; add `line` when several there share the name, or pass a `symbol_id` as `symbol` alone), {rev} (one commit in full); `limit`, `cursor` and `max_tokens` page every list"#,
        ),
        (
            "git_log",
            json!({ "symbol": "alpha", "path": "src/lib.rs", "query": "x" }),
            r#"`git_log`: `symbol` history does not combine with `query` or `author`; accepted shapes: {} (recent commits), {path} (commits touching a file, or a directory when it ends with `/`), {query} and/or {author} (search messages / authors), {path, symbol} (when a symbol's body changed; add `line` when several there share the name, or pass a `symbol_id` as `symbol` alone), {rev} (one commit in full); `limit`, `cursor` and `max_tokens` page every list"#,
        ),
        (
            "git_log",
            json!({ "line": 3 }),
            r#"`git_log`: `line` picks one definition of `symbol` and needs it; accepted shapes: {} (recent commits), {path} (commits touching a file, or a directory when it ends with `/`), {query} and/or {author} (search messages / authors), {path, symbol} (when a symbol's body changed; add `line` when several there share the name, or pass a `symbol_id` as `symbol` alone), {rev} (one commit in full); `limit`, `cursor` and `max_tokens` page every list"#,
        ),
        (
            "git_log",
            json!({ "since": "2025-01-01" }),
            r#"`git_log`: `since` and `until` bound a `query` / `author` search; accepted shapes: {} (recent commits), {path} (commits touching a file, or a directory when it ends with `/`), {query} and/or {author} (search messages / authors), {path, symbol} (when a symbol's body changed; add `line` when several there share the name, or pass a `symbol_id` as `symbol` alone), {rev} (one commit in full); `limit`, `cursor` and `max_tokens` page every list"#,
        ),
        (
            "git_log",
            json!({ "rev": "nope" }),
            r#"`git_log`: cannot resolve `nope`; pass a commit, branch or tag"#,
        ),
        (
            "git_log",
            json!({ "rev": "HEAD^{tree}" }),
            r#"`git_log`: `HEAD^{tree}` is not a commit"#,
        ),
        (
            "git_log",
            json!({ "path": "missing.rs" }),
            r#"`git_log`: no commit reachable from HEAD touches `missing.rs` and no such file exists. `path` is a repo-relative file path, or a directory when it ends with `/`; locate it with `find_files`."#,
        ),
        (
            "git_log",
            json!({ "path": "missing/" }),
            r#"`git_log`: no commit reachable from HEAD touches `missing/` and no such directory exists. `path` is a repo-relative file path, or a directory when it ends with `/`; locate it with `find_files`."#,
        ),
        (
            "git_log",
            json!({ "path": "src/lib.rs", "symbol": "nope" }),
            r#"`git_log`: no symbol `nope` in `src/lib.rs`; it defines: alpha (lines 1-3), beta (lines 5-7)"#,
        ),
        (
            "git_log",
            json!({ "path": "notes/readme.txt", "symbol": "x" }),
            r#"`git_log`: no symbol `x` in `notes/readme.txt`; the file has no such symbols"#,
        ),
        (
            "git_log",
            json!({ "limit": 0 }),
            r#"`git_log`: `limit` must be at least 1; omit it for the default page size."#,
        ),
        (
            "git_log",
            json!({ "cursor": "not-bound" }),
            r#"`git_log`: this cursor belongs to a different query. A cursor continues only the call that returned it, with the same arguments apart from `limit` and `max_tokens`. Call again without `cursor`."#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "line": 0 }),
            r#"`git_blame`: lines are 1-based; accepted shapes: {path} (whole file), {path, line, end_line} (a 1-based inclusive span; `end_line` defaults to `line`), {path, symbol} (one symbol's lines; add `line` when several share the name); `rev` picks the revision"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "symbol": "alpha", "end_line": 2 }),
            r#"`git_blame`: `end_line` applies only to a line span; with `symbol`, `line` picks the definition; accepted shapes: {path} (whole file), {path, line, end_line} (a 1-based inclusive span; `end_line` defaults to `line`), {path, symbol} (one symbol's lines; add `line` when several share the name); `rev` picks the revision"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "line": 3, "end_line": 1 }),
            r#"`git_blame`: `end_line` must be >= `line` (got 3..1); accepted shapes: {path} (whole file), {path, line, end_line} (a 1-based inclusive span; `end_line` defaults to `line`), {path, symbol} (one symbol's lines; add `line` when several share the name); `rev` picks the revision"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "end_line": 2 }),
            r#"`git_blame`: `end_line` needs `line`; accepted shapes: {path} (whole file), {path, line, end_line} (a 1-based inclusive span; `end_line` defaults to `line`), {path, symbol} (one symbol's lines; add `line` when several share the name); `rev` picks the revision"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "line": 99 }),
            r#"`git_blame`: `src/lib.rs` has 7 lines at c48e32cbf7dde9e9c1a4ee2a1decb1560000d2d6; line 99 is out of range"#,
        ),
        (
            "git_blame",
            json!({ "path": "missing.rs", "line": 1 }),
            r#"`git_blame`: no file `missing.rs` at `c48e32cbf7dde9e9c1a4ee2a1decb1560000d2d6`"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "rev": "nope" }),
            r#"`git_blame`: cannot resolve revision `nope`; pass a commit, branch or tag"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "symbol": "nope" }),
            r#"`git_blame`: no symbol `nope` in `src/lib.rs` at HEAD; it defines: alpha (lines 1-3), beta (lines 5-7)"#,
        ),
        (
            "git_blame",
            json!({ "path": "notes/readme.txt", "symbol": "x" }),
            r#"`git_blame`: no symbol `x` in `notes/readme.txt` at HEAD; the file has no such symbols"#,
        ),
        (
            "git_blame",
            json!({ "path": "src/gamma.rs", "symbol": "gamma", "rev": "HEAD~2" }),
            r#"`git_blame`: `src/gamma.rs` does not exist at HEAD~2."#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "limit": 0 }),
            r#"`git_blame`: `limit` must be at least 1; omit it for the default page size."#,
        ),
        (
            "git_blame",
            json!({ "path": "src/lib.rs", "cursor": "not-bound" }),
            r#"`git_blame`: this cursor belongs to a different query. A cursor continues only the call that returned it, with the same arguments apart from `limit` and `max_tokens`. Call again without `cursor`."#,
        ),
        (
            "git_diff",
            json!({ "from": "HEAD" }),
            r#"`git_diff`: a diff needs the `path` of one file; accepted shapes: {} (working-tree status), {path} ending in `/` (the status under that directory), {path} (that file's working-tree diff against HEAD), {path, from?, to?} (text diff; `from` defaults to HEAD, `to` to the working tree), {path, structural:true} with optional `from` (symbols added / removed since `from`, default HEAD)"#,
        ),
        (
            "git_diff",
            json!({ "structural": true }),
            r#"`git_diff`: a diff needs the `path` of one file; accepted shapes: {} (working-tree status), {path} ending in `/` (the status under that directory), {path} (that file's working-tree diff against HEAD), {path, from?, to?} (text diff; `from` defaults to HEAD, `to` to the working tree), {path, structural:true} with optional `from` (symbols added / removed since `from`, default HEAD)"#,
        ),
        (
            "git_diff",
            json!({ "path": "src/", "from": "HEAD" }),
            r#"`git_diff`: a directory `path` narrows the working-tree status and takes no `from`, `to` or `structural`; accepted shapes: {} (working-tree status), {path} ending in `/` (the status under that directory), {path} (that file's working-tree diff against HEAD), {path, from?, to?} (text diff; `from` defaults to HEAD, `to` to the working tree), {path, structural:true} with optional `from` (symbols added / removed since `from`, default HEAD)"#,
        ),
        (
            "git_diff",
            json!({ "path": "src" }),
            r#"`git_diff`: `src` is a directory and a diff is of one file. Pass `src/` (with the trailing slash, and no `from`, `to` or `structural`) for the working-tree status under it, the path of a file in it, or use `git_log` with `path: "src/"` for its history."#,
        ),
        (
            "git_diff",
            json!({ "path": "src/lib.rs", "structural": true, "to": "HEAD" }),
            r#"`git_diff`: a structural diff compares `from` against the indexed working tree and takes no `to`; accepted shapes: {} (working-tree status), {path} ending in `/` (the status under that directory), {path} (that file's working-tree diff against HEAD), {path, from?, to?} (text diff; `from` defaults to HEAD, `to` to the working tree), {path, structural:true} with optional `from` (symbols added / removed since `from`, default HEAD)"#,
        ),
        (
            "git_diff",
            json!({ "path": "nope/" }),
            r#"`git_diff`: no directory `nope/` exists and no changed path is under it. `path` is repo-relative; a directory ends with `/`. Locate it with `find_files`."#,
        ),
        (
            "git_diff",
            json!({ "path": "src/lib.rs", "from": "nope" }),
            r#"`git_diff`: cannot resolve revision `nope`; pass a commit, branch or tag"#,
        ),
        (
            "git_diff",
            json!({ "path": "src/lib.rs", "from": "HEAD", "to": "nope" }),
            r#"`git_diff`: cannot resolve revision `nope`; pass a commit, branch or tag"#,
        ),
        (
            "git_diff",
            json!({ "path": "missing.rs" }),
            r#"`git_diff`: `missing.rs` exists neither at `HEAD` nor in the working tree. `path` is a repo-relative file path; locate it with `find_files`."#,
        ),
        (
            "git_diff",
            json!({ "path": "missing.rs", "structural": true }),
            r#"`path` not present in the current view or at `HEAD`: `missing.rs`; locate it with `find_files`"#,
        ),
        (
            "git_diff",
            json!({ "path": "src/lib.rs", "structural": true, "from": "nope" }),
            r#"`git_diff`: cannot resolve revision `nope`; pass a commit, branch or tag"#,
        ),
    ];
    let mut rows = Vec::new();
    for (tool, arguments, expected) in cases {
        let actual = call_err(&client, tool, arguments.clone()).await;
        rows.push((format!("{tool} {arguments}"), actual, expected.to_string()));
    }
    assert_all(&rows);
}

/// A plain directory: every git tool says it needs a repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workspace_without_git_refuses_every_git_tool() {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("lib.rs"), LIB_V1).unwrap();
    super::scan(dir.path());
    let client = super::serve(dir.path()).await;
    let mut rows = Vec::new();
    for (tool, arguments) in [
        ("git_log", json!({})),
        ("git_blame", json!({ "path": "lib.rs" })),
        ("git_diff", json!({})),
        ("git_diff", json!({ "path": "lib.rs" })),
    ] {
        let actual = call_err(&client, tool, arguments.clone()).await;
        rows.push((
            format!("{tool} {arguments}"),
            actual,
            "this tool requires `basemind serve` to be run inside a git repository".to_string(),
        ));
    }
    assert_all(&rows);
}

/// `basemind --json git <args>` over `root`: its JSON compacted with the per-run `elapsed_us` and
/// `startup_us` removed, or the `Error:` it printed.
fn cli(root: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .arg("--root")
        .arg(root)
        .arg("--json")
        .arg("git")
        .args(args)
        // A daemon the first command spawned would build the history index under the later ones,
        // so their answers would stop being the live walks the goldens record.
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .output()
        .expect("run basemind");
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let at = stderr
            .find("Error: ")
            .unwrap_or_else(|| panic!("no error printed: {stderr}"));
        return stderr[at..].trim_end().to_string();
    }
    let mut value: Value = serde_json::from_slice(&out.stdout).expect("JSON on stdout");
    let object = value.as_object_mut().expect("an object");
    object.remove("elapsed_us");
    object.remove("startup_us");
    value.to_string()
}

/// The two git commands with no MCP tool: `churn` and `by-path`.
#[test]
fn git_churn_and_by_path_print_byte_for_byte() {
    let dir = dated_repo();
    super::scan(dir.path());
    let cases: [(&[&str], &str); 9] = [
        (
            &["churn"],
            r#"{"window_inspected":200,"total_files_changed":3,"files":[{"path":"src/lib.rs","commits_touching":2,"added":1,"modified":1,"deleted":0,"lines_changed":2,"ownership":{"top_author":"t@e.x","top_share":100,"bus_factor":1}},{"path":"notes/readme.txt","commits_touching":1,"added":1,"modified":0,"deleted":0,"lines_changed":0,"ownership":{"top_author":"t@e.x","top_share":100,"bus_factor":1}},{"path":"src/gamma.rs","commits_touching":1,"added":1,"modified":0,"deleted":0,"lines_changed":1,"ownership":{"top_author":"t@e.x","top_share":100,"bus_factor":1}}],"partial":true}"#,
        ),
        (
            &["churn", "--window", "2", "--top-k", "1"],
            r#"{"window_inspected":2,"total_files_changed":2,"files":[{"path":"src/gamma.rs","commits_touching":1,"added":1,"modified":0,"deleted":0,"lines_changed":1,"ownership":{"top_author":"t@e.x","top_share":100,"bus_factor":1}}],"partial":true}"#,
        ),
        (
            &["churn", "--sort", "lines", "--top-k", "2"],
            r#"{"window_inspected":200,"total_files_changed":3,"files":[{"path":"src/lib.rs","commits_touching":2,"added":1,"modified":1,"deleted":0,"lines_changed":2,"ownership":{"top_author":"t@e.x","top_share":100,"bus_factor":1}},{"path":"src/gamma.rs","commits_touching":1,"added":1,"modified":0,"deleted":0,"lines_changed":1,"ownership":{"top_author":"t@e.x","top_share":100,"bus_factor":1}}],"partial":true}"#,
        ),
        (
            &["churn", "--sort", "size"],
            r#"Error: `basemind git churn`: `--sort` must be `commits` or `lines`, not `size`"#,
        ),
        (
            &["by-path", "^src/"],
            r#"{"window_inspected":3,"commits_reached":3,"commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"},{"sha":"0c2fe19c38a2","author":"t","date":"2024-01-02","subject":"tune alpha"},{"sha":"3f38556b6d45","author":"t","date":"2024-01-01","subject":"init"}]}"#,
        ),
        (
            &["by-path", "^src/", "--window", "1"],
            r#"{"window_inspected":1,"commits_reached":1,"truncated":true,"truncated_reason":"span_limit","commits":[{"sha":"c48e32cbf7dd","author":"t","date":"2024-01-03","subject":"add gamma"}],"next_cursor":"ks-AAAAAAAAAAc7EjjLL"}"#,
        ),
        (
            &["by-path", "^src/", "--limit", "0"],
            r#"Error: `basemind git by-path`: `--limit` must be at least 1; omit it for the default page size."#,
        ),
        (
            &["by-path", "^src/", "--window", "0"],
            r#"Error: `basemind git by-path`: `--window` must be at least 1; omit it for the default of 200 commits."#,
        ),
        (
            &["by-path", "("],
            r#"Error: `basemind git by-path`: invalid regex: regex parse error:
    (
    ^
error: unclosed group"#,
        ),
    ];
    let mut rows = Vec::new();
    for (args, expected) in cases {
        rows.push((format!("git {args:?}"), cli(dir.path(), args), expected.to_string()));
    }
    assert_all(&rows);
}

/// `git rev-parse HEAD` in `repo`.
#[cfg(unix)]
fn head_of(repo: &Path) -> String {
    let out = basemind::testing::git_command()
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .expect("git in PATH");
    String::from_utf8(out.stdout).expect("utf8").trim().to_string()
}

/// A repository holding a submodule `vendor/dep` (two commits in it, the first one recorded), a
/// tracked symlink `link` to `src/lib.rs` and a tracked directory `src`.
#[cfg(unix)]
fn special_paths_repo() -> (TempDir, TempDir, String, String) {
    let dir = dated_repo();
    let root = dir.path();
    let dep = tempfile::tempdir().expect("tempdir");
    let dep_root = dep.path();
    git_at(dep_root, "2024-02-01T00:00:00Z", &["init", "-q", "-b", "main"]);
    git_at(dep_root, "2024-02-01T00:00:00Z", &["config", "commit.gpgsign", "false"]);
    std::fs::write(dep_root.join("dep.txt"), "one\n").unwrap();
    commit(dep_root, "2024-02-01T00:00:00Z", "dep one");
    let first = head_of(dep_root);
    git_at(
        root,
        "2024-02-02T00:00:00Z",
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            dep_root.to_str().unwrap(),
            "vendor/dep",
        ],
    );
    std::os::unix::fs::symlink("src/lib.rs", root.join("link")).unwrap();
    commit(root, "2024-02-02T00:00:00Z", "add submodule and link");
    std::fs::write(dep_root.join("dep.txt"), "two\n").unwrap();
    commit(dep_root, "2024-02-03T00:00:00Z", "dep two");
    let second = head_of(dep_root);
    git_at(
        &root.join("vendor/dep"),
        "2024-02-03T00:00:00Z",
        &["-c", "protocol.file.allow=always", "pull", "-q", "origin", "main"],
    );
    assert_eq!(head_of(&root.join("vendor/dep")), second);
    commit(root, "2024-02-03T00:00:00Z", "bump submodule");
    (dir, dep, first, second)
}

/// A submodule is a gitlink: its diff is the two commit ids, as `git diff` prints them, not an
/// internal error for an object the superproject does not hold.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_diff_of_a_submodule_reports_the_commit_ids() {
    let (dir, _dep, first, second) = special_paths_repo();
    let (_dir, client) = serve_synced(dir).await;
    let diff = call(
        &client,
        "git_diff",
        json!({ "path": "vendor/dep", "from": "HEAD~1", "to": "HEAD" }),
    )
    .await;
    let text = diff["hunks"][0]["text"].as_str().unwrap_or_default().to_string();
    assert!(
        text.contains(&format!("-Subproject commit {first}")) && text.contains(&format!("+Subproject commit {second}")),
        "{diff}"
    );
    let worktree = call(&client, "git_diff", json!({ "path": "vendor/dep", "from": "HEAD~1" })).await;
    let text = worktree["hunks"][0]["text"].as_str().unwrap_or_default().to_string();
    assert!(
        text.contains(&format!("-Subproject commit {first}")) && text.contains(&format!("+Subproject commit {second}")),
        "{worktree}"
    );
}

/// A tracked symlink diffs its link text, never the file it points to.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_diff_of_a_symlink_diffs_the_link_text() {
    let (dir, _dep, _first, _second) = special_paths_repo();
    let root = dir.path().to_path_buf();
    let (_dir, client) = serve_synced(dir).await;
    let clean = call(&client, "git_diff", json!({ "path": "link" })).await;
    assert_eq!(clean["hunks"], json!([]), "an untouched link is unchanged: {clean}");

    std::fs::remove_file(root.join("link")).unwrap();
    std::os::unix::fs::symlink("src/gamma.rs", root.join("link")).unwrap();
    let diff = call(&client, "git_diff", json!({ "path": "link" })).await;
    let text = diff["hunks"][0]["text"].as_str().unwrap_or_default().to_string();
    assert!(text.contains("-src/lib.rs") && text.contains("+src/gamma.rs"), "{diff}");
    assert!(!text.contains("gamma()"), "the pointed-to file is not read: {diff}");

    let between = call(
        &client,
        "git_diff",
        json!({ "path": "link", "from": "HEAD~2", "to": "HEAD" }),
    )
    .await;
    assert_eq!(between["present_at_from"], false, "{between}");
}

/// A directory is refused as an invalid argument that names `git_log` for its history.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_diff_of_a_directory_points_to_git_log() {
    let (dir, _dep, _first, _second) = special_paths_repo();
    let (_dir, client) = serve_synced(dir).await;
    for args in [
        json!({ "path": "src" }),
        json!({ "path": "src", "from": "HEAD~1", "to": "HEAD" }),
    ] {
        let message = call_err(&client, "git_diff", args).await;
        assert!(
            message.contains("is a directory") && message.contains("git_log"),
            "{message}"
        );
    }
}
