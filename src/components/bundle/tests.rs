//! Tests for the offline bundle (#856): the manifest, the deterministic tar, the verification that
//! runs before the first write, and an install that reaches no network.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::*;
use crate::components::{Registry, RegistryOptions};

const TARGET: &str = "aarch64-apple-darwin";
const VERSION: &str = "0.35.0";

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn key(byte: u8) -> SigningKey {
    SigningKey::from_bytes(&[byte; 32])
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

/// A directory under the repository, so `vet_private_root` does not meet `/tmp`'s parent.
fn test_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(".bundle-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap()
}

fn file_base(root: &Path) -> String {
    let path = root.display().to_string().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// A signed component archive and the lock that trusts its signature, served from a `file://`
/// mirror under the release's `v<version>` directory.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    lock_json: String,
    digest: String,
    archive: Vec<u8>,
}

impl Fixture {
    fn source(&self) -> RegistryOptions {
        RegistryOptions {
            cache_root: self.root.join("cache"),
            target: Some(TARGET.to_owned()),
            version: VERSION.to_owned(),
            release_base: Some(file_base(&self.root)),
            ..RegistryOptions::default()
        }
    }

    fn registry(&self) -> Registry {
        Registry::new(&self.lock_json, &self.source()).expect("a registry over the fixture lock")
    }
}

fn fixture() -> Fixture {
    let dir = test_dir();
    let library = b"#!/bin/sh\nexit 0\n";
    let provides = json!([{
        "contract": "basemind",
        "interface_version": 1,
        "contract_hash": "11".repeat(32),
        "implementation": "Demo",
    }]);
    let identity = json!({
        "crate_name": "demo",
        "component": "demo",
        "version": VERSION,
        "target": TARGET,
        "feature_hash": "22".repeat(32),
        "contract_hash": "11".repeat(32),
    });
    let manifest = json!({
        "schema_version": 2,
        "abi_version": 1,
        "identity": identity,
        "provides": provides,
        "features": [],
        "default_features": false,
        "library": {"file": "bin/demo", "sha256": sha256_hex(library), "size": library.len()},
    });
    let manifest: alef_component_runtime::ComponentManifest = serde_json::from_value(manifest).unwrap();
    let manifest_bytes = manifest.canonical_bytes().unwrap();
    let signature = json!({
        "algorithm": "ed25519",
        "key_id": "test",
        "signature": base64::engine::general_purpose::STANDARD
            .encode(key(7).sign(&manifest_bytes).to_bytes()),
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
    std::fs::write(release.join(format!("demo-{TARGET}.tar.gz")), &archive).unwrap();

    let lock = json!({
        "schema_version": 2,
        "public_keys": {
            "test": base64::engine::general_purpose::STANDARD
                .encode(key(7).verifying_key().to_bytes()),
        },
        "artifacts": [{
            "identity": manifest.identity,
            "provides": manifest.provides,
            "mode": "download",
            "url": format!(
                "https://github.com/Goldziher/basemind/releases/download/v{VERSION}/demo-{TARGET}.tar.gz"
            ),
            "sha256": sha256_hex(&archive),
            "size": archive.len(),
            "manifest_sha256": sha256_hex(&manifest_bytes),
            "key_id": "test",
        }],
    });
    Fixture {
        digest: sha256_hex(&archive),
        lock_json: serde_json::to_string(&lock).unwrap(),
        root: dir.path().to_path_buf(),
        archive,
        _dir: dir,
    }
}

fn request(out: &Path) -> Request {
    Request {
        out: out.to_path_buf(),
        triples: vec![TARGET.to_owned()],
        ..Request::default()
    }
}

/// A `Target` that installs into `root`, with a data directory per kind and no network at all.
fn target(root: &Path) -> Target {
    Target {
        registry: RegistryOptions {
            cache_root: root.join("components"),
            target: Some(TARGET.to_owned()),
            offline: true,
            ..RegistryOptions::default()
        },
        model_root: Some(root.join("models")),
        tessdata_dir: Some(root.join("tessdata")),
        grammar_dir: Some(root.join("grammars")),
        pack_version: Some("1.29.0".to_owned()),
    }
}

#[test]
fn a_bundle_round_trips_its_manifest_and_installs_offline() {
    let fixture = fixture();
    let work = test_dir();
    let out = work.path().join("bundle.tar");
    let built = build(&fixture.registry(), &request(&out)).expect("build the bundle");
    assert!(out.is_file());
    assert_eq!(built.manifest.schema_version, SCHEMA);
    assert_eq!(built.manifest.triples, [TARGET]);
    assert_eq!(built.manifest.tool_version, env!("CARGO_PKG_VERSION"));
    let kinds: Vec<Kind> = built.manifest.entries.iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [Kind::Component, Kind::Lock]);

    let installed = install(&out, &target(work.path()), &[]).expect("install the bundle");
    assert_eq!(installed.components.len(), 1);
    let component = &installed.components[0];
    assert_eq!(component.name, "demo");
    assert_eq!(component.version, VERSION);
    assert_eq!(component.digest, fixture.digest);
    let object = PathBuf::from(&component.path).join("bin/demo");
    assert!(object.is_file(), "{}", object.display());
    assert!(installed.skipped.is_empty());

    // The copy verifies through alef, offline, with the lock the bundle carried.
    let offline = RegistryOptions {
        cache_root: work.path().join("components"),
        target: Some(TARGET.to_owned()),
        offline: true,
        release_base: None,
        ..RegistryOptions::default()
    };
    let registry = Registry::new(&fixture.lock_json, &offline).expect("the bundled lock");
    let verified = registry.verify("demo").expect("the installed copy verifies");
    assert_eq!(verified.digest, fixture.digest);
}

#[test]
fn a_second_build_over_the_same_inputs_writes_the_same_bytes() {
    let fixture = fixture();
    let work = test_dir();
    let first = work.path().join("first.tar");
    let second = work.path().join("second.tar");
    build(&fixture.registry(), &request(&first)).expect("first build");
    build(&fixture.registry(), &request(&second)).expect("second build");
    assert_eq!(std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap());
}

/// The byte range one member occupies in the bundle, so a test can corrupt exactly that entry.
fn member_range(path: &Path, name: &str) -> std::ops::Range<usize> {
    let bytes = std::fs::read(path).unwrap();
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
fn a_flipped_byte_in_an_entry_fails_the_install_and_writes_nothing() {
    let fixture = fixture();
    let work = test_dir();
    let out = work.path().join("bundle.tar");
    build(&fixture.registry(), &request(&out)).expect("build the bundle");

    let range = member_range(&out, &format!("components/{TARGET}/demo-{TARGET}.tar.gz"));
    let mut bytes = std::fs::read(&out).unwrap();
    bytes[range.start + range.len() / 2] ^= 0xff;
    let tampered = work.path().join("tampered.tar");
    std::fs::write(&tampered, &bytes).unwrap();

    let data_home = work.path().join("home");
    let error = install(&tampered, &target(&data_home), &[]).expect_err("a modified bundle is refused");
    let message = error.to_string();
    assert!(message.contains("demo"), "{message}");
    assert!(message.contains("SHA-256"), "{message}");
    assert!(
        empty_dir(&data_home.join("components")),
        "a refused install writes nothing into the component cache"
    );
    assert!(!data_home.join("models").exists());
    assert!(!data_home.join("tessdata").exists());
    assert!(!data_home.join("grammars").exists());
}

fn empty_dir(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(entries) => entries.count() == 0,
        Err(_) => true,
    }
}

#[test]
fn a_modified_lock_is_refused_before_the_components_are_installed() {
    let fixture = fixture();
    let work = test_dir();
    let out = work.path().join("bundle.tar");
    build(&fixture.registry(), &request(&out)).expect("build the bundle");

    let range = member_range(&out, LOCK);
    let mut bytes = std::fs::read(&out).unwrap();
    bytes[range.start + 10] = b' ';
    let tampered = work.path().join("tampered.tar");
    std::fs::write(&tampered, &bytes).unwrap();

    let data_home = work.path().join("home");
    let error = install(&tampered, &target(&data_home), &[]).expect_err("a modified lock is refused");
    assert!(error.to_string().contains("components.lock.json"), "{error}");
    assert!(empty_dir(&data_home.join("components")), "nothing was installed");
}

/// A bundle written by hand: `bundle.json` plus whatever members the caller names, so a test can
/// express a manifest no builder would write.
fn hand_written(out: &Path, manifest: &Manifest, members: &[(&str, &[u8])]) {
    let manifest_bytes = serde_json::to_vec(manifest).unwrap();
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(manifest_bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, MANIFEST, std::io::Cursor::new(&manifest_bytes))
        .unwrap();
    for (name, bytes) in members {
        append(&mut builder, name, bytes);
    }
    std::fs::write(out, builder.into_inner().unwrap()).unwrap();
}

fn entry(kind: Kind, name: &str, path: &str, target: Option<&str>, bytes: &[u8]) -> Entry {
    Entry {
        kind,
        name: name.to_owned(),
        path: path.to_owned(),
        target: target.map(str::to_owned),
        size: bytes.len() as u64,
        sha256: sha256_hex(bytes),
    }
}

fn manifest_with(entries: Vec<Entry>) -> Manifest {
    Manifest {
        schema_version: SCHEMA,
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        triples: vec![TARGET.to_owned()],
        grammars: None,
        entries,
    }
}

#[test]
fn a_missing_entry_is_named_and_nothing_is_written() {
    let work = test_dir();
    let out = work.path().join("missing.tar");
    let absent = entry(
        Kind::Component,
        "demo",
        &format!("components/{TARGET}/demo.tar.gz"),
        Some(TARGET),
        b"x",
    );
    let lock = entry(Kind::Lock, LOCK, LOCK, None, b"{}");
    hand_written(&out, &manifest_with(vec![lock, absent]), &[(LOCK, b"{}")]);

    let data_home = work.path().join("home");
    let error = install(&out, &target(&data_home), &[]).expect_err("a missing member is refused");
    let message = error.to_string();
    assert!(message.contains("demo"), "{message}");
    assert!(message.contains("missing"), "{message}");
    assert!(empty_dir(&data_home.join("components")));
}

#[test]
fn an_entry_that_escapes_its_directory_is_refused() {
    let work = test_dir();
    for (label, path, destination) in [
        ("a parent component", "components/x.tar.gz", Some("../outside")),
        ("an absolute path", "components/x.tar.gz", Some("/etc/passwd")),
        ("a drive", "components/x.tar.gz", Some("C:/Windows/system32")),
        ("a backslash", "components/x.tar.gz", Some("models\\..\\x")),
        ("a parent in the member path", "../x.tar.gz", None),
    ] {
        let out = work.path().join("escape.tar");
        let bytes = b"archive";
        let listed = entry(Kind::Model, "demo", path, destination, bytes);
        let mut members: Vec<(&str, &[u8])> = vec![(LOCK, b"{}")];
        if !path.starts_with("..") {
            members.push((path, bytes));
        }
        hand_written(
            &out,
            &manifest_with(vec![listed, entry(Kind::Lock, LOCK, LOCK, None, b"{}")]),
            &members,
        );

        let error = install(&out, &target(&work.path().join("home")), &[]).expect_err("an escaping entry is refused");
        assert!(
            error.to_string().contains("parent component")
                || error.to_string().contains("absolute")
                || error.to_string().contains("backslash"),
            "{label}: {error}"
        );
        assert!(
            !work.path().join("home").join("outside").exists(),
            "{label}: nothing was written outside the target directory"
        );
    }
}

#[test]
fn check_paths_refuses_every_way_out_of_a_directory() {
    for refused in ["", "/etc/passwd", "../x", "a/../../b", "a\\b", "C:/x", "./x"] {
        let error = checked_relative(refused, "test").expect_err(refused);
        assert!(error.to_string().contains("bundle entry"), "{refused}: {error}");
    }
    for accepted in [
        "a",
        "a/b",
        "models--org--name/snapshots/abc/weights.bin",
        "eng.traineddata",
    ] {
        checked_relative(accepted, "test").expect(accepted);
    }
}

#[test]
fn an_archive_the_lock_does_not_pair_with_is_refused() {
    let fixture = fixture();
    let work = test_dir();
    let out = work.path().join("mismatched.tar");
    let archive = fixture.archive.clone();
    let path = format!("components/{TARGET}/demo-{TARGET}.tar.gz");
    let listed = entry(Kind::Component, "other", &path, Some(TARGET), &archive);
    let lock = entry(Kind::Lock, LOCK, LOCK, None, fixture.lock_json.as_bytes());
    hand_written(
        &out,
        &manifest_with(vec![lock, listed]),
        &[(LOCK, fixture.lock_json.as_bytes()), (&path, &archive)],
    );

    let data_home = work.path().join("home");
    let error = install(&out, &target(&data_home), &[]).expect_err("the lock does not list `other`");
    assert!(error.to_string().contains("`other`"), "{error}");
    assert!(error.to_string().contains("does not list"), "{error}");
    assert!(empty_dir(&data_home.join("components")));
}

#[test]
fn missing_inputs_are_errors_naming_them() {
    let fixture = fixture();
    let work = test_dir();
    let registry = fixture.registry();
    let mut absent = request(&work.path().join("absent.tar"));
    absent.components = vec!["absent".to_owned()];
    let error = build(&registry, &absent).expect_err("an unknown component");
    assert!(error.to_string().contains("absent"), "{error}");
    assert!(!work.path().join("absent.tar").exists());

    let mut triple = request(&work.path().join("triple.tar"));
    triple.triples = vec!["riscv64gc-unknown-linux-gnu".to_owned()];
    let error = build(&registry, &triple).expect_err("an unknown triple");
    assert!(error.to_string().contains("riscv64gc-unknown-linux-gnu"), "{error}");

    let mut no_triple = request(&work.path().join("none.tar"));
    no_triple.triples.clear();
    let error = build(&registry, &no_triple).expect_err("no triples");
    assert!(error.to_string().contains("--triple"), "{error}");
}

#[test]
fn models_are_carried_with_their_digests_and_restored() {
    let fixture = fixture();
    let work = test_dir();
    let source = work.path().join("source-models");
    let snapshot = source.join("models--acme--demo").join("snapshots").join("abc123");
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("config.json"), b"{\"hidden\":1}").unwrap();
    std::fs::write(snapshot.join("model.onnx"), b"weights").unwrap();
    let model = crate::models::ModelEntry {
        kind: crate::models::ModelKind::Embedding,
        name: "demo".to_owned(),
        repo: "acme/demo".to_owned(),
        description: "a fixture".to_owned(),
    };
    let mut asking = request(&work.path().join("models.tar"));
    asking.models = vec![model];
    asking.model_root = Some(source.clone());
    let built = build(&fixture.registry(), &asking).expect("build with models");

    let carried: Vec<&Entry> = built
        .manifest
        .entries
        .iter()
        .filter(|entry| entry.kind == Kind::Model)
        .collect();
    assert_eq!(carried.len(), 2, "{:?}", built.manifest.entries);
    assert!(carried.iter().any(|entry| entry.name == "demo"));
    assert!(carried.iter().all(|entry| {
        entry
            .target
            .as_deref()
            .is_some_and(|target| target.starts_with("models--acme--demo/"))
    }));

    let data_home = work.path().join("home");
    let installed = install(&asking.out, &target(&data_home), &[]).expect("install the models");
    assert_eq!(installed.files.len(), 2);
    let restored = data_home
        .join("models")
        .join("models--acme--demo")
        .join("snapshots")
        .join("abc123")
        .join("model.onnx");
    assert_eq!(std::fs::read(&restored).unwrap(), b"weights");
}

#[test]
fn a_model_that_was_never_prefetched_fails_the_build() {
    let fixture = fixture();
    let work = test_dir();
    let mut asking = request(&work.path().join("absent-model.tar"));
    asking.models = vec![crate::models::ModelEntry {
        kind: crate::models::ModelKind::Embedding,
        name: "demo".to_owned(),
        repo: "acme/demo".to_owned(),
        description: "a fixture".to_owned(),
    }];
    asking.model_root = Some(work.path().join("empty-models"));
    let error = build(&fixture.registry(), &asking).expect_err("nothing is cached");
    assert!(error.to_string().contains("basemind models prefetch"), "{error}");
    assert!(!asking.out.exists());
}

#[test]
fn trained_data_must_be_the_pinned_file() {
    let fixture = fixture();
    let work = test_dir();
    let tessdata = work.path().join("tessdata");
    std::fs::create_dir_all(&tessdata).unwrap();
    std::fs::write(tessdata.join("eng.traineddata"), b"the pinned file").unwrap();
    let pin = crate::models::TessdataPin {
        language: "eng".to_owned(),
        sha256: sha256_hex(b"the pinned file"),
        size: b"the pinned file".len() as u64,
    };
    let mut asking = request(&work.path().join("tessdata.tar"));
    asking.tessdata = vec![pin.clone()];
    asking.tessdata_dir = Some(tessdata.clone());
    let built = build(&fixture.registry(), &asking).expect("build with trained data");
    assert!(
        built
            .manifest
            .entries
            .iter()
            .any(|entry| entry.kind == Kind::Tessdata && entry.target.as_deref() == Some("eng.traineddata"))
    );

    let data_home = work.path().join("home");
    install(&asking.out, &target(&data_home), &[]).expect("install the trained data");
    assert_eq!(
        std::fs::read(data_home.join("tessdata").join("eng.traineddata")).unwrap(),
        b"the pinned file"
    );

    let mut wrong = request(&work.path().join("wrong-tessdata.tar"));
    wrong.tessdata = vec![crate::models::TessdataPin {
        sha256: "0".repeat(64),
        ..pin
    }];
    wrong.tessdata_dir = Some(tessdata);
    let error = build(&fixture.registry(), &wrong).expect_err("a file that is not the pin");
    assert!(error.to_string().contains("not the pinned"), "{error}");
    assert!(!wrong.out.exists());
}

#[test]
fn grammar_libraries_carry_their_pack_version_and_refuse_another() {
    let fixture = fixture();
    let work = test_dir();
    let grammars = work.path().join("grammars");
    std::fs::create_dir_all(&grammars).unwrap();
    std::fs::write(grammars.join("tree-sitter-rust.dylib"), b"rust grammar").unwrap();
    let mut asking = request(&work.path().join("grammars.tar"));
    asking.grammars = Some(GrammarSource {
        dir: grammars,
        pack_version: "1.29.0".to_owned(),
    });
    let built = build(&fixture.registry(), &asking).expect("build with grammars");
    assert_eq!(
        built.manifest.grammars,
        Some(Grammars {
            pack_version: "1.29.0".to_owned()
        })
    );

    let data_home = work.path().join("home");
    let installed = install(&asking.out, &target(&data_home), &[]).expect("install the grammars");
    assert_eq!(installed.files.len(), 1);
    assert_eq!(
        std::fs::read(data_home.join("grammars").join("tree-sitter-rust.dylib")).unwrap(),
        b"rust grammar"
    );

    let mut other = target(&work.path().join("other-home"));
    other.pack_version = Some("1.30.0".to_owned());
    let error = install(&asking.out, &other, &[]).expect_err("the pack version differs");
    assert!(error.to_string().contains("1.29.0"), "{error}");
    assert!(error.to_string().contains("1.30.0"), "{error}");
    assert!(
        !work.path().join("other-home").join("components").exists()
            || empty_dir(&work.path().join("other-home").join("components")),
        "a refused install writes nothing"
    );
}

#[test]
fn a_bundle_that_carries_no_component_for_this_platform_is_refused() {
    let fixture = fixture();
    let work = test_dir();
    let out = work.path().join("other-platform.tar");
    let other = "x86_64-pc-windows-msvc";
    let lock_json = fixture.lock_json.replace(TARGET, other);
    let archive = fixture.archive.clone();
    let path = format!("components/{other}/demo-{TARGET}.tar.gz");
    let listed = entry(Kind::Component, "demo", &path, Some(other), &archive);
    let lock = entry(Kind::Lock, LOCK, LOCK, None, lock_json.as_bytes());
    hand_written(
        &out,
        &manifest_with(vec![lock, listed]),
        &[(LOCK, lock_json.as_bytes()), (&path, &archive)],
    );
    let error = install(&out, &target(&work.path().join("home")), &[])
        .expect_err("a bundle for another platform installs nothing");
    assert!(error.to_string().contains("no component for this platform"), "{error}");
}

#[test]
fn naming_a_component_the_bundle_does_not_carry_is_refused() {
    let fixture = fixture();
    let work = test_dir();
    let out = work.path().join("named.tar");
    build(&fixture.registry(), &request(&out)).expect("build the bundle");
    let error = install(&out, &target(&work.path().join("home")), &["absent".to_owned()])
        .expect_err("the bundle carries no `absent`");
    assert!(error.to_string().contains("`absent`"), "{error}");
}

#[test]
fn a_bundle_that_carries_no_grammar_libraries_is_refused() {
    let fixture = fixture();
    let work = test_dir();
    let empty = work.path().join("empty-grammars");
    std::fs::create_dir_all(&empty).unwrap();
    let mut asking = request(&work.path().join("grammars.tar"));
    asking.grammars = Some(GrammarSource {
        dir: empty,
        pack_version: "1.29.0".to_owned(),
    });
    let error = build(&fixture.registry(), &asking).expect_err("nothing to carry");
    assert!(error.to_string().contains("no grammar libraries"), "{error}");
    assert!(!asking.out.exists());
}

#[test]
fn an_unsupported_manifest_schema_is_refused() {
    let work = test_dir();
    let out = work.path().join("schema.tar");
    let mut manifest = manifest_with(vec![entry(Kind::Lock, LOCK, LOCK, None, b"{}")]);
    manifest.schema_version = SCHEMA + 1;
    hand_written(&out, &manifest, &[(LOCK, b"{}")]);
    let error = install(&out, &target(&work.path().join("home")), &[]).expect_err("a newer schema");
    assert!(error.to_string().contains("schema"), "{error}");
}

#[test]
fn an_extra_member_the_manifest_does_not_list_is_refused() {
    let work = test_dir();
    let out = work.path().join("extra.tar");
    let lock = b"{}";
    let manifest = manifest_with(vec![entry(Kind::Lock, LOCK, LOCK, None, lock)]);
    hand_written(&out, &manifest, &[(LOCK, lock), ("planted", b"unlisted")]);
    let error = install(&out, &target(&work.path().join("home")), &[]).expect_err("an unlisted member");
    assert!(error.to_string().contains("planted"), "{error}");
}

#[test]
fn the_manifest_rejects_an_unknown_field() {
    let json = json!({
        "schema_version": 1,
        "tool_version": "0.0.0",
        "triples": ["aarch64-apple-darwin"],
        "entries": [{
            "kind": "lock",
            "name": "components.lock.json",
            "path": "components.lock.json",
            "size": 2,
            "sha256": "00",
            "unexpected": true,
        }],
    });
    let error = serde_json::from_value::<Manifest>(json).expect_err("deny_unknown_fields");
    assert!(error.to_string().contains("unexpected"), "{error}");
}
