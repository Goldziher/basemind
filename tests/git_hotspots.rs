//! `basemind git hotspots` end to end (#134): a repository with dated commits, scanned, then ranked
//! by the one-shot CLI. The window is anchored at HEAD's commit time, so the fixture's dates fix
//! the answer whatever day the test runs.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

/// HEAD's commit time; every other date is days before it.
const HEAD_TIME: i64 = 1_750_000_000;
const DAY: i64 = 86_400;

/// Unix seconds `days` before HEAD.
fn days_before_head(days: i64) -> i64 {
    HEAD_TIME - days * DAY
}

/// Run `git args` in `root` as `email`, with the author date `authored` and the commit date
/// `committed` (unix seconds).
fn git_dated(root: &Path, args: &[&str], email: &str, authored: i64, committed: i64) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", email)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_AUTHOR_DATE", format!("@{authored} +0000"))
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@e.x")
        .env("GIT_COMMITTER_DATE", format!("@{committed} +0000"))
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn git(root: &Path, args: &[&str], email: &str, days: i64) {
    let date = days_before_head(days);
    git_dated(root, args, email, date, date);
}

/// Write `files` and commit them as `email`, authored at `authored` and made at `committed`.
fn commit_dated(root: &Path, files: &[(&str, String)], email: &str, authored: i64, committed: i64) {
    for (path, text) in files {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git_dated(root, &["add", "-A"], email, authored, committed);
    git_dated(root, &["commit", "-qm", "change"], email, authored, committed);
}

fn commit(root: &Path, files: &[(&str, String)], email: &str, days: i64) {
    let date = days_before_head(days);
    commit_dated(root, files, email, date, date);
}

/// A function `name` spanning `lines` lines.
fn function(name: &str, lines: usize) -> String {
    let mut text = format!("pub fn {name}() {{\n");
    for i in 0..lines.saturating_sub(2) {
        text.push_str(&format!("    let _v{i} = {i};\n"));
    }
    text.push_str("}\n");
    text
}

/// `hot.rs` is changed six times by two authors and holds the longest function; `big.rs` is the
/// largest file but changed once; ten one-function files under `sub/` are changed once each;
/// `old.rs` is changed eight times, all before the 30-day window.
fn build_and_scan() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 400);
    git(root, &["config", "commit.gpgsign", "false"], "a@x", 400);
    commit(root, &[("README", "r\n".to_string())], "a@x", 400);
    for round in 0..8 {
        commit(
            root,
            &[("old.rs", function("old", 10 + round))],
            "a@x",
            300 - round as i64,
        );
    }
    for i in 0..10 {
        commit(
            root,
            &[(&format!("sub/s{i}.rs"), function(&format!("s{i}"), 3))],
            "a@x",
            20,
        );
    }
    commit(root, &[("big.rs", "// filler\n".repeat(500))], "a@x", 15);
    // The last round is HEAD, at exactly `HEAD_TIME`.
    for round in 0..6 {
        let email = if round % 2 == 0 { "a@x" } else { "b@x" };
        commit(root, &[("hot.rs", hot_text(round))], email, 5 - round as i64);
    }
    scan(root);
    dir
}

fn scan(root: &Path) {
    let status = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["--root", root.to_str().unwrap(), "scan", "--quiet"])
        .status()
        .expect("run basemind scan");
    assert!(status.success(), "basemind scan failed");
}

/// `hot.rs`'s content in `round`: three functions, the first `50 + round` lines long.
fn hot_text(round: usize) -> String {
    format!(
        "{}{}{}",
        function("long", 50 + round),
        function("short", 3),
        function("other", 4)
    )
}

/// Thirty commits in the 30-day window (ten one-function files under `sub/`, then `hot.rs` twenty
/// times by two authors), a branch of sixty commits to `old.rs` authored 200 days ago but made
/// after them, and HEAD, the merge of that branch, authored a day before it was made.
fn build_merged_branch_and_scan() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 400);
    git(root, &["config", "commit.gpgsign", "false"], "a@x", 400);
    commit(root, &[("README", "r\n".to_string())], "a@x", 400);
    git(root, &["branch", "old"], "a@x", 400);
    for i in 0..10 {
        commit(
            root,
            &[(&format!("sub/s{i}.rs"), function(&format!("s{i}"), 3))],
            "a@x",
            25,
        );
    }
    for round in 0..20 {
        let email = if round % 2 == 0 { "a@x" } else { "b@x" };
        commit(root, &[("hot.rs", hot_text(round))], email, 24 - round as i64);
    }
    git(root, &["checkout", "-q", "old"], "a@x", 3);
    for i in 0..60 {
        commit_dated(
            root,
            &[("old.rs", format!("pub const V: u32 = {i};\n"))],
            "c@x",
            days_before_head(200) + i,
            days_before_head(3) + i,
        );
    }
    git(root, &["checkout", "-q", "-"], "a@x", 3);
    git_dated(
        root,
        &["merge", "-q", "--no-ff", "--no-edit", "old"],
        "a@x",
        days_before_head(1),
        HEAD_TIME,
    );
    scan(root);
    dir
}

fn hotspots(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["--root", root.to_str().unwrap(), "--json", "git", "hotspots"])
        .args(args)
        .output()
        .expect("run basemind git hotspots")
}

fn json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "git hotspots failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&output.stdout)))
}

fn paths(response: &Value) -> Vec<&str> {
    response["files"]
        .as_array()
        .unwrap_or_else(|| panic!("files: {response}"))
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect()
}

#[test]
fn hotspots_rank_the_files_where_change_and_size_coincide() {
    let dir = build_and_scan();
    let root = dir.path();

    let response = json(&hotspots(root, &["--since", "30d"]));
    assert_eq!(response["window_end"], HEAD_TIME, "{response}");
    assert_eq!(response["window_start"], HEAD_TIME - 30 * DAY, "{response}");
    // Ten `sub/` files, big.rs and hot.rs: old.rs changed only before the window.
    assert_eq!(response["files_considered"], 12, "{response}");
    assert_eq!(response["commits"], 17, "{response}");
    assert_eq!(paths(&response), ["hot.rs"], "{response}");
    let hot = &response["files"][0];
    assert_eq!(hot["commits"], 6, "{response}");
    assert_eq!(hot["authors"], 2, "{response}");
    assert_eq!(hot["lines"], 55 + 3 + 4, "{response}");
    assert_eq!(hot["symbols"], 3, "{response}");
    assert_eq!(hot["longest_function"], 55, "{response}");
    assert_eq!(hot["longest_function_at"], "long:1", "{response}");
    let signals: Vec<&str> = hot["signals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert_eq!(
        signals,
        ["commits", "authors", "lines", "symbols", "longest_function"],
        "{response}"
    );
    // big.rs is the largest file but in the top slice of `lines` only.
    assert_eq!(response["thresholds"]["lines"], 62, "{response}");

    // The whole history: old.rs is ranked too, the most changed and with the second longest
    // function, which puts it after hot.rs's five coinciding signals.
    let all = json(&hotspots(root, &["--since", "2y"]));
    assert_eq!(all["files_considered"], 13, "{all}");
    assert_eq!(all["thresholds"]["commits"], 6, "{all}");
    assert_eq!(paths(&all), ["hot.rs", "old.rs"], "{all}");
    assert_eq!(
        all["files"][1]["signals"],
        serde_json::json!(["commits", "longest_function"]),
        "{all}"
    );
    assert!(
        all["notes"]
            .as_array()
            .is_none_or(|notes| notes.iter().all(|note| !note.as_str().unwrap().contains("partial"))),
        "no resolver, so the graph is not partial: {all}"
    );

    // Scoped to `sub/`: one change each, nothing coincides.
    let scoped = json(&hotspots(root, &["--since", "30d", "--path", "sub"]));
    assert_eq!(scoped["files_considered"], 10, "{scoped}");
    assert_eq!(scoped["total"], 0, "{scoped}");

    let refused = hotspots(root, &["--since", "6m"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("`90d`, `12w` or `1y`"), "{stderr}");
}

#[test]
fn the_window_can_end_at_a_revision_or_a_day_instead_of_head() {
    let dir = build_and_scan();
    let root = dir.path();

    let at_head = json(&hotspots(root, &["--since", "30d", "--rev", "HEAD"]));
    assert_eq!(at_head["window_end"], HEAD_TIME, "{at_head}");
    assert_eq!(at_head["commits"], 17, "{at_head}");

    // 2020-01-01 is before every commit of the fixture: the window ends at that day's last second.
    let early = json(&hotspots(root, &["--since", "30d", "--until", "2020-01-01"]));
    assert_eq!(early["window_end"], 1_577_923_199, "{early}");
    assert_eq!(early["commits"], 0, "{early}");
    assert!(
        early["notes"].as_array().is_some_and(|notes| notes
            .iter()
            .any(|note| note.as_str().unwrap().contains("window ends before HEAD"))),
        "{early}"
    );

    let both = hotspots(root, &["--rev", "HEAD", "--until", "2020-01-01"]);
    assert!(!both.status.success());
    let both_stderr = String::from_utf8_lossy(&both.stderr);
    assert!(both_stderr.contains("`--until` or `--rev`"), "{both_stderr}");
    let bad = hotspots(root, &["--until", "yesterday"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("`2026-01-31`"));
}

/// Run `git args` in `root` with `stdin` piped in; its trimmed stdout.
fn git_out(root: &Path, args: &[&str], stdin: &[u8]) -> String {
    use std::io::Write;
    let mut child = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("git in PATH");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Commit the staged tree as `author` (raw bytes, `Name <email>`) at `days_before_head`, with an
/// `encoding` header when one is named; the new commit's sha.
fn raw_commit(
    root: &Path,
    parent: Option<&str>,
    author: &[u8],
    encoding: Option<&str>,
    days_before_head: i64,
) -> String {
    let tree = git_out(root, &["write-tree"], b"");
    let time = HEAD_TIME - days_before_head * DAY;
    let mut object = format!("tree {tree}\n").into_bytes();
    if let Some(parent) = parent {
        object.extend_from_slice(format!("parent {parent}\n").as_bytes());
    }
    object.extend_from_slice(b"author ");
    object.extend_from_slice(author);
    object.extend_from_slice(format!(" {time} +0000\ncommitter t <t@e.x> {time} +0000\n").as_bytes());
    if let Some(encoding) = encoding {
        object.extend_from_slice(format!("encoding {encoding}\n").as_bytes());
    }
    object.extend_from_slice(format!("\nchange {days_before_head}\n").as_bytes());
    let sha = git_out(root, &["hash-object", "-t", "commit", "-w", "--stdin"], &object);
    git_out(root, &["update-ref", "HEAD", &sha], b"");
    sha
}

/// Two authors whose names and emails are Latin-1 and differ only in a byte that is not UTF-8:
/// `Jos\xe9` (é) without an `encoding` header, then `Jos\xe8` (è) with `encoding ISO-8859-1`. Both
/// read as `?` before, with an empty email, so hotspots counted one author.
#[test]
fn authors_whose_names_are_not_utf8_stay_distinct() {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 2);
    std::fs::write(root.join("hot.rs"), function("one", 5)).unwrap();
    git(root, &["add", "-A"], "a@x", 2);
    let first = raw_commit(root, None, b"Jos\xe9 Ruiz <jos\xe9@x>", None, 2);
    std::fs::write(
        root.join("hot.rs"),
        format!("{}{}", function("one", 5), function("two", 3)),
    )
    .unwrap();
    git(root, &["add", "-A"], "a@x", 0);
    raw_commit(root, Some(&first), b"Jos\xe8 Ruiz <jos\xe8@x>", Some("ISO-8859-1"), 0);
    let status = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["--root", root.to_str().unwrap(), "scan", "--quiet"])
        .status()
        .expect("run basemind scan");
    assert!(status.success(), "basemind scan failed");

    let response = json(&hotspots(root, &["--since", "30d"]));
    assert_eq!(response["window_end"], HEAD_TIME, "{response}");
    assert_eq!(response["files_considered"], 1, "{response}");
    assert_eq!(response["commits"], 2, "{response}");
    assert_eq!(paths(&response), ["hot.rs"], "{response}");
    let hot = &response["files"][0];
    assert_eq!(hot["commits"], 2, "{response}");
    assert_eq!(hot["authors"], 2, "{response}");
    assert_eq!(hot["lines"], 5 + 3, "{response}");
    assert_eq!(hot["symbols"], 2, "{response}");
    assert_eq!(hot["longest_function"], 5, "{response}");
    assert_eq!(hot["longest_function_at"], "one:1", "{response}");

    let log = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args([
            "--root",
            root.to_str().unwrap(),
            "--json",
            "git",
            "log",
            "--author",
            "ruiz",
        ])
        .output()
        .expect("run basemind git log");
    let log = json(&log);
    let rows: Vec<String> = log["commits"]
        .as_array()
        .unwrap_or_else(|| panic!("commits: {log}"))
        .iter()
        .map(|row| {
            format!(
                "{}: {}",
                row["author"].as_str().unwrap(),
                row["subject"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(rows, ["Josè Ruiz: change 0", "José Ruiz: change 2"], "{log}");
}

#[test]
fn a_merged_branch_authored_before_the_window_does_not_end_it() {
    let dir = build_merged_branch_and_scan();
    let response = json(&hotspots(dir.path(), &["--since", "30d"]));
    assert_eq!(response["window_end"], HEAD_TIME, "{response}");
    assert_eq!(response["window_start"], HEAD_TIME - 30 * DAY, "{response}");
    // The merge and the thirty commits before the branch; the branch's are authored before the
    // window, so `old.rs` is not ranked.
    assert_eq!(response["commits"], 31, "{response}");
    assert_eq!(response["files_considered"], 11, "{response}");
    assert_eq!(response["truncated"], Value::Null, "{response}");
    assert_eq!(response["truncated_reason"], Value::Null, "{response}");
    assert_eq!(paths(&response), ["hot.rs"], "{response}");
    let hot = &response["files"][0];
    assert_eq!(hot["commits"], 20, "{response}");
    assert_eq!(hot["authors"], 2, "{response}");
    assert_eq!(hot["lines"], 69 + 3 + 4, "{response}");
    assert_eq!(hot["symbols"], 3, "{response}");
    assert_eq!(hot["longest_function"], 69, "{response}");
    assert_eq!(hot["longest_function_at"], "long:1", "{response}");
    assert_eq!(
        hot["signals"],
        serde_json::json!(["commits", "authors", "lines", "symbols", "longest_function"]),
        "{response}"
    );
}

/// A short function nested `depth` `if`s deep whose body is `variant`; one more line each round
/// moves its fingerprint, not its shape.
fn tangled(name: &str, variant: usize) -> String {
    format!(
        "pub fn {name}(x: u32) -> u32 {{\n\
         \x20   if x > 0 {{\n\
         \x20       if x > 1 {{\n\
         \x20           if x > 2 {{\n\
         \x20               return {variant};\n\
         \x20           }}\n\
         \x20       }}\n\
         \x20   }}\n\
         \x20   x\n\
         }}\n"
    )
}

/// A function of three lines whose body is `round`, so every commit changes it.
fn changing(round: usize) -> String {
    format!("pub fn f() -> u32 {{\n    {round}\n}}\n")
}

/// Eight one-function files, a long flat function changed once and a short tangled one changed five
/// times in the 30-day window.
fn build_tangled_and_flat_and_scan() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 2);
    git(root, &["config", "commit.gpgsign", "false"], "a@x", 2);
    commit(root, &[("README", "r\n".to_string())], "a@x", 40);
    for i in 0..8 {
        commit(
            root,
            &[(&format!("sub/s{i}.rs"), function(&format!("s{i}"), 3))],
            "a@x",
            20,
        );
    }
    commit(root, &[("flat.rs", function("flat", 30))], "a@x", 10);
    for round in 0..5 {
        commit(
            root,
            &[("tangled.rs", tangled("tangled", round))],
            "a@x",
            5 - round as i64,
        );
    }
    scan(root);
    dir
}

/// One file whose one function changes in each of `count` commits.
fn build_many_commits_and_scan(count: usize) -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 2);
    git(root, &["config", "commit.gpgsign", "false"], "a@x", 2);
    commit(root, &[("README", "r\n".to_string())], "a@x", count as i64 + 1);
    for round in 0..count {
        commit(root, &[("hot.rs", changing(round))], "a@x", count as i64 - round as i64);
    }
    scan(root);
    dir
}

#[test]
fn symbol_granularity_lists_a_symbol_with_its_file_span_factors_and_percentiles() {
    let dir = build_and_scan();
    let root = dir.path();
    let response = json(&hotspots(root, &["--since", "30d", "--granularity", "symbol"]));
    assert_eq!(response["window_end"], HEAD_TIME, "{response}");
    // hot.rs's three functions and the ten one-function files under `sub/`.
    assert_eq!(response["files_considered"], 13, "{response}");
    assert_eq!(response["total"], 1, "{response}");
    assert_eq!(response["files"], serde_json::json!([]), "{response}");
    let symbols = response["symbols"]
        .as_array()
        .unwrap_or_else(|| panic!("symbols: {response}"));
    let long = &symbols[0];
    assert_eq!(long["path"], "hot.rs", "{response}");
    assert_eq!(long["name"], "long", "{response}");
    assert_eq!(long["kind"], "function", "{response}");
    assert_eq!((long["line"].as_u64(), long["end_line"].as_u64()), (Some(1), Some(55)));
    // Introduced in the first of six commits and changed in the other five; both authors.
    assert_eq!(long["commits"], 6, "{response}");
    assert_eq!(long["authors"], 2, "{response}");
    assert_eq!(long["lines"], 55, "{response}");
    assert_eq!(long["params"], 0, "{response}");
    assert_eq!(long["max_nesting"], 0, "{response}");
    assert_eq!(long["cyclomatic"], 1, "{response}");
    assert_eq!(
        long["signals"],
        serde_json::json!(["commits", "authors", "lines"]),
        "{response}"
    );
    assert_eq!(long["percentiles"]["commits"], 100, "{response}");
    assert_eq!(long["percentiles"]["authors"], 100, "{response}");
    assert_eq!(long["percentiles"]["lines"], 100, "{response}");
    assert_eq!(response["symbol_thresholds"]["commits"], 6, "{response}");
    assert_eq!(response["symbol_thresholds"]["authors"], 2, "{response}");
    assert_eq!(response["symbol_thresholds"]["lines"], 4, "{response}");
    assert_eq!(response["symbol_thresholds"]["params"], Value::Null, "{response}");

    // Scoped to `sub/`: one change and three lines each, so nothing coincides.
    let scoped = json(&hotspots(
        root,
        &["--since", "30d", "--granularity", "symbol", "--path", "sub"],
    ));
    assert_eq!(scoped["files_considered"], 10, "{scoped}");
    assert_eq!(scoped["total"], 0, "{scoped}");
}

#[test]
fn symbol_granularity_weighs_branching_against_length() {
    let dir = build_tangled_and_flat_and_scan();
    let response = json(&hotspots(dir.path(), &["--since", "30d", "--granularity", "symbol"]));
    assert_eq!(response["files_considered"], 10, "{response}");
    let symbols = response["symbols"]
        .as_array()
        .unwrap_or_else(|| panic!("symbols: {response}"));
    let names: Vec<&str> = symbols.iter().map(|row| row["name"].as_str().unwrap()).collect();
    // `flat` is the longest function but in the top slice of `lines` alone.
    assert_eq!(names, ["tangled"], "{response}");
    let row = &symbols[0];
    assert_eq!(row["path"], "tangled.rs", "{response}");
    assert_eq!(row["lines"], 10, "{response}");
    assert_eq!(row["max_nesting"], 3, "{response}");
    assert_eq!(row["cyclomatic"], 4, "{response}");
    assert_eq!(row["percentiles"]["max_nesting"], 100, "{response}");
    assert_eq!(row["percentiles"]["cyclomatic"], 100, "{response}");
    assert_eq!(response["symbol_thresholds"]["max_nesting"], 3, "{response}");
    assert_eq!(response["symbol_thresholds"]["cyclomatic"], 4, "{response}");
    assert_eq!(response["symbol_thresholds"]["lines"], 30, "{response}");
}

#[test]
fn a_file_whose_history_outruns_the_symbol_walk_is_flagged() {
    let count = 55;
    let dir = build_many_commits_and_scan(count);
    let response = json(&hotspots(dir.path(), &["--since", "90d", "--granularity", "symbol"]));
    assert_eq!(response["truncated"], true, "{response}");
    assert_eq!(response["truncated_reason"], "symbol_history_cap", "{response}");
    let symbols = response["symbols"]
        .as_array()
        .unwrap_or_else(|| panic!("symbols: {response}"));
    // The fifty newest commits of the window, each one changing the body.
    assert_eq!(symbols[0]["commits"], 50, "{response}");
    let notes = response["notes"].as_array().expect("notes");
    assert!(
        notes.iter().any(|note| {
            let note = note.as_str().unwrap();
            note.contains("newest 50 commits") && note.contains("1 file")
        }),
        "{response}"
    );
    // The file answer still counts all fifty-five.
    let files = json(&hotspots(dir.path(), &["--since", "90d"]));
    assert_eq!(files["files"][0]["commits"], 55, "{files}");
}

#[test]
fn file_granularity_is_the_default_and_the_symbol_answer_leaves_it_alone() {
    let dir = build_and_scan();
    let default = json(&hotspots(dir.path(), &["--since", "30d"]));
    let explicit = json(&hotspots(dir.path(), &["--since", "30d", "--granularity", "file"]));
    assert_eq!(default["files"], explicit["files"]);
    assert!(default.get("symbols").is_none(), "{default}");
    assert!(default.get("symbol_thresholds").is_none(), "{default}");

    let refused = hotspots(dir.path(), &["--granularity", "functions"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("`file` or `symbol`"), "{stderr}");
}

/// Ten one-line files, a three-line function fixed in five commits, and one commit writing a
/// 400-line file of five functions. Both files are hotspots.
fn build_rewrite_and_fix_and_scan() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 400);
    git(root, &["config", "commit.gpgsign", "false"], "a@x", 400);
    commit(root, &[("README", "r\n".to_string())], "a@x", 400);
    for i in 0..10 {
        commit(
            root,
            &[(&format!("sub/s{i}.rs"), format!("pub const S{i}: u32 = {i};\n"))],
            "a@x",
            20,
        );
    }
    let mut rewrite = String::new();
    for i in 0..5 {
        rewrite.push_str(&function(&format!("f{i}"), 78));
    }
    rewrite.push_str(&"// filler\n".repeat(10));
    assert_eq!(rewrite.lines().count(), 400);
    commit(root, &[("rewrite.rs", rewrite)], "a@x", 15);
    for round in 0..5 {
        commit(root, &[("fix.rs", changing_function(round))], "a@x", 5 - round as i64);
    }
    scan(root);
    dir
}

/// A function whose body is `round`, so every commit changes its one line.
fn changing_function(round: usize) -> String {
    format!("pub fn fix() -> usize {{\n    {round}\n}}\n")
}

#[test]
fn a_row_carries_lines_changed_and_sort_lines_ranks_the_rewrite_above_the_fix() {
    let dir = build_rewrite_and_fix_and_scan();
    let root = dir.path();

    let by_commits = json(&hotspots(root, &["--since", "30d"]));
    assert_eq!(paths(&by_commits), ["fix.rs", "rewrite.rs"], "{by_commits}");
    let rewrite = &by_commits["files"][1];
    assert_eq!(rewrite["lines_changed"], 400, "{by_commits}");
    // The 400-line rewrite is in the top slice of lines and symbols; the fix, of commits and lines.
    assert!(
        rewrite["signals"]
            .as_array()
            .is_some_and(|signals| signals.iter().any(|signal| signal == "lines")),
        "{by_commits}"
    );

    let by_lines = json(&hotspots(root, &["--since", "30d", "--sort", "lines"]));
    assert_eq!(paths(&by_lines), ["rewrite.rs", "fix.rs"], "{by_lines}");
    assert_eq!(by_lines["files"][0]["lines_changed"], 400, "{by_lines}");
    let fix = &by_lines["files"][1];
    assert_eq!(fix["commits"], 5, "{by_lines}");
    assert_eq!(fix["lines_changed"], 11, "{by_lines}");

    let refused = hotspots(root, &["--sort", "size"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("`--sort` must be `commits` or `lines`"), "{stderr}");

    let symbol_sort = hotspots(root, &["--granularity", "symbol", "--sort", "lines"]);
    assert!(!symbol_sort.status.success());
    let stderr = String::from_utf8_lossy(&symbol_sort.stderr);
    assert!(stderr.contains("`--sort` ranks file rows"), "{stderr}");
}

fn churn(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["--root", root.to_str().unwrap(), "--json", "git", "churn"])
        .args(args)
        .output()
        .expect("run basemind git churn")
}

/// Two people whose emails differ only by one having moved mailboxes, the mailmap folding them.
#[test]
fn a_mailmap_folds_the_emails_of_one_person_in_churn_ownership() {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"], "a@x", 400);
    git(root, &["config", "commit.gpgsign", "false"], "a@x", 400);
    commit(root, &[("README", "r\n".to_string())], "a@x", 400);
    commit(root, &[("a.rs", "pub const A: u32 = 1;\n".to_string())], "old@x", 10);
    commit(root, &[("a.rs", "pub const A: u32 = 2;\n".to_string())], "new@x", 5);
    std::fs::write(root.join(".mailmap"), "New Name <new@x> <old@x>\n").unwrap();
    scan(root);

    let unfolded = json(&churn(root, &["--top-k", "1"]));
    assert_eq!(unfolded["files"][0]["ownership"]["bus_factor"], 2, "{unfolded}");
    let folded = json(&churn(root, &["--top-k", "1", "--mailmap", ".mailmap"]));
    let ownership = &folded["files"][0]["ownership"];
    assert_eq!(ownership["top_author"], "new@x", "{folded}");
    assert_eq!(ownership["top_share"], 100, "{folded}");
    assert_eq!(ownership["bus_factor"], 1, "{folded}");
}
