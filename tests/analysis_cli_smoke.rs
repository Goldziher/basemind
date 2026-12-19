//! `basemind code impact` and `basemind code cycles` end to end: the built binary over a scanned Rust
//! crate, in text and `--json`, the `--fail-on-cycle` exit codes, and a malformed request's usage
//! exit.
#![cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn git(root: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(root)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

fn write(root: &Path, rel: &str, body: &str) {
    let file = root.join(rel);
    std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    std::fs::write(file, body).expect("write");
}

/// An empty git repository.
fn repo() -> tempfile::TempDir {
    basemind::store::init_isolated_cache();
    basemind::testing::warm_grammars();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    dir
}

/// A command's exit status, stdout and stderr, for an assertion message.
fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Commit everything and scan.
fn commit_and_scan(root: &Path) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    let scan = basemind(root, &["scan", "--quiet"]);
    assert!(scan.status.success(), "{}", describe(&scan));
}

/// `a` and `b` use each other, `c` uses `a`, `d` uses `c`; committed, then scanned.
fn crate_with_a_cycle() -> tempfile::TempDir {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "mod a;\nmod b;\nmod c;\nmod d;\n");
    write(root, "src/a.rs", "use crate::b::bee;\npub fn ay() { bee(); }\n");
    write(
        root,
        "src/b.rs",
        "use crate::a::ay;\npub fn bee() {}\npub fn _x() { ay(); }\n",
    );
    write(root, "src/c.rs", "use crate::a::ay;\npub fn sea() { ay(); }\n");
    write(root, "src/d.rs", "use crate::c::sea;\npub fn dee() { sea(); }\n");
    commit_and_scan(root);
    dir
}

/// `add` in `src/lib.rs` with the integration test that imports and calls it.
fn crate_with_a_test() -> tempfile::TempDir {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    write(
        root,
        "tests/reach.rs",
        "use fixture::add;\n\n#[test]\nfn adds() {\n    assert_eq!(add(1, 2), 3);\n}\n",
    );
    commit_and_scan(root);
    dir
}

fn basemind(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run basemind")
}

fn json(root: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    json_of(args, basemind(root, &full))
}

/// [`json`] with no daemon started for the call.
fn json_in_process(root: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .arg("--root")
        .arg(root)
        .args(&full)
        .output()
        .expect("run basemind");
    json_of(args, output)
}

fn json_of(args: &[&str], output: Output) -> Value {
    assert!(output.status.success(), "{args:?}: {}", describe(&output));
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{args:?} is not JSON: {error}"))
}

fn text(root: &Path, args: &[&str]) -> String {
    let output = basemind(root, args);
    assert!(output.status.success(), "{args:?}: {}", describe(&output));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn cycles_lists_the_cycle_and_checks_a_proposed_import() {
    let dir = crate_with_a_cycle();
    let root = dir.path();

    let report = json(root, &["code", "cycles"]);
    assert_eq!(report["cycle_count"], 1, "{report}");
    assert_eq!(
        report["cycles"][0]["chain"], "src/a.rs:1 -> src/b.rs:1 -> src/a.rs",
        "{report}"
    );
    assert!(report["coverage"]["languages"].is_array(), "{report}");
    assert!(text(root, &["code", "cycles"]).contains("src/a.rs:1 -> src/b.rs:1 -> src/a.rs"));

    let check = json(root, &["code", "cycles", "--check", "src/a.rs", "src/d.rs"]);
    assert_eq!(check["would_close_cycle"], true, "{check}");
    assert_eq!(
        check["closing_chain"], "src/d.rs:1 -> src/c.rs:1 -> src/a.rs",
        "{check}"
    );
    let open = json(root, &["code", "cycles", "--check", "src/d.rs", "src/a.rs"]);
    assert_eq!(open["would_close_cycle"], false, "{open}");
}

/// The exit code of `basemind code cycles` with `args`, and its stderr.
fn exit_of(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut full = vec!["code", "cycles"];
    full.extend_from_slice(args);
    let output = basemind(root, &full);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn fail_on_cycle_passes_a_rust_module_cycle_unless_strict() {
    let dir = crate_with_a_cycle();
    let root = dir.path();

    let (code, stderr) = exit_of(root, &["--fail-on-cycle"]);
    assert_eq!(
        code,
        Some(0),
        "a cycle among Rust modules of one crate is legal: {stderr}"
    );
    let (code, stderr) = exit_of(root, &["--fail-on-cycle", "--strict"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("cycles: 1 import cycle(s) listed"), "{stderr}");
    let (code, stderr) = exit_of(root, &["--fail-on-cycle", "--strict", "--path", "src/d.rs"]);
    assert_eq!(code, Some(0), "no cycle holds `src/d.rs`: {stderr}");
    let (code, stderr) = exit_of(root, &["--fail-on-cycle", "--strict", "--max-size", "1"]);
    assert_eq!(code, Some(0), "the 2-file cycle is over `--max-size`: {stderr}");

    let (code, _) = exit_of(root, &["--fail-on-cycle", "--check", "src/a.rs", "src/d.rs"]);
    assert_eq!(code, Some(2), "`--fail-on-cycle` gates a list, not a check");
    let (code, _) = exit_of(root, &["--strict"]);
    assert_eq!(code, Some(2), "`--strict` needs `--fail-on-cycle`");
}

/// `a.ts` imports `b.ts`, which holds `b_src`, and `c.ts` imports `a.ts`; committed, then scanned.
#[cfg(feature = "code-intel-js")]
fn typescript_repo(b_src: &str) -> tempfile::TempDir {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        "a.ts",
        "import { bee } from './b';\nexport function ay() {\n  return bee();\n}\n",
    );
    write(root, "b.ts", b_src);
    write(
        root,
        "c.ts",
        "import { ay } from './a';\nexport const sea = () => ay();\n",
    );
    commit_and_scan(root);
    dir
}

#[cfg(feature = "code-intel-js")]
#[test]
fn fail_on_cycle_fails_a_typescript_cycle_and_passes_an_acyclic_graph() {
    let cyclic = typescript_repo(
        "import { ay } from './a';\nexport function bee() {\n  return 1;\n}\nexport const x = () => ay();\n",
    );
    let (code, stderr) = exit_of(cyclic.path(), &["--fail-on-cycle"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("cycles: 1 import cycle(s) listed"), "{stderr}");
    let (code, stderr) = exit_of(cyclic.path(), &["--fail-on-cycle", "--path", "c.ts"]);
    assert_eq!(code, Some(0), "no cycle holds `c.ts`: {stderr}");

    let acyclic = typescript_repo("export function bee() {\n  return 1;\n}\n");
    let (code, stderr) = exit_of(acyclic.path(), &["--fail-on-cycle"]);
    assert_eq!(code, Some(0), "{stderr}");
}

#[test]
fn impact_walks_from_a_file_a_symbol_and_the_uncommitted_change() {
    let dir = crate_with_a_cycle();
    let root = dir.path();

    let by_file = json(root, &["code", "impact", "src/c.rs"]);
    assert_eq!(by_file["target"], "file", "{by_file}");
    assert_eq!(by_file["affected"][0]["path"], "src/d.rs", "{by_file}");
    assert_eq!(by_file["affected_files"], 1, "{by_file}");

    let by_symbol = json(root, &["code", "impact", "ay", "--depth", "2"]);
    assert_eq!(by_symbol["target"], "symbol", "{by_symbol}");
    assert_eq!(by_symbol["affected_files"], 3, "{by_symbol}");
    assert!(text(root, &["code", "impact", "ay", "--depth", "2"]).contains("src/d.rs"));

    write(root, "src/d.rs", "use crate::c::sea;\npub fn dee() { sea(); sea(); }\n");
    let nothing_imports_d = json(root, &["code", "impact", "--changed"]);
    assert_eq!(nothing_imports_d["scope_files"], 1, "{nothing_imports_d}");
    assert_eq!(nothing_imports_d["affected_files"], 0, "{nothing_imports_d}");
}

/// A committed base with `gone` called from product and test files, its revision view scanned, and
/// a head commit that removes it. Returns the base commit's sha.
fn base_and_head_with_a_removed_function() -> (tempfile::TempDir, String) {
    let dir = repo();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    );
    write(root, "src/lib.rs", "mod a;\nmod b;\nmod b_tests;\n");
    write(root, "src/a.rs", "pub fn gone() {}\npub fn kept() -> u32 { 1 }\n");
    write(root, "src/b.rs", "use crate::a::gone;\npub fn caller() { gone(); }\n");
    write(root, "src/b_tests.rs", "use crate::a::gone;\nfn it() { gone(); }\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "base"]);
    let base = String::from_utf8_lossy(
        &basemind::testing::git_command()
            .args(["rev-parse", "HEAD"])
            .current_dir(root)
            .output()
            .expect("git rev-parse")
            .stdout,
    )
    .trim()
    .to_string();
    let scanned = basemind(root, &["scan", "--quiet", "--rev", &base]);
    assert!(scanned.status.success(), "{}", String::from_utf8_lossy(&scanned.stderr));
    write(root, "src/a.rs", "pub fn kept() -> u32 { 2 }\n");
    commit_and_scan(root);
    (dir, base)
}

#[test]
fn impact_symbols_reads_dependents_from_the_index_of_each_revision() {
    let (dir, base) = base_and_head_with_a_removed_function();
    let root = dir.path();
    let report = json_in_process(root, &["code", "impact", "--diff", "HEAD~1..HEAD", "--symbols"]);
    let symbols = report["changes"]["symbols"].as_array().expect("changed symbols");

    let gone = symbols
        .iter()
        .find(|symbol| symbol["name"] == "gone")
        .expect("gone is removed");
    assert_eq!(gone["change"], "removed", "{gone}");
    let dependents = &gone["dependents"];
    assert_eq!(dependents["side"], "base", "{dependents}");
    assert_eq!(dependents["revision"], base, "{dependents}");
    assert_eq!(dependents["callers"][0]["path"], "src/b.rs", "{dependents}");
    assert_eq!(dependents["callers"][0]["line"], 2, "{dependents}");
    assert_eq!(dependents["tests"][0], "src/b_tests.rs", "{dependents}");

    let kept = symbols
        .iter()
        .find(|symbol| symbol["name"] == "kept")
        .expect("kept changed");
    let dependents = &kept["dependents"];
    assert_eq!(dependents["side"], "head", "{dependents}");
    assert!(
        dependents["importers"].as_array().is_some_and(|list| !list.is_empty()),
        "{dependents}"
    );

    // A dirty work tree changes neither the dependents nor their revision.
    write(
        root,
        "src/b.rs",
        "// shifted\n\nuse crate::a::gone;\npub fn caller() { gone(); }\n",
    );
    let dirty = json_in_process(root, &["code", "impact", "--diff", "HEAD~1..HEAD", "--symbols"]);
    assert_eq!(
        dirty["changes"]["symbols"], report["changes"]["symbols"],
        "dependents and revisions are the index's"
    );
    assert!(
        dirty["changes"]["notes"].as_array().is_some_and(|notes| notes
            .iter()
            .any(|note| note.as_str().is_some_and(|note| note.contains("working tree is dirty")))),
        "{dirty}"
    );
}

#[test]
fn impact_buckets_orders_and_gates_on_the_impacted_file_count() {
    let dir = crate_with_a_cycle();
    let root = dir.path();
    let impact = json(root, &["code", "impact", "src/c.rs"]);
    assert_eq!(impact["impacted_files"], 1, "{impact}");
    assert_eq!(impact["buckets"]["prod"], 1, "{impact}");
    assert_eq!(impact["buckets"]["test"], 0, "{impact}");
    assert_eq!(impact["order"][0]["path"], "src/c.rs", "{impact}");
    assert_eq!(impact["order"][1]["path"], "src/d.rs", "{impact}");
    assert_eq!(impact["order"][1]["bucket"], "prod", "{impact}");

    let within = basemind(root, &["code", "impact", "src/c.rs", "--fail-above", "1"]);
    assert_eq!(
        within.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&within.stderr)
    );
    let above = basemind(root, &["code", "impact", "src/c.rs", "--fail-above", "0"]);
    assert_eq!(
        above.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&above.stderr)
    );
    assert!(
        String::from_utf8_lossy(&above.stderr).contains("1 impacted file(s) exceed --fail-above 0"),
        "{}",
        String::from_utf8_lossy(&above.stderr)
    );
}

#[cfg(feature = "code-intel-js")]
#[test]
fn impact_grades_the_callers_and_lists_the_calls_of_a_typescript_symbol() {
    let dir = typescript_repo("export function bee() {\n  return 1;\n}\n");
    let impact = json(dir.path(), &["code", "impact", "--symbol", "ay"]);
    assert_eq!(impact["callers"].as_array().map(Vec::len), Some(1), "{impact}");
    let caller = &impact["callers"][0];
    assert_eq!(
        (&caller["path"], &caller["line"], &caller["depth"], &caller["calls"]),
        (
            &Value::from("c.ts"),
            &Value::from(2),
            &Value::from(1),
            &Value::from("ay")
        ),
        "{impact}"
    );
    assert_eq!(
        (&caller["resolution"], &caller["proven"]),
        (&Value::from("imported"), &Value::from(true))
    );
    assert_eq!(impact["calls"][0]["name"], "bee", "{impact}");
    assert_eq!(impact["calls"][0]["path"], "b.ts", "{impact}");
    assert_eq!(impact["calls"][0]["resolution"], "imported", "{impact}");
    assert_eq!(impact["dependencies"][0]["path"], "b.ts", "{impact}");
}

#[test]
fn a_malformed_request_exits_with_a_usage_error() {
    let dir = crate_with_a_cycle();
    let root = dir.path();
    let no_target = basemind(root, &["code", "impact"]);
    assert_eq!(
        no_target.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&no_target.stderr)
    );
    assert!(String::from_utf8_lossy(&no_target.stderr).contains("exactly one target"));
    let too_deep = basemind(root, &["code", "impact", "src/c.rs", "--depth", "9"]);
    assert_eq!(too_deep.status.code(), Some(2));
}

#[test]
fn tests_accepts_a_symbol_and_names_the_evidence_that_ties_its_test() {
    let dir = crate_with_a_test();
    let root = dir.path();
    for args in [&["code", "tests", "add"][..], &["code", "tests", "--symbol", "add"][..]] {
        let answer = json(root, args);
        assert_eq!(answer["target"], "symbol", "{args:?}: {answer}");
        assert_eq!(answer["targets"][0], "src/lib.rs", "{args:?}: {answer}");
        assert_eq!(answer["tests"][0]["path"], "tests/reach.rs", "{args:?}: {answer}");
        let evidence = answer["tests"][0]["evidence"]
            .as_array()
            .unwrap_or_else(|| panic!("{args:?}: {answer}"));
        for want in ["import", "name_call"] {
            assert!(
                evidence.contains(&Value::from(want)),
                "{want} missing from {args:?}: {answer}"
            );
        }
    }
}

/// The C#, Kotlin, Scala, PHP, Ruby and Swift resolvers end to end: each two-file cycle is reported
/// by `code cycles`, each file's importer by `code impact`, and the coverage block names the
/// language with no resolver (`sql`) instead of erroring.
#[test]
fn every_file_import_resolver_closes_its_two_file_cycle() {
    let dir = repo();
    let root = dir.path();
    // A language no resolver reads: it must be named, never an error.
    write(root, "schema.sql", "create table t (id int);\n");
    // C#: two file-scoped namespaces using each other.
    write(
        root,
        "cs/A.cs",
        "namespace Acme.A;\nusing Acme.B;\npublic class A { }\n",
    );
    write(
        root,
        "cs/B.cs",
        "namespace Acme.B;\nusing Acme.A;\npublic class B { }\n",
    );
    // Kotlin: two packages importing each other's type.
    write(root, "kt/A.kt", "package kt.a\nimport kt.b.B\nclass A\n");
    write(root, "kt/B.kt", "package kt.b\nimport kt.a.A\nclass B\n");
    // Scala: the same two packages.
    write(root, "sc/A.scala", "package sc.a\nimport sc.b.B\nclass A\n");
    write(root, "sc/B.scala", "package sc.b\nimport sc.a.A\nclass B\n");
    // PHP: two namespaces, resolved through the namespace index (no composer.json).
    write(
        root,
        "php/A.php",
        "<?php\nnamespace Php\\A;\nuse Php\\B\\B;\nclass A { }\n",
    );
    write(
        root,
        "php/B.php",
        "<?php\nnamespace Php\\B;\nuse Php\\A\\A;\nclass B { }\n",
    );
    // Ruby: two files requiring each other relative to themselves.
    write(root, "rb/a.rb", "require_relative 'b'\nclass A; end\n");
    write(root, "rb/b.rb", "require_relative 'a'\nclass B; end\n");
    // Swift: two SwiftPM targets importing each other.
    write(
        root,
        "Package.swift",
        "let package = Package(\n  name: \"App\",\n  targets: [\n    .target(name: \"A\"),\n    .target(name: \"B\"),\n  ]\n)\n",
    );
    write(root, "Sources/A/A.swift", "import B\npublic struct A {}\n");
    write(root, "Sources/B/B.swift", "import A\npublic struct B {}\n");
    commit_and_scan(root);

    let report = json(root, &["code", "cycles"]);
    let cycles = report["cycles"].as_array().unwrap_or_else(|| panic!("{report}"));
    for pair in [
        ["cs/A.cs", "cs/B.cs"],
        ["kt/A.kt", "kt/B.kt"],
        ["sc/A.scala", "sc/B.scala"],
        ["php/A.php", "php/B.php"],
        ["rb/a.rb", "rb/b.rb"],
        ["Sources/A/A.swift", "Sources/B/B.swift"],
    ] {
        let found = cycles.iter().any(|cycle| {
            let files: Vec<&str> = cycle["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            pair.iter().all(|want| files.contains(want))
        });
        assert!(found, "no cycle for {pair:?} in {report}");
    }
    assert_eq!(
        report["coverage"]["unresolved_languages"],
        serde_json::json!(["sql"]),
        "{report}"
    );
    assert!(
        report["coverage"].get("no_imports").is_none(),
        "every resolved language has an import row: {report}"
    );

    let impact = json(root, &["code", "impact", "rb/a.rb"]);
    assert_eq!(impact["affected"][0]["path"], "rb/b.rb", "{impact}");
    assert!(
        basemind(root, &["code", "impact", "kt/A.kt"]).status.success(),
        "impact does not error on a resolver language"
    );
}
