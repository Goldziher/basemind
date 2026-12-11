//! The offline acceptance test (#856): after a bundle install, an install and a scan make no
//! outbound request with `BASEMIND_OFFLINE=1`.
//!
//! The proof is poisoned everywhere a download could go: the release mirror and the grammar manifest
//! point at a closed loopback port, and `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` do too, so a request
//! that was attempted would fail at the connection and the command would exit non-zero. Both
//! commands succeed instead, which is what "no network call" means here.
//!
//! A container with `--network none` would be the stronger proof, but the default matrix does not
//! build images for one test; the poisoned-proxy run is the cheapest honest mechanism available in
//! `cargo test`.
//!
//! The fixture repository holds a file whose extension no language claims, so the scan loads no
//! parser. The grammar cache is warmed by the bundle itself (`--with-grammars`), because a scan
//! refuses an uncached grammar offline rather than downloading it — which is the behaviour this
//! test leans on.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_basemind");
const VERSION: &str = "0.35.0";
/// A loopback port nothing listens on: every proxied or direct request fails here.
const NOWHERE: &str = "http://127.0.0.1:1";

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

/// A signed component archive for `target` and the lock that trusts it, served from a `file://`
/// mirror.
fn fixture(target: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix(".bundle-offline-test-")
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
    (dir, lock_path)
}

fn file_base(root: &Path) -> String {
    let path = root.display().to_string().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// Plant one inert parser library per pre-warmed language, so `ensure_grammars` finds the cache
/// warm and never asks for a download. The scan loads none of them: its fixture holds no file whose
/// language one of them serves.
fn plant_grammars(dir: &Path) -> usize {
    std::fs::create_dir_all(dir).unwrap();
    let languages = basemind::lang::SUPPORTED_LANGUAGES
        .iter()
        .chain(basemind::lang::LAZY_OVERRIDE_LANGUAGES.iter());
    let mut planted = 0;
    for language in languages {
        std::fs::write(dir.join(format!("libtree_sitter_{language}.dylib")), b"").unwrap();
        planted += 1;
    }
    planted
}

fn output(mut command: Command) -> Output {
    command.output().expect("run basemind")
}

fn json_of(out: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&stdout).unwrap_or_else(|error| panic!("unreadable JSON ({error}): {stdout}"))
}

#[test]
fn a_bundle_install_and_a_scan_reach_no_network_offline() {
    let Some(target) = basemind::components::host_target() else {
        return;
    };
    let (mirror, lock) = fixture(&target);
    let work = tempfile::Builder::new()
        .prefix(".bundle-offline-work-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    let data_home = work.path().join("home");
    let comms = work.path().join("comms");
    let grammars = work.path().join("grammars");
    let source_grammars = work.path().join("source-grammars");
    let pack_version = basemind::grammar_pins::pack_version().expect("the pinned pack version");
    let pack_dir = |base: &Path| {
        base.join("tree-sitter-language-pack")
            .join(format!("v{pack_version}"))
            .join("libs")
    };
    let libs = pack_dir(&grammars);
    let planted = plant_grammars(&pack_dir(&source_grammars));
    assert!(planted > 0, "the build names at least one pre-warmed language");

    // A repository whose only file no language claims, so the scan parses nothing.
    let repo = work.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "test"][..],
    ] {
        assert!(
            output({
                let mut command = Command::new("git");
                command.args(args).current_dir(&repo);
                command
            })
            .status
            .success()
        );
    }
    std::fs::write(repo.join("notes.zzz"), "not a language\n").unwrap();
    for args in [&["add", "-A"][..], &["commit", "-qm", "init"][..]] {
        assert!(
            output({
                let mut command = Command::new("git");
                command.args(args).current_dir(&repo);
                command
            })
            .status
            .success()
        );
    }

    // 1. Build the bundle from the local mirror.
    let bundle = work.path().join("bundle.tar");
    let built = output({
        let mut command = Command::new(BIN);
        command
            .args(["--json", "component", "bundle", "--from"])
            .arg(&lock)
            .arg("--out")
            .arg(&bundle)
            .args(["--triple", &target, "--components", "demo", "--with-grammars"])
            .env("BASEMIND_DATA_HOME", &data_home)
            .env("BASEMIND_COMMS_DIR", &comms)
            .env("BASEMIND_RELEASE_BASE_URL", file_base(mirror.path()))
            .env("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", &source_grammars)
            .env_remove("BASEMIND_OFFLINE");
        command
    });
    assert!(
        built.status.success(),
        "build: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let built_json = json_of(&built);
    assert!(bundle.is_file());
    assert!(
        built_json["manifest"]["entries"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|entry| entry["kind"] == "grammar")),
        "{built_json}"
    );

    // 2. Install it with every route to the network poisoned.
    let poison = [
        ("BASEMIND_OFFLINE", "1"),
        ("BASEMIND_RELEASE_BASE_URL", NOWHERE),
        (
            "TREE_SITTER_LANGUAGE_PACK_MANIFEST_URL",
            "http://127.0.0.1:1/manifest.json",
        ),
        ("HTTPS_PROXY", NOWHERE),
        ("HTTP_PROXY", NOWHERE),
        ("ALL_PROXY", NOWHERE),
        ("NO_PROXY", ""),
    ];
    let cache_base = grammars.clone();
    let installed = output({
        let mut command = Command::new(BIN);
        command
            .args(["--json", "component", "install", "--offline", "--from"])
            .arg(&bundle)
            .env("BASEMIND_DATA_HOME", &data_home)
            .env("BASEMIND_COMMS_DIR", &comms)
            .env("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", &cache_base)
            .envs(poison.iter().copied());
        command
    });
    assert!(
        installed.status.success(),
        "install: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let installed_json = json_of(&installed);
    assert_eq!(installed_json["components"][0]["name"], "demo", "{installed_json}");
    assert!(
        std::fs::read_dir(&libs).is_ok_and(|mut entries| entries.next().is_some()),
        "the bundle's grammar libraries land in the grammar cache"
    );

    // 3. Scan the repository with the same poison: a scan that tried to download would fail here.
    let scanned = output({
        let mut command = Command::new(BIN);
        command
            .arg("--root")
            .arg(&repo)
            .args(["scan", "--quiet"])
            .env("BASEMIND_DATA_HOME", &data_home)
            .env("BASEMIND_COMMS_DIR", &comms)
            .env("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", &cache_base)
            .envs(poison.iter().copied());
        command
    });
    let stderr = String::from_utf8_lossy(&scanned.stderr);
    let stdout = String::from_utf8_lossy(&scanned.stdout);
    assert!(scanned.status.success(), "scan: {stderr}");
    assert!(
        !stderr.contains("download") && !stdout.contains("download"),
        "a scan that reached the network would say so: {stderr}{stdout}"
    );
    assert!(
        !stderr.contains("offline mode: missing grammars"),
        "the bundle warmed the grammar cache: {stderr}"
    );
}
