//! End-to-end smoke test for the in-process `basemind` CLI tool surface.
//!
//! Builds a tiny throwaway git repo, scans it with the built binary, then runs a
//! representative slice of tool subcommands across groups. For each it asserts:
//! - `--json` output parses as JSON and carries the same top-level fields the MCP
//!   Response struct produces (proving the CLI runs the identical tool code).
//! - human output (no `--json`) is non-empty and contains an expected substring.
//!
//! Tests are independent + idempotent: each builds its own tempdir and cleans up
//! on drop. Mirrors the fixture style of `tests/mcp_smoke.rs` / `tests/scan_smoke.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

/// Path to the freshly built `basemind` binary (cargo sets `CARGO_BIN_EXE_<name>`).
fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_basemind")
}

fn git(repo: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A comms directory of this test process alone, so no daemon of the machine (or one a test left
/// behind) can answer a command the test means to run in process.
fn comms_dir() -> PathBuf {
    std::env::temp_dir().join(format!("bm-cs-{}", std::process::id()))
}

/// Build a tiny repo with a couple of Rust files and an initial commit, then scan it.
fn build_and_scan() -> TempDir {
    build_and_scan_with_outline(b"pub fn alpha() {}\npub struct Beta { x: i32 }\n")
}

fn build_and_scan_with_outline(outline_source: &[u8]) -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("a.rs"), outline_source).unwrap();
    std::fs::write(root.join("c.rs"), b"pub fn caller() { alpha(); alpha(); }\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    let status = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env("BASEMIND_COMMS_DIR", comms_dir())
        .args(["--root", root.to_str().unwrap(), "scan", "--quiet"])
        .status()
        .expect("run basemind scan");
    assert!(status.success(), "basemind scan failed");
    dir
}

/// Run `basemind --root <root> [extra args...]` and return (stdout, success).
fn run(root: &Path, args: &[&str]) -> (String, bool) {
    let mut full = vec!["--root", root.to_str().unwrap()];
    full.extend_from_slice(args);
    let output = Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env("BASEMIND_COMMS_DIR", comms_dir())
        .args(&full)
        .output()
        .expect("run basemind");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.success(),
    )
}

/// Assert that a `--json` invocation parses and every named field is present.
fn assert_json_fields(root: &Path, args: &[&str], fields: &[&str]) -> Value {
    let mut json_args = vec!["--json"];
    json_args.extend_from_slice(args);
    let (stdout, ok) = run(root, &json_args);
    assert!(ok, "command {args:?} exited non-zero; stdout: {stdout}");
    let value: Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{args:?} not JSON: {e}\n{stdout}"));
    for field in fields {
        assert!(
            value.get(field).is_some(),
            "{args:?} JSON missing field `{field}`; got: {value}"
        );
    }
    value
}

/// Assert that a human (non-`--json`) invocation produces non-empty output
/// containing `needle`.
fn assert_human_contains(root: &Path, args: &[&str], needle: &str) {
    let (stdout, ok) = run(root, args);
    assert!(ok, "command {args:?} exited non-zero; stdout: {stdout}");
    assert!(!stdout.trim().is_empty(), "{args:?} produced empty output");
    assert!(
        stdout.contains(needle),
        "{args:?} output missing {needle:?}; got: {stdout}"
    );
}

#[test]
fn code_outline_reports_symbols() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(
        root,
        &["code", "outline", "a.rs"],
        &["path", "language", "total", "symbols"],
    );
    let symbols = v["symbols"].as_array().expect("symbols array");
    assert_eq!(symbols.len(), 2, "expected alpha + Beta");
    let line_of = |name: &str| {
        symbols
            .iter()
            .find(|symbol| symbol["name"] == name)
            .unwrap_or_else(|| panic!("no symbol `{name}` in {v}"))["line"]
            .clone()
    };
    assert_eq!(line_of("alpha"), 1, "outline lines are 1-based");
    assert_eq!(line_of("Beta"), 2);
    assert_human_contains(root, &["code", "outline", "a.rs"], "alpha");
}

#[test]
fn code_symbols_finds_symbol() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(root, &["code", "symbols", "alpha"], &["results"]);
    assert_eq!(v["results"], serde_json::json!(["a.rs:1: pub fn alpha()"]), "{v}");
    assert!(v.get("truncated").is_none(), "a false `truncated` is left out: {v}");
    assert_human_contains(root, &["code", "symbols", "alpha"], "alpha");
}

#[test]
fn code_references_finds_call_sites() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(root, &["code", "references", "alpha"], &["total", "hits"]);
    assert_eq!(
        v["hits"]["c.rs"].as_array().map(Vec::len),
        Some(2),
        "hits listed under their file: {v}"
    );
    assert_eq!(v["total"], 2, "alpha is called twice in c.rs");
    assert_human_contains(root, &["code", "references", "alpha"], "c.rs");
}

#[test]
fn admin_status_reports_file_count() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(
        root,
        &["status"],
        &["file_count", "total_size_bytes", "languages", "schema_version"],
    );
    assert_eq!(v["file_count"], 2);
    assert_human_contains(root, &["status"], "file_count");
}

#[test]
fn code_files_enumerates() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(root, &["code", "files"], &["files"]);
    assert_eq!(v["files"].as_array().map(Vec::len), Some(2), "{v}");
    assert!(v.get("total").is_none(), "no `next_cursor`, so no count: {v}");
    assert_human_contains(root, &["code", "files"], "a.rs");
}

#[test]
fn git_status_is_clean() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(root, &["git", "status"], &["is_clean"]);
    assert_eq!(v["is_clean"], true, "repo should be clean after commit");
    for list in ["staged_added", "modified", "untracked"] {
        assert!(v.get(list).is_none(), "an empty `{list}` is left out: {v}");
    }
    assert_human_contains(root, &["git", "status"], "is_clean");
}

#[test]
fn git_search_finds_commit_by_author() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(root, &["git", "log", "--author", "t"], &["commits"]);
    let commits = v["commits"].as_array().expect("commits array");
    assert_eq!(commits.len(), 1, "author search should find the one commit");
    assert_human_contains(root, &["git", "search", "init"], "init");
}

#[test]
fn rescan_without_paths_reindexes_a_new_file() {
    let dir = build_and_scan();
    let root = dir.path();
    std::fs::write(root.join("d.rs"), b"pub fn delta() {}\n").unwrap();

    let (stdout, ok) = run(root, &["rescan", "--quiet"]);
    assert!(ok, "rescan exited non-zero; stdout: {stdout}");

    let search = assert_json_fields(root, &["code", "symbols", "delta"], &["results"]);
    assert_eq!(
        search["results"],
        serde_json::json!(["d.rs:1: pub fn delta()"]),
        "a rescan with no path must index the new symbol"
    );
    let status = assert_json_fields(root, &["status"], &["file_count"]);
    assert_eq!(status["file_count"], 3, "a rescan with no path must index the new file");
}

#[test]
fn rescan_scoped_path_reindexes_only_that_path() {
    let dir = build_and_scan();
    let root = dir.path();
    std::fs::write(root.join("d.rs"), b"pub fn delta() {}\n").unwrap();

    let (stdout, ok) = run(root, &["rescan", "d.rs", "--quiet"]);
    assert!(ok, "scoped rescan exited non-zero; stdout: {stdout}");

    let search = assert_json_fields(root, &["code", "symbols", "delta"], &["results"]);
    assert_eq!(
        search["results"],
        serde_json::json!(["d.rs:1: pub fn delta()"]),
        "scoped rescan must index the named path"
    );
}

#[test]
fn cache_stats_reports_blob_accounting() {
    let dir = build_and_scan();
    let root = dir.path();
    let v = assert_json_fields(
        root,
        &["cache", "stats"],
        &[
            "blobs_bytes",
            "blob_count",
            "orphan_blob_count",
            "git_history_bytes",
            "total_bytes",
            "other_bytes",
            "blob_accounting_ok",
        ],
    );
    assert!(v["blob_count"].as_u64().unwrap() >= 2, "at least one blob per file");
    let u = |k: &str| v[k].as_u64().unwrap_or_default();
    let component_sum = u("blobs_bytes")
        + u("views_bytes")
        + u("group_index_bytes")
        + u("lance_bytes")
        + u("git_cache_bytes")
        + u("telemetry_bytes")
        + u("git_history_bytes");
    assert_eq!(
        u("total_bytes"),
        component_sum + u("other_bytes"),
        "total_bytes must reconcile to components + other"
    );
    assert_human_contains(root, &["cache", "stats"], "blob_count");
}

/// `[cache] budget_mb` in the user settings file sets the budget `cache stats` checks against the
/// disk, and a set `BASEMIND_CACHE_BUDGET_MB` wins over it. The settings live under the
/// `test-support` stand-in for the account's home directory.
#[cfg(unix)]
#[test]
fn cache_stats_warns_of_a_user_settings_budget_the_disk_cannot_hold() {
    let dir = build_and_scan();
    let home = tempfile::tempdir().expect("home");
    let config_dir = if cfg!(target_os = "macos") {
        home.path().join("Library").join("Application Support")
    } else {
        home.path().join(".config")
    }
    .join("basemind");
    std::fs::create_dir_all(&config_dir).expect("mk config dir");
    std::fs::write(config_dir.join("settings.toml"), "[cache]\nbudget_mb = 1000000000000\n").expect("write settings");
    let stats = |budget_variable: Option<&str>| -> Value {
        let mut command = Command::new(bin());
        command
            .args(["--root", dir.path().to_str().unwrap(), "--json", "cache", "stats"])
            .env("BASEMIND_TEST_ACCOUNT_HOME", home.path())
            .env_remove("BASEMIND_CACHE_BUDGET_MB");
        if let Some(value) = budget_variable {
            command.env("BASEMIND_CACHE_BUDGET_MB", value);
        }
        let output = command.output().expect("run basemind cache stats");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("cache stats JSON")
    };

    let warning = stats(None)["budget_warning"].as_str().unwrap_or_default().to_owned();
    assert!(
        warning.starts_with("the cache budget of 1000000000000 MiB exceeds the "),
        "the settings budget is checked: {warning:?}"
    );
    assert_eq!(
        stats(Some("1")).get("budget_warning"),
        None,
        "the variable wins, and 1 MiB fits the disk"
    );
}

/// A refused command prints its message, never a backtrace, even with `RUST_BACKTRACE=1` set (as CI
/// sets it): anyhow captures one then, and `{:?}` would print it after the error.
#[test]
fn a_refusal_prints_no_backtrace_under_rust_backtrace() {
    let dir = build_and_scan();
    let output = Command::new(bin())
        .args([
            "--root",
            dir.path().to_str().unwrap(),
            "git",
            "by-path",
            "a",
            "--limit",
            "0",
        ])
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .output()
        .expect("run basemind");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "limit 0 is refused: {stderr}");
    assert!(!stderr.contains("Stack backtrace"), "{stderr}");
    assert!(
        stderr.trim_end().ends_with(
            "Error: `basemind git by-path`: `--limit` must be at least 1; omit it for the default page size."
        ),
        "{stderr}"
    );
}

/// A command run from a directory that was removed under it (a deleted worktree) fails with an
/// error naming the directory read, not a panic.
#[cfg(unix)]
#[test]
fn a_removed_working_directory_is_an_error_not_a_panic() {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let gone = dir.path().join("gone");
    std::fs::create_dir(&gone).expect("create the doomed directory");
    let output = Command::new("sh")
        .args(["-c", r#"cd "$1" && rmdir "$1" && exec "$2" status"#, "sh"])
        .arg(&gone)
        .arg(bin())
        .output()
        .expect("run basemind from a removed directory");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!gone.exists(), "the working directory was not removed");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(
        stderr.trim_end().ends_with(
            "Error: read the current directory (pass --root to name the repository)\n\nCaused by:\n    \
             No such file or directory (os error 2)"
        ),
        "{stderr}"
    );
}

/// A caller-supplied workspace and group id name the workspace a CLI command opens: `status`
/// reports the ids and the id's cache directory rather than the root-derived one, so the default
/// workspace the scan wrote is a different index. Without the flags the root-derived key is
/// unchanged.
#[test]
fn a_caller_supplied_id_names_the_workspace_a_cli_command_opens() {
    let dir = build_and_scan();
    let root = dir.path();
    let (stdout, ok) = run(
        root,
        &[
            "--workspace-id",
            "issued-ws",
            "--group-id",
            "issued-group",
            "--json",
            "status",
        ],
    );
    assert!(ok, "status under an id exited non-zero; stdout: {stdout}");
    let named: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("status not JSON: {e}\n{stdout}"));
    assert_eq!(named["workspace_id"], "issued-ws");
    assert_eq!(named["group_id"], "issued-group");
    let cache_dir = named["cache_dir"].as_str().expect("cache_dir");
    assert!(
        cache_dir.replace('\\', "/").ends_with("/workspaces/issued-ws"),
        "the command opened the id's cache directory: {cache_dir}"
    );

    let (default_stdout, ok) = run(root, &["--json", "status"]);
    assert!(ok, "default status exited non-zero; stdout: {default_stdout}");
    let default: Value = serde_json::from_str(default_stdout.trim())
        .unwrap_or_else(|e| panic!("status not JSON: {e}\n{default_stdout}"));
    assert_ne!(
        default["cache_dir"], named["cache_dir"],
        "the root-derived workspace and the id workspace are disjoint"
    );
    assert!(
        default["file_count"].as_u64().is_some_and(|count| count > 0),
        "the scan wrote the root-derived workspace: {default}"
    );
    assert_eq!(named["file_count"], 0, "the id workspace holds no index of its own yet");
}

/// `basemind scan` under a caller-supplied id opens and writes that workspace, not the
/// root-derived one: a second pass with the same id finds the files unchanged, and a default
/// `status` still sees an empty workspace of its own.
#[test]
fn a_scan_under_a_caller_supplied_id_indexes_that_workspace_only() {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("a.rs"), b"pub fn imported_alpha() {}\n").unwrap();
    std::fs::write(root.join("b.rs"), b"pub fn imported_beta() {}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    // Age the sources out of the scanner's racy-mtime window so the second pass is a clean skip.
    for name in ["a.rs", "b.rs"] {
        std::fs::File::options()
            .write(true)
            .open(root.join(name))
            .and_then(|file| file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)))
            .expect("age source");
    }

    // The background embed worker would open the same store in another process; keep the
    // assertions about the scan itself deterministic.
    let scan = |extra: &[&str]| {
        let mut full = vec![
            "--root",
            root.to_str().unwrap(),
            "--workspace-id",
            "imported-ws",
            "--group-id",
        ];
        full.push("imported-group");
        full.push("--json");
        full.extend_from_slice(extra);
        Command::new(bin())
            .env("BASEMIND_NO_AUTOSPAWN", "1")
            .env("BASEMIND_COMMS_DIR", comms_dir())
            .args(&full)
            .env("BASEMIND_EMBED_BACKGROUND", "false")
            .output()
            .expect("run basemind scan")
    };
    let first = scan(&["scan"]);
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let first: Value = serde_json::from_slice(&first.stdout).expect("scan JSON");
    assert_eq!(first["updated"], 2, "{first}");

    let cache = basemind::store::workspace_cache_dir_of(
        &basemind::workspace_id::WorkspaceId::new("imported-ws").expect("workspace id"),
    );
    assert!(
        cache.join("views/working/index.msgpack").is_file(),
        "the scan wrote the id's cache: {}",
        cache.display()
    );

    let second = scan(&["scan"]);
    assert!(second.status.success(), "{}", String::from_utf8_lossy(&second.stderr));
    let second: Value = serde_json::from_slice(&second.stdout).expect("scan JSON");
    assert_eq!(second["updated"], 0, "the same id serves the revisit: {second}");
    assert_eq!(second["skipped_unchanged"], 2, "{second}");

    let default_cache = basemind::store::workspace_cache_dir(root);
    assert_ne!(default_cache, cache);
    let (status, ok) = run(root, &["--json", "status"]);
    assert!(ok, "default status exited non-zero; stdout: {status}");
    let status: Value = serde_json::from_str(status.trim()).expect("status JSON");
    assert_eq!(status["workspace_id"], basemind::store::workspace_key(root));
    assert_eq!(status["file_count"], 0, "no default scan ran: {status}");

    let (named, ok) = run(root, &["--workspace-id", "imported-ws", "--json", "status"]);
    assert!(ok, "id status exited non-zero; stdout: {named}");
    let named: Value = serde_json::from_str(named.trim()).expect("status JSON");
    assert_eq!(named["workspace_id"], "imported-ws");
    assert!(named["file_count"].as_u64().is_some_and(|count| count > 0), "{named}");
}

/// A blob damaged on disk is not repaired by a full scan (an unchanged file is answered from its
/// cache entry after a presence check) but is by a rescan that names the file. The refusal's exact
/// words are pinned at the engine level; here only that it names a rescan.
#[test]
fn a_damaged_blob_is_repaired_by_a_rescan_that_names_the_file() {
    let neighbor = build_and_scan();
    let dir = build_and_scan_with_outline(b"pub fn alpha() {}\npub struct RepairFixture { x: i32 }\n");
    let root = dir.path();
    let (hash, path) = {
        let store = basemind::store::Store::open(root, basemind::store::VIEW_WORKING).expect("open store");
        let hash = store.lookup("a.rs").expect("a.rs indexed").hash_hex.clone();
        let path = store.blob_path_fm_hex(&hash);
        (hash, path)
    };
    // Empty, not half: the first frame is the L1 tier, so a cut past it could still decode.
    assert!(std::fs::metadata(&path).expect("the outline blob exists").len() > 0);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open the blob")
        .set_len(0)
        .expect("empty the blob");

    let neighbor_outline = run_output(neighbor.path(), &["code", "outline", "a.rs"]);
    assert!(
        neighbor_outline.status.success(),
        "the neighboring fixture lost its outline: {}",
        String::from_utf8_lossy(&neighbor_outline.stderr)
    );

    let refused = run_output(root, &["code", "outline", "a.rs"]);
    assert!(!refused.status.success(), "the damaged outline is refused");
    let text = String::from_utf8_lossy(&refused.stderr);
    assert!(text.contains("rescan"), "the refusal names the repair: {text}");

    // A full scan leaves it alone: the file is unchanged, so the scan answers from its cache entry.
    assert!(run_output(root, &["scan", "--quiet"]).status.success());
    assert!(
        !run_output(root, &["code", "outline", "a.rs"]).status.success(),
        "a full scan does not re-read a damaged blob"
    );

    let repaired = run_output(root, &["rescan", "a.rs", "--quiet"]);
    assert!(
        repaired.status.success(),
        "rescan {hash}: {}",
        String::from_utf8_lossy(&repaired.stderr)
    );
    let outline = run_output(root, &["code", "outline", "a.rs"]);
    assert!(outline.status.success(), "{}", String::from_utf8_lossy(&outline.stderr));
    assert!(String::from_utf8_lossy(&outline.stdout).contains("alpha"));
}

/// Run `basemind --root <root> [args...]` one-shot, keeping stdout and stderr.
fn run_output(root: &Path, args: &[&str]) -> std::process::Output {
    let mut full = vec!["--root", root.to_str().unwrap()];
    full.extend_from_slice(args);
    Command::new(bin())
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env("BASEMIND_COMMS_DIR", comms_dir())
        .args(&full)
        .output()
        .expect("run basemind")
}
