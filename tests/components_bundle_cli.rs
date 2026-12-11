//! `basemind component bundle` and `component install --from <bundle>` end to end, against a signed
//! component archive served from a `file://` mirror. The bundle is built here and installed into an
//! isolated data home, so the whole path runs off the network.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_basemind");
const VERSION: &str = "0.35.0";

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn append(builder: &mut tar::Builder<Vec<u8>>, name: &str, bytes: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o700);
    header.set_cksum();
    builder
        .append_data(&mut header, name, std::io::Cursor::new(bytes))
        .unwrap();
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    lock: PathBuf,
    target: String,
}

/// A signed component archive for `target`, the lock that trusts its signature, and a `file://`
/// mirror serving it at GitHub's release layout.
fn fixture(target: &str) -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix(".bundle-cli-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    let library = b"#!/bin/sh\nexit 0\n";
    let identity = json!({
        "crate_name": "demo",
        "component": "demo",
        "version": VERSION,
        "target": target,
        "feature_hash": "22".repeat(32),
        "contract_hash": "11".repeat(32),
    });
    let manifest = json!({
        "schema_version": 2,
        "abi_version": 1,
        "identity": identity,
        "provides": [{
            "contract": "basemind",
            "interface_version": 1,
            "contract_hash": "11".repeat(32),
            "implementation": "Demo",
        }],
        "features": [],
        "default_features": false,
        "library": {"file": "bin/demo", "sha256": sha256_hex(library), "size": library.len()},
    });
    let manifest: alef_component_runtime::ComponentManifest = serde_json::from_value(manifest).unwrap();
    let manifest_bytes = manifest.canonical_bytes().unwrap();
    let signing = SigningKey::from_bytes(&[7; 32]);
    let signature = json!({
        "algorithm": "ed25519",
        "key_id": "test",
        "signature": base64::engine::general_purpose::STANDARD
            .encode(signing.sign(&manifest_bytes).to_bytes()),
    });
    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, "component.json", &manifest_bytes);
    append(&mut builder, "component.sig", &serde_json::to_vec(&signature).unwrap());
    append(&mut builder, "bin/demo", library);
    let tar = builder.into_inner().unwrap();
    let mut compressed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut compressed, &tar).unwrap();
    let archive = compressed.finish().unwrap();

    let release = dir.path().join(format!("v{VERSION}"));
    std::fs::create_dir_all(&release).unwrap();
    std::fs::write(release.join(format!("demo-{target}.tar.gz")), &archive).unwrap();
    let lock = json!({
        "schema_version": 2,
        "public_keys": {
            "test": base64::engine::general_purpose::STANDARD
                .encode(signing.verifying_key().to_bytes()),
        },
        "artifacts": [{
            "identity": manifest.identity,
            "provides": manifest.provides,
            "mode": "download",
            "url": format!(
                "https://github.com/Goldziher/basemind/releases/download/v{VERSION}/demo-{target}.tar.gz"
            ),
            "sha256": sha256_hex(&archive),
            "size": archive.len(),
            "manifest_sha256": sha256_hex(&manifest_bytes),
            "key_id": "test",
        }],
    });
    let lock_path = dir.path().join("components.lock.json");
    std::fs::write(&lock_path, serde_json::to_vec(&lock).unwrap()).unwrap();
    Fixture {
        target: target.to_owned(),
        lock: lock_path,
        root: dir.path().to_path_buf(),
        _dir: dir,
    }
}

/// Run `basemind --json component <args>` with a private data home, a mirror when one is given and a
/// clean offline environment.
fn component(home: &Path, mirror: &Path, args: &[&str]) -> (Value, String, i32) {
    let out = run(
        Command::new(BIN)
            .arg("--json")
            .arg("component")
            .args(args)
            .env("BASEMIND_DATA_HOME", home)
            .env("BASEMIND_RELEASE_BASE_URL", file_base(mirror)),
        &[],
    );
    (out.value, out.stderr, out.code)
}

fn file_base(root: &Path) -> String {
    let path = root.display().to_string().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

struct Run {
    value: Value,
    stderr: String,
    code: i32,
}

fn run(command: &mut Command, poison: &[(&str, &str)]) -> Run {
    let out: Output = command
        .env_remove("BASEMIND_OFFLINE")
        .env_remove("BASEMIND_COMPONENT_STORE")
        .env_remove("BASEMIND_COMPONENT_CACHE")
        .envs(poison.iter().copied())
        .output()
        .expect("run basemind");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let value = if stdout.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("unreadable JSON ({error}): {stdout}"))
    };
    Run {
        value,
        stderr,
        code: out.status.code().unwrap_or(-1),
    }
}

/// The target this test builds for, or `None` on a platform alef publishes no component for.
fn host_target() -> Option<String> {
    basemind::components::host_target()
}

#[test]
fn should_build_a_bundle_and_install_it_offline() {
    let Some(target) = host_target() else {
        return;
    };
    let fixture = fixture(&target);
    let home = tempfile::tempdir().unwrap();
    let out = fixture.root.join("bundle.tar");

    let lock = fixture.lock.to_str().unwrap();
    let out_arg = out.to_str().unwrap();
    let (built, stderr, code) = component(
        home.path(),
        &fixture.root,
        &[
            "bundle",
            "--from",
            lock,
            "--out",
            out_arg,
            "--triple",
            &target,
            "--components",
            "demo",
        ],
    );
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(built["manifest"]["triples"], json!([target]));
    let entries = built["manifest"]["entries"].as_array().expect("entries");
    let kinds: Vec<&str> = entries.iter().filter_map(|entry| entry["kind"].as_str()).collect();
    assert_eq!(kinds, ["component", "lock"], "{built}");
    assert!(out.is_file());

    // Install with a data home that holds nothing, no mirror, and the network switched off.
    let data = tempfile::tempdir().unwrap();
    let installed = run(
        Command::new(BIN)
            .args(["--json", "component", "install", "--offline", "--from"])
            .arg(&out)
            .env("BASEMIND_DATA_HOME", data.path())
            .env("BASEMIND_OFFLINE", "1"),
        &[],
    );
    assert_eq!(installed.code, 0, "{}", installed.stderr);
    assert_eq!(installed.value["components"][0]["name"], "demo", "{}", installed.value);
    assert_eq!(
        installed.value["components"][0]["digest"],
        sha256_hex_of_bundle_archive(&fixture)
    );

    // The cache the install wrote verifies and can be listed by a later command in the same home.
    let object = installed.value["components"][0]["path"].as_str().expect("path");
    assert!(std::fs::metadata(object).unwrap().is_dir(), "{object}");
    let (listed, stderr, code) = component(data.path(), data.path(), &["list"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(listed["components"].is_array(), "{listed}");

    // A second install of the same bundle is idempotent.
    let again = run(
        Command::new(BIN)
            .args(["--json", "component", "install", "--offline", "--from"])
            .arg(&out)
            .env("BASEMIND_DATA_HOME", data.path())
            .env("BASEMIND_OFFLINE", "1"),
        &[],
    );
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(again.value["components"][0]["name"], "demo", "{}", again.value);
}

/// The archive digest the bundle carries, read back out of its manifest.
fn sha256_hex_of_bundle_archive(fixture: &Fixture) -> String {
    let path = fixture
        .root
        .join(format!("v{VERSION}"))
        .join(format!("demo-{}.tar.gz", fixture.target));
    sha256_hex(&std::fs::read(path).unwrap())
}

#[test]
fn should_refuse_a_bundle_with_a_modified_entry_and_write_nothing() {
    let Some(target) = host_target() else {
        return;
    };
    let fixture = fixture(&target);
    let home = tempfile::tempdir().unwrap();
    let out = fixture.root.join("bundle.tar");
    let (_, stderr, code) = component(
        home.path(),
        &fixture.root,
        &[
            "bundle",
            "--from",
            fixture.lock.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--triple",
            &target,
            "--components",
            "demo",
        ],
    );
    assert_eq!(code, 0, "{stderr}");

    let mut bytes = std::fs::read(&out).unwrap();
    let range = member_range(&bytes, &format!("components/{target}/demo-{target}.tar.gz"));
    bytes[range.start + range.len() / 2] ^= 0xff;
    let tampered = fixture.root.join("tampered.tar");
    std::fs::write(&tampered, &bytes).unwrap();

    let data = tempfile::tempdir().unwrap();
    let installed = run(
        Command::new(BIN)
            .args(["component", "install", "--offline", "--from"])
            .arg(&tampered)
            .env("BASEMIND_DATA_HOME", data.path())
            .env("BASEMIND_OFFLINE", "1"),
        &[],
    );
    assert_ne!(installed.code, 0, "a modified bundle must fail");
    assert!(
        installed.stderr.contains("SHA-256") && installed.stderr.contains("demo"),
        "{}",
        installed.stderr
    );
    let cache = data.path().join("components");
    let empty = std::fs::read_dir(&cache).map_or(true, |entries| entries.count() == 0);
    assert!(empty, "a refused install must leave the data home empty");
}

/// The byte range one member occupies, so a test corrupts its payload rather than a header.
fn member_range(bytes: &[u8], name: &str) -> std::ops::Range<usize> {
    let mut archive = tar::Archive::new(std::io::Cursor::new(bytes));
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        if entry.path().unwrap() == Path::new(name) {
            let start = entry.raw_file_position() as usize;
            return start..start + entry.header().size().unwrap() as usize;
        }
    }
    panic!("no member `{name}`");
}

#[test]
fn should_refuse_a_gzip_bundle_by_name() {
    let home = tempfile::tempdir().unwrap();
    let gz = home.path().join("bundle.tar.gz");
    std::fs::write(&gz, b"not a tar").unwrap();
    let (_, stderr, code) = component(
        home.path(),
        home.path(),
        &["install", "--offline", "--from", gz.to_str().unwrap()],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("plain tar"), "{stderr}");
}

#[test]
fn should_refuse_to_build_a_bundle_with_no_component_enabled() {
    let home = tempfile::tempdir().unwrap();
    let lock = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("components.lock.json");
    let out = home.path().join("empty.tar");
    let (_, stderr, code) = component(
        home.path(),
        home.path(),
        &[
            "bundle",
            "--from",
            lock.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--triple",
            "aarch64-apple-darwin",
        ],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("empty component lock"), "{stderr}");
    assert!(!out.exists());
}
