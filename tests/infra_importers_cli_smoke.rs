//! Terraform module sources and shell `source` lines as file edges, end to end: the built binary
//! over a scanned fixture, through `code refs --relation importers` (file and name forms).
#![cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]

use std::path::Path;
use std::process::Command;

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

/// `infra/main.tf` calls `module "net"` with the relative source `./modules/net`, which names the
/// two `.tf` files of that directory; `scripts/run.sh` sources `./lib.sh`. Committed, then scanned.
fn infra_repo() -> tempfile::TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    write(
        root,
        "infra/main.tf",
        "module \"net\" {\n  source = \"./modules/net\"\n}\n",
    );
    write(
        root,
        "infra/modules/net/main.tf",
        "variable \"cidr\" {\n  type = string\n}\n",
    );
    write(
        root,
        "infra/modules/net/vars.tf",
        "output \"id\" {\n  value = \"net\"\n}\n",
    );
    write(
        root,
        "infra/remote.tf",
        "module \"up\" {\n  source = \"registry/up\"\n}\n",
    );
    write(root, "scripts/run.sh", "#!/usr/bin/env bash\nsource ./lib.sh\nbuild\n");
    write(root, "scripts/lib.sh", "#!/usr/bin/env bash\nbuild() {\n  :\n}\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    let scan = basemind(root, &["scan", "--quiet"]);
    assert!(scan.0, "{}", scan.2);
    dir
}

/// `(success, stdout, stderr)` of `basemind --root <root> <args>`.
fn basemind(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_basemind"))
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run basemind");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn json(root: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let (ok, stdout, stderr) = basemind(root, &full);
    assert!(ok, "{args:?}: {stderr}");
    serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("{args:?} is not JSON: {error}"))
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("an array: {value}"))
        .iter()
        .map(|item| item.as_str().unwrap_or_else(|| panic!("a string: {item}")))
        .collect()
}

#[test]
fn every_file_of_a_relative_module_source_lists_its_importer() {
    let dir = infra_repo();
    for module_file in ["infra/modules/net/main.tf", "infra/modules/net/vars.tf"] {
        let report = json(
            dir.path(),
            &["code", "refs", "--relation", "importers", "--path", module_file],
        );
        assert_eq!(
            report["by_depth"],
            serde_json::json!({ "1": ["infra/main.tf"] }),
            "{module_file}: {report}"
        );
    }
    let remote = json(
        dir.path(),
        &["code", "refs", "--relation", "importers", "--path", "infra/main.tf"],
    );
    assert_eq!(remote["by_depth"], serde_json::json!({}), "{remote}");
}

#[test]
fn a_relative_module_source_is_listed_by_name() {
    let dir = infra_repo();
    let report = json(
        dir.path(),
        &["code", "refs", "./modules/net", "--relation", "importers"],
    );
    assert_eq!(strings(&report["paths"]), ["infra/main.tf"], "{report}");
}

#[test]
fn a_shell_source_with_a_literal_path_lists_the_script_it_reads() {
    let dir = infra_repo();
    let by_file = json(
        dir.path(),
        &["code", "refs", "--relation", "importers", "--path", "scripts/lib.sh"],
    );
    assert_eq!(
        by_file["by_depth"],
        serde_json::json!({ "1": ["scripts/run.sh"] }),
        "{by_file}"
    );
    let by_name = json(dir.path(), &["code", "refs", "./lib.sh", "--relation", "importers"]);
    assert_eq!(strings(&by_name["paths"]), ["scripts/run.sh"], "{by_name}");
}
