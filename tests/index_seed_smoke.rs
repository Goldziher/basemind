//! End-to-end tests for `basemind index export` / `import`: a first scan after an import reports
//! every file unchanged, an archive of another format is refused before anything is written, a
//! tampered entry and a `..` path are rejected, and vectors of another model need `--no-vectors`.
//!
//! Each process runs with a throwaway `BASEMIND_DATA_HOME`, so no test touches a real cache.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use basemind::config::ConfigV1;
use basemind::data_root::DataRoot;
use basemind::engine::{Engine, EngineConfig};
use basemind::scanner::{EmbedMode, ScanSource};
use basemind::store::{Store, VIEW_WORKING};
use serde_json::Value;
use tempfile::TempDir;

struct Homes {
    _source: TempDir,
    _target: TempDir,
    source: PathBuf,
    target: PathBuf,
}

fn homes() -> Homes {
    let source = tempfile::tempdir().expect("source tempdir");
    let target = tempfile::tempdir().expect("target tempdir");
    Homes {
        source: source.path().join("data"),
        target: target.path().join("data"),
        _source: source,
        _target: target,
    }
}

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_basemind"));
    command
        .env("BASEMIND_DATA_HOME", home)
        .env("BASEMIND_COMMS_DIR", home.join("comms"))
        .env("RUST_LOG", "warn")
        .env("BASEMIND_NO_AUTOSPAWN", "1")
        .env("BASEMIND_ALLOW_ANY_ROOT", "1");
    command
}

fn run(command: &mut Command) -> Output {
    command.output().expect("run basemind")
}

fn run_ok(command: &mut Command) -> Output {
    let output = run(command);
    assert!(
        output.status.success(),
        "basemind failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn repo() -> TempDir {
    let dir = tempfile::tempdir().expect("repo tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::write(
        dir.path().join("src/alpha.rs"),
        "pub fn alpha(n: i32) -> i32 {\n    n + 1\n}\n\npub struct Beta {\n    pub x: i32,\n}\n",
    )
    .expect("alpha");
    fs::write(
        dir.path().join("src/gamma.rs"),
        "use crate::alpha::alpha;\n\npub fn caller() -> i32 {\n    alpha(1) + alpha(2)\n}\n",
    )
    .expect("gamma");
    dir
}

fn scan(root: &Path, home: &Path) -> Value {
    scan_with(root, home, &[])
}

fn scan_with(root: &Path, home: &Path, extra: &[&str]) -> Value {
    let mut command = cli(home);
    command.args(["--root", root.to_str().expect("utf8 root"), "scan", "--json"]);
    command.args(extra);
    let output = run_ok(&mut command);
    serde_json::from_slice(&output.stdout).expect("scan json")
}

fn status(root: &Path, home: &Path, extra: &[&str]) -> Value {
    let mut command = cli(home);
    command.args(["--root", root.to_str().expect("utf8 root"), "status", "--json"]);
    command.args(extra);
    let output = run_ok(&mut command);
    serde_json::from_slice(&output.stdout).expect("status json")
}

fn export(root: &Path, home: &Path, archive: &Path) -> Value {
    let output = run_ok(cli(home).args([
        "--root",
        root.to_str().expect("utf8 root"),
        "index",
        "export",
        archive.to_str().expect("utf8 archive"),
        "--json",
    ]));
    serde_json::from_slice(&output.stdout).expect("export json")
}

fn import(root: &Path, home: &Path, archive: &Path, extra: &[&str]) -> Output {
    let mut command = cli(home);
    command.args([
        "--root",
        root.to_str().expect("utf8 root"),
        "index",
        "import",
        archive.to_str().expect("utf8 archive"),
    ]);
    command.args(extra);
    run(&mut command)
}

/// Every file under `root` and its bytes, or an empty map when the directory is absent.
fn fingerprint(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => {
                    files.insert(path.clone(), fs::read(&path).expect("read fingerprinted file"));
                }
                _ => {}
            }
        }
    }
    files
}

fn archive_entries(archive: &Path) -> Vec<(String, Vec<u8>)> {
    let file = fs::File::open(archive).expect("open archive");
    let mut archive = tar::Archive::new(file);
    let mut entries = Vec::new();
    for entry in archive.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let path = entry.path().expect("path").to_string_lossy().into_owned();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut bytes).expect("read entry");
        entries.push((path, bytes));
    }
    entries
}

fn write_archive(archive: &Path, entries: &[(String, Vec<u8>)]) {
    let dir = archive.parent().expect("archive dir");
    let file = tempfile::NamedTempFile::new_in(dir).expect("temp archive");
    {
        let mut builder = tar::Builder::new(file.as_file());
        for (path, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(&mut header, path, bytes.as_slice())
                .expect("append entry");
        }
        builder.finish().expect("finish archive");
    }
    file.persist(archive).expect("replace archive");
}

fn add_raw_entry(archive: &Path, path: &str, bytes: &[u8]) {
    let entries = archive_entries(archive);
    let dir = archive.parent().expect("archive dir");
    let file = tempfile::NamedTempFile::new_in(dir).expect("temp archive");
    {
        let mut builder = tar::Builder::new(file.as_file());
        for (name, payload) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            builder
                .append_data(&mut header, name, payload.as_slice())
                .expect("copy entry");
        }
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        let raw = path.as_bytes();
        header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
        header.set_cksum();
        builder.append(&header, bytes).expect("append raw");
        builder.finish().expect("finish archive");
    }
    file.persist(archive).expect("replace archive");
}

/// The one group directory of `home` (a fresh home has exactly one).
fn group_dir(home: &Path) -> PathBuf {
    let groups = home.join("cache/groups");
    let mut entries = fs::read_dir(&groups).expect("groups").flatten();
    entries.next().expect("one group").path()
}

/// The first file named `name` anywhere under `root`.
fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() && entry.file_name() == name => return Some(path),
                _ => {}
            }
        }
    }
    None
}

#[test]
fn an_imported_index_reports_every_file_unchanged_on_the_first_scan() {
    let homes = homes();
    let repo = repo();
    let first = scan(repo.path(), &homes.source);
    assert_eq!(first["updated"], 2, "{first}");
    let archive = homes._source.path().join("seed.tar");
    let exported = export(repo.path(), &homes.source, &archive);
    assert!(exported["blobs"].as_u64().expect("blobs") >= 2, "{exported}");
    assert!(exported["entries"].as_u64().expect("entries") >= 2, "{exported}");

    let imported = import(repo.path(), &homes.target, &archive, &[]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let second = scan(repo.path(), &homes.target);
    assert_eq!(second["updated"], 0, "{second}");
    assert_eq!(second["removed"], 0, "{second}");
    assert_eq!(second["skipped_unchanged"], 2, "{second}");
}

#[test]
fn an_import_under_another_workspace_id_rebinds_the_view_and_scans_unchanged() {
    let homes = homes();
    let repo = repo();
    let first = scan(repo.path(), &homes.source);
    assert_eq!(first["updated"], 2, "{first}");
    let archive = homes._source.path().join("seed.tar");
    export(repo.path(), &homes.source, &archive);
    let imported_ids = ["--workspace-id", "imported-ws", "--group-id", "imported-group"];

    let imported = import(repo.path(), &homes.target, &archive, &imported_ids);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );

    // The imported map says where it came from before any scan touches it.
    let before = status(repo.path(), &homes.target, &imported_ids);
    assert_eq!(before["workspace_id"], "imported-ws", "{before}");
    assert_eq!(before["group_id"], "imported-group", "{before}");
    assert_eq!(before["file_count"], 2, "{before}");
    assert_eq!(before["provenance"]["origin"], "imported", "{before}");
    let history = before["provenance"]["history"].as_array().expect("provenance history");
    assert!(
        history
            .iter()
            .any(|step| step["origin"] == "imported" && step["archive_digest"].is_string()),
        "an imported pass should name the archive: {before}"
    );

    // The rebind moved the view record from the exporter's id to the target's, so a scan under the
    // target ids finds the imported map instead of rebuilding it.
    let second = scan_with(repo.path(), &homes.target, &imported_ids);
    assert_eq!(second["updated"], 0, "{second}");
    assert_eq!(second["removed"], 0, "{second}");
    assert_eq!(second["skipped_unchanged"], 2, "{second}");

    let after = status(repo.path(), &homes.target, &imported_ids);
    assert_eq!(after["file_count"], 2, "{after}");
    assert_eq!(after["provenance"]["origin"], "imported", "{after}");

    // The import lives under the target id only; the root-derived workspace is untouched.
    let default = status(repo.path(), &homes.target, &[]);
    assert_eq!(default["file_count"], 0, "{default}");
}

#[test]
fn an_export_of_an_incremental_index_applies_and_rebases_its_delta_log() {
    let homes = homes();
    let repo = repo();
    // A delta log is appended by a store that already holds a base map, so the full and incremental
    // passes share one open store (a fresh CLI `rescan` writes the base again).
    let mut engine_config = EngineConfig::default();
    engine_config.data_root = DataRoot::new(&homes.source);
    engine_config.trust.allow_any_root = true;
    let _engine = Engine::new(engine_config).expect("in-process engine on the source data home");
    let config = ConfigV1::with_defaults();
    let mut store = Store::open(repo.path(), VIEW_WORKING).expect("open source store");
    let first = basemind::scanner::scan(
        repo.path(),
        &mut store,
        &config,
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        basemind::scan_retrieval::Retrieval::none(),
    )
    .expect("full scan");
    assert_eq!(first.stats.updated, 2, "{first:?}");

    // An incremental pass writes the changed entry to `index.delta` instead of the base map.
    let alpha = repo.path().join("src/alpha.rs");
    fs::write(
        &alpha,
        "pub fn alpha(n: i32) -> i32 {\n    n + 100\n}\n\npub struct Beta {\n    pub x: i32,\n}\n",
    )
    .expect("edit alpha");
    let rescanned = basemind::scanner::scan_paths(
        repo.path(),
        &mut store,
        &config,
        &[alpha],
        EmbedMode::Deferred,
        basemind::scan_retrieval::Retrieval::none(),
    )
    .expect("incremental scan");
    assert_eq!(rescanned.stats.updated, 1, "{rescanned:?}");
    drop(store);

    let delta = find_file(&homes.source, "index.delta").expect("the incremental scan wrote a delta log");
    assert!(
        fs::metadata(&delta).expect("delta metadata").len() > 0,
        "the delta log is empty at {}",
        delta.display()
    );

    // The export applies the log into one base map, so the archive's base carries the edited entry
    // and no log stamped with the exporter's base.
    let archive = homes._source.path().join("seed.tar");
    export(repo.path(), &homes.source, &archive);
    let imported = import(repo.path(), &homes.target, &archive, &[]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    assert!(
        find_file(&homes.target, "index.delta").is_none(),
        "the import carried a log stamped with the exporter's base"
    );

    let second = scan(repo.path(), &homes.target);
    assert_eq!(second["updated"], 0, "{second}");
    assert_eq!(second["removed"], 0, "{second}");
    assert_eq!(second["skipped_unchanged"], 2, "{second}");
}

#[test]
fn an_archive_of_another_format_is_refused_naming_both_versions_and_writes_nothing() {
    let homes = homes();
    let repo = repo();
    scan(repo.path(), &homes.source);
    let archive = homes._source.path().join("seed.tar");
    export(repo.path(), &homes.source, &archive);
    let mut entries = archive_entries(&archive);
    let manifest: Value = serde_json::from_slice(&entries[0].1).expect("manifest json");
    let blob_format = manifest["blob_format"].as_u64().expect("blob format");
    let mut stale = manifest.clone();
    stale["blob_format"] = Value::from(blob_format + 1);
    entries[0].1 = serde_json::to_vec(&stale).expect("json");
    write_archive(&archive, &entries);
    let before = fingerprint(&homes.target);

    let output = import(repo.path(), &homes.target, &archive, &[]);

    assert!(!output.status.success(), "import accepted a stale format");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("blob format"), "{stderr}");
    assert!(stderr.contains(&(blob_format + 1).to_string()), "{stderr}");
    assert!(stderr.contains(&blob_format.to_string()), "{stderr}");
    assert_eq!(fingerprint(&homes.target), before);
}

#[test]
fn a_tampered_entry_and_a_parent_path_are_rejected_without_writing() {
    let homes = homes();
    let repo = repo();
    scan(repo.path(), &homes.source);
    let archive = homes._source.path().join("seed.tar");
    export(repo.path(), &homes.source, &archive);

    let mut entries = archive_entries(&archive);
    let blob = entries
        .iter_mut()
        .find(|(path, _)| path.starts_with("blobs/"))
        .expect("a blob entry");
    blob.1.push(b'!');
    write_archive(&archive, &entries);
    let before = fingerprint(&homes.target);
    let output = import(repo.path(), &homes.target, &archive, &[]);
    assert!(!output.status.success(), "import accepted a tampered blob");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("refused"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fingerprint(&homes.target), before);

    export(repo.path(), &homes.source, &archive);
    add_raw_entry(&archive, "group/../../escape.sst", b"escape");
    let output = import(repo.path(), &homes.target, &archive, &[]);
    assert!(!output.status.success(), "import accepted a parent path");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("outside the archive"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fingerprint(&homes.target), before);
}

#[test]
fn vectors_of_another_embedding_model_are_refused_unless_excluded() {
    let homes = homes();
    let repo = repo();
    scan(repo.path(), &homes.source);
    let vector_dir = group_dir(&homes.source).join("code-lance/balanced-4-abcdef01");
    fs::create_dir_all(&vector_dir).expect("vector dir");
    fs::write(
        vector_dir.join("meta.json"),
        br#"{"dim":4,"embedding_model":"balanced","schema_ver":1001}"#,
    )
    .expect("vector meta");
    let archive = homes._source.path().join("seed.tar");
    let exported = export(repo.path(), &homes.source, &archive);
    assert_eq!(exported["vectors"], true, "{exported}");

    let other = tempfile::tempdir().expect("other root");
    fs::write(
        other.path().join("basemind.toml"),
        "\"$schema\" = \"v1\"\n\n[documents]\nembedding_preset = \"multilingual\"\n",
    )
    .expect("config");
    let before = fingerprint(&homes.target);
    let output = import(other.path(), &homes.target, &archive, &[]);
    assert!(!output.status.success(), "import accepted another model");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("embedding model"), "{stderr}");
    assert!(stderr.contains("balanced"), "{stderr}");
    assert!(stderr.contains("multilingual"), "{stderr}");
    assert_eq!(fingerprint(&homes.target), before);

    let output = import(other.path(), &homes.target, &archive, &["--no-vectors"]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        !group_dir(&homes.target).join("code-lance").exists(),
        "the excluded vector payload was placed"
    );
}
