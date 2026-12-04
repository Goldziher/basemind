//! `basemind code contracts` end to end: the built binary over a committed repository of one proto
//! service, a Go client and an unused `rpc`, in `--json`, with `--check` as the CI gate.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const PROTO: &str = "syntax = \"proto3\";
package acme.billing.v1;
message Invoice { string id = 1; }
service Billing {
  rpc Create(Invoice) returns (Invoice);
  rpc Void(Invoice) returns (Invoice);
}
";

const CLIENT: &str = "package main

import \"google.golang.org/grpc\"

func run(cc *grpc.ClientConn) {
	client := NewBillingClient(cc)
	client.Create(ctx, req)
}
";

struct Fixture {
    repo: tempfile::TempDir,
    comms: tempfile::TempDir,
}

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

fn basemind(fixture: &Fixture, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .arg("--root")
        .arg(fixture.repo.path())
        .args(args)
        .env("BASEMIND_COMMS_DIR", fixture.comms.path())
        .output()
        .expect("run basemind")
}

fn json(fixture: &Fixture, args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let output = basemind(fixture, &full);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| panic!("{args:?} is not JSON: {error}"))
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    basemind::store::init_isolated_cache();
    let fixture = Fixture {
        repo: tempfile::tempdir().expect("tempdir"),
        comms: tempfile::tempdir().expect("comms dir"),
    };
    let root = fixture.repo.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    for (rel, body) in files {
        write(root, rel, body);
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    let scan = basemind(&fixture, &["scan", "--quiet"]);
    assert!(scan.status.success(), "{}", String::from_utf8_lossy(&scan.stderr));
    fixture
}

#[test]
fn contracts_lists_links_and_check_gates_on_an_orphan() {
    let fixture = fixture(&[("proto/billing.proto", PROTO), ("cmd/main.go", CLIENT)]);

    let report = json(&fixture, &["code", "contracts"]);
    assert_eq!(report["counts"]["providers"], 2, "{report}");
    assert_eq!(
        report["links"][0]["id"], "grpc::acme.billing.v1.Billing/Create",
        "{report}"
    );
    assert_eq!(report["links"][0]["consumers"][0]["path"], "cmd/main.go", "{report}");
    assert_eq!(report["links"][0]["consumers"][0]["line"], 7, "{report}");
    assert_eq!(
        report["orphan_providers"][0]["id"], "grpc::acme.billing.v1.Billing/Void",
        "{report}"
    );

    let checked_output = basemind(&fixture, &["--json", "code", "contracts", "--check"]);
    assert_eq!(checked_output.status.code(), Some(1));
    let checked: Value = serde_json::from_slice(&checked_output.stdout).expect("--check prints the findings as JSON");
    assert!(checked["links"].is_null(), "{checked}");

    let gate = basemind(&fixture, &["code", "contracts", "--check"]);
    assert_eq!(gate.status.code(), Some(1), "{}", String::from_utf8_lossy(&gate.stderr));
    assert!(String::from_utf8_lossy(&gate.stderr).contains("1 provider(s) with no consumer"));
}

#[test]
fn check_passes_when_every_contract_has_both_sides() {
    let proto = PROTO.replace("  rpc Void(Invoice) returns (Invoice);\n", "");
    let fixture = fixture(&[("proto/billing.proto", proto.as_str()), ("cmd/main.go", CLIENT)]);
    let gate = basemind(&fixture, &["code", "contracts", "--check"]);
    assert!(gate.status.success(), "{}", String::from_utf8_lossy(&gate.stderr));
}
