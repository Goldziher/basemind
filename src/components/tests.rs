use std::path::PathBuf;

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::*;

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

/// A directory under the repository, so `vet_root` does not meet `/tmp`'s world-writable parent.
fn test_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(".component-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap()
}

/// The `file:///` mirror base for a local directory: Windows paths gain a leading slash and use `/`.
fn file_base(root: &std::path::Path) -> String {
    let path = root.display().to_string().replace('\\', "/");
    if path.starts_with('/') {
        format!("file://{path}")
    } else {
        format!("file:///{path}")
    }
}

/// A signed archive and its lock, plus the release directory a mirror serves it from.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    lock_json: String,
    digest: String,
    version: String,
}

impl Fixture {
    fn options(&self) -> RegistryOptions {
        RegistryOptions {
            cache_root: self.root.join("cache"),
            target: Some(TARGET.to_owned()),
            version: self.version.clone(),
            release_base: Some(file_base(&self.root)),
            ..RegistryOptions::default()
        }
    }

    fn archive_path(&self) -> PathBuf {
        self.root
            .join(format!("v{}", self.version))
            .join(format!("demo-{TARGET}.tar.gz"))
    }
}

/// A component archive for `TARGET` signed by `sign_key`, and the lock that trusts `lock_key`.
fn fixture_with(archive: impl FnOnce(&mut tar::Builder<Vec<u8>>, &[u8]), sign_key: u8, lock_key: u8) -> Fixture {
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
            .encode(key(sign_key).sign(&manifest_bytes).to_bytes()),
    });

    let mut builder = tar::Builder::new(Vec::new());
    append(&mut builder, "component.json", &manifest_bytes);
    append(&mut builder, "component.sig", &serde_json::to_vec(&signature).unwrap());
    archive(&mut builder, library);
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
                .encode(key(lock_key).verifying_key().to_bytes()),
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
        root: dir.path().to_path_buf(),
        _dir: dir,
        lock_json: serde_json::to_string(&lock).unwrap(),
        digest: sha256_hex(&archive),
        version: VERSION.to_owned(),
    }
}

fn fixture() -> Fixture {
    fixture_with(|builder, library| append(builder, "bin/demo", library), 7, 7)
}

#[test]
fn the_embedded_lock_is_the_empty_bootstrap() {
    let options = RegistryOptions {
        target: Some(TARGET.to_owned()),
        ..RegistryOptions::default()
    };
    assert!(
        Registry::embedded(&options).unwrap().is_none(),
        "the committed lock lists no components until #851 signs a release"
    );
}

#[test]
fn a_mirror_over_file_installs_the_verified_archive() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let installed = registry.install("demo").unwrap();
    assert_eq!(installed.digest, fixture.digest);
    assert!(!installed.from_store);
    assert!(installed.path.is_dir());
    assert!(installed.path.join("bin/demo").is_file());
    assert_eq!(registry.verify("demo").unwrap(), installed);
    assert!(registry.status("demo").unwrap().installed);
    let cached = registry.cached().unwrap();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].component.as_deref(), Some("demo"));
    assert_eq!(cached[0].version.as_deref(), Some(VERSION));
}

#[test]
fn a_tampered_archive_is_refused_before_it_is_unpacked() {
    let fixture = fixture();
    let mut bytes = std::fs::read(fixture.archive_path()).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(fixture.archive_path(), &bytes).unwrap();

    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let error = registry.install("demo").unwrap_err();
    assert!(matches!(error, RegistryError::Install { .. }), "{error}");
    assert!(error.to_string().contains("digest mismatch"), "{error}");
    assert!(
        !fixture.root.join("cache").join("sha256").join(&fixture.digest).is_dir(),
        "a refused archive leaves no object behind"
    );
}

#[test]
fn a_component_the_lock_does_not_name_is_refused() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let error = registry.install("absent").unwrap_err();
    match error {
        RegistryError::Unknown { name, known } => {
            assert_eq!(name, "absent");
            assert_eq!(known, ["demo"]);
        }
        other => panic!("{other}"),
    }
}

#[test]
fn a_wrong_signature_is_refused() {
    // The archive is signed by one key; the lock trusts another under the same id.
    let fixture = fixture_with(|builder, library| append(builder, "bin/demo", library), 7, 8);
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let error = registry.install("demo").unwrap_err();
    assert!(error.to_string().contains("signature verification failed"), "{error}");
}

#[test]
fn an_archive_with_a_symlink_or_special_entry_is_refused() {
    let fixture = fixture_with(
        |builder, _library| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o700);
            header.set_link_name("/etc/passwd").unwrap();
            header.set_cksum();
            builder.append_data(&mut header, "bin/demo", std::io::empty()).unwrap();
        },
        7,
        7,
    );
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let error = registry.install("demo").unwrap_err();
    assert!(error.to_string().contains("unsafe archive entry"), "{error}");
}

#[test]
fn offline_refuses_with_the_named_fix() {
    let fixture = fixture();
    let options = RegistryOptions {
        release_base: None,
        offline: true,
        ..fixture.options()
    };
    let registry = Registry::new(&fixture.lock_json, &options).unwrap();
    let error = registry.install("demo").unwrap_err();
    let message = error.to_string();
    assert!(message.contains("component `demo` is not installed"), "{message}");
    assert!(message.contains("basemind component install demo"), "{message}");
    assert!(message.contains("BASEMIND_OFFLINE"), "{message}");
}

#[test]
fn a_local_archive_still_installs_while_offline() {
    let fixture = fixture();
    let options = RegistryOptions {
        offline: true,
        ..fixture.options()
    };
    let registry = Registry::new(&fixture.lock_json, &options).unwrap();
    assert!(
        registry.install("demo").is_ok(),
        "a file:// mirror is local, not the network"
    );
}

#[test]
fn a_cached_component_still_serves_while_offline() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    registry.install("demo").unwrap();
    drop(registry);

    let offline = RegistryOptions {
        offline: true,
        release_base: None,
        ..fixture.options()
    };
    let registry = Registry::new(&fixture.lock_json, &offline).unwrap();
    let installed = registry.install("demo").unwrap();
    assert!(!installed.from_store);
    assert!(installed.path.join("bin/demo").is_file());
    registry.ensure("demo", InstallPolicy::Auto).unwrap();
}

#[test]
fn a_corrupt_cached_component_is_corrupt_while_offline() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    registry.install("demo").unwrap();
    let library = fixture
        .root
        .join("cache")
        .join("sha256")
        .join(&fixture.digest)
        .join("bin/demo");
    std::fs::write(&library, b"# bad\n").unwrap();
    drop(registry);

    let offline = RegistryOptions {
        offline: true,
        release_base: None,
        ..fixture.options()
    };
    let registry = Registry::new(&fixture.lock_json, &offline).unwrap();
    assert!(matches!(registry.install("demo"), Err(RegistryError::Corrupt { .. })));
    assert!(registry.status("demo").unwrap().corrupt.is_some());
}

#[test]
fn a_lock_from_elsewhere_is_verified_against_the_trusted_keys() {
    let fixture = fixture();
    let mut keys = std::collections::BTreeMap::new();
    keys.insert(
        "other".to_owned(),
        base64::engine::general_purpose::STANDARD.encode(key(8).verifying_key().to_bytes()),
    );
    let options = RegistryOptions {
        trusted_keys: Some(keys),
        ..fixture.options()
    };
    let error = Registry::new(&fixture.lock_json, &options).unwrap_err();
    assert!(
        error.to_string().contains("names key") || error.to_string().contains("not signed"),
        "{error}"
    );
}

#[test]
fn a_store_without_the_component_falls_through_to_the_cache() {
    let fixture = fixture();
    let store = fixture.root.join("store");
    std::fs::create_dir(&store).unwrap();
    let registry = Registry::new(
        &fixture.lock_json,
        &RegistryOptions {
            store_dirs: vec![store],
            ..fixture.options()
        },
    )
    .unwrap();
    let installed = registry.install("demo").unwrap();
    assert!(!installed.from_store);
    assert!(installed.path.join("bin/demo").is_file());
}

#[test]
fn a_store_copy_that_fails_verification_is_corrupt_and_is_not_replaced() {
    let fixture = fixture();
    // Seed the store by installing into it: this is what an image build does.
    let store = fixture.root.join("store");
    let seed = Registry::new(
        &fixture.lock_json,
        &RegistryOptions {
            cache_root: store.clone(),
            release_base: Some(file_base(&fixture.root)),
            ..fixture.options()
        },
    )
    .unwrap();
    seed.install("demo").unwrap();
    let library = store.join("sha256").join(&fixture.digest).join("bin/demo");
    std::fs::write(&library, b"# bad\n").unwrap();

    let registry = Registry::new(
        &fixture.lock_json,
        &RegistryOptions {
            store_dirs: vec![store.clone()],
            cache_root: fixture.root.join("cache"),
            ..fixture.options()
        },
    )
    .unwrap();
    let status = registry.status("demo").unwrap();
    assert!(!status.installed);
    assert!(status.corrupt.is_some(), "{status:?}");
    let error = registry.install("demo").unwrap_err();
    assert!(matches!(error, RegistryError::Corrupt { .. }), "{error}");
    assert!(
        !fixture.root.join("cache").join("sha256").join(&fixture.digest).is_dir(),
        "a corrupt store copy must not fall back to a download"
    );
}

#[cfg(unix)]
#[test]
fn a_store_other_users_could_write_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = fixture();
    let store = fixture.root.join("store");
    std::fs::create_dir(&store).unwrap();
    std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o777)).unwrap();
    let error = Registry::new(
        &fixture.lock_json,
        &RegistryOptions {
            store_dirs: vec![store],
            ..fixture.options()
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("writable by group or others"), "{error}");
}

#[cfg(unix)]
#[test]
fn the_cache_root_is_created_private() {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    drop(registry);
    let mode = std::fs::metadata(fixture.root.join("cache"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
}

#[test]
fn reading_the_cache_never_downloads() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    assert!(registry.cached().unwrap().is_empty());
    assert!(!registry.status("demo").unwrap().installed);
    assert!(matches!(
        registry.verify("demo"),
        Err(RegistryError::NotInstalled { .. })
    ));
    assert!(
        !fixture.root.join("cache").join("sha256").join(&fixture.digest).is_dir(),
        "list, status and verify must not install"
    );
}

#[test]
fn never_policy_reports_instead_of_downloading() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let error = registry.ensure("demo", InstallPolicy::Never).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("automatic installation is disabled"), "{message}");
    assert!(message.contains("basemind component install demo"), "{message}");
    assert!(!fixture.root.join("cache").join("sha256").join(&fixture.digest).is_dir());
}

#[test]
fn background_policy_reports_instead_of_downloading() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    let error = registry.ensure("demo", InstallPolicy::Background).unwrap_err();
    let message = error.to_string();
    assert!(!message.contains("automatic installation is disabled"), "{message}");
    assert!(message.contains("basemind component install demo"), "{message}");
    assert!(
        !fixture.root.join("cache").join("sha256").join(&fixture.digest).is_dir(),
        "a background install verifies only"
    );
}

#[test]
fn a_component_published_for_another_target_names_the_targets() {
    let fixture = fixture();
    let options = RegistryOptions {
        target: Some("x86_64-unknown-linux-gnu".to_owned()),
        ..fixture.options()
    };
    let registry = Registry::new(&fixture.lock_json, &options).unwrap();
    match registry.install("demo").unwrap_err() {
        RegistryError::NoArtifact { name, target, targets } => {
            assert_eq!(name, "demo");
            assert_eq!(target, "x86_64-unknown-linux-gnu");
            assert_eq!(targets, [TARGET]);
        }
        other => panic!("{other}"),
    }
}

#[test]
fn an_unsigned_lock_is_refused_under_require() {
    let fixture = fixture();
    let lock = fixture
        .lock_json
        .replace("\"public_keys\":{\"test\":", "\"public_keys\":{\"other\":");
    let error = Registry::new(&lock, &fixture.options()).unwrap_err();
    assert!(error.to_string().contains("not signed"), "{error}");
}

#[test]
fn a_mirror_must_be_https_file_or_loopback() {
    assert!(network::ReleaseBase::parse("https://mirror.example/basemind").is_ok());
    assert!(network::ReleaseBase::parse("file:///srv/basemind").is_ok());
    assert!(network::ReleaseBase::parse("http://127.0.0.1:8080").is_ok());
    assert!(network::ReleaseBase::parse("http://localhost:8080/base/").is_ok());
    assert!(network::ReleaseBase::parse("http://[::1]:8080").is_ok());
    for refused in [
        "",
        "mirror.example/basemind",
        "http://mirror.example/basemind",
        "ftp://mirror.example",
        "https://",
    ] {
        assert!(
            network::ReleaseBase::parse(refused).is_err(),
            "`{refused}` should be refused"
        );
    }
    assert_eq!(
        network::ReleaseBase::parse("https://mirror.example/base/")
            .unwrap()
            .as_str(),
        "https://mirror.example/base"
    );
}

#[test]
fn a_percent_encoded_archive_name_is_refused() {
    let fixture = fixture();
    let lock = fixture
        .lock_json
        .replace(&format!("demo-{TARGET}.tar.gz"), "a%2F..%2F..%2Fetc%2Fpasswd");
    let error = Registry::new(&lock, &fixture.options()).unwrap_err();
    assert!(error.to_string().contains("plain archive file name"), "{error}");
}

#[test]
fn a_lock_entry_url_that_is_not_secure_is_refused() {
    let fixture = fixture();
    let lock = fixture
        .lock_json
        .replace("\"url\":\"https://github.com/", "\"url\":\"http://github.com/");
    let options = RegistryOptions {
        release_base: None,
        ..fixture.options()
    };
    let error = Registry::new(&lock, &options).unwrap_err();
    assert!(error.to_string().contains("plain http"), "{error}");
}

#[test]
fn a_helper_manager_is_built_over_the_verified_cache() {
    let fixture = fixture();
    let registry = Registry::new(&fixture.lock_json, &fixture.options()).unwrap();
    registry.install("demo").unwrap();
    let session = HelperSession {
        component: "demo".to_owned(),
        restart_budget: 2,
        timeout: std::time::Duration::from_secs(5),
        session: None,
        on_restart: None,
        env_passthrough: Vec::new(),
    };
    let manager = registry
        .helper_manager(&session)
        .expect("a manager for the verified cache");
    let plain = |path: &std::path::Path| -> std::path::PathBuf {
        let text = path.to_string_lossy();
        std::path::PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned())
    };
    assert_eq!(plain(manager.cache_root()), plain(&fixture.root.join("cache")));
}
