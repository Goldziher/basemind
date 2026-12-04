use super::*;
use crate::store_blob_codec::{BlobKind, encode_prefix};

fn data_home() -> (tempfile::TempDir, DataRoot) {
    let dir = tempfile::tempdir().expect("temp dir");
    let data = DataRoot::new(dir.path().join("home"));
    (dir, data)
}

/// A blob envelope of this binary's schema carrying `payload`, named for the source content `seed`.
fn blob(seed: &str, payload: &[u8]) -> (String, Vec<u8>) {
    let mut bytes = Vec::new();
    encode_prefix(BlobKind::Single, crate::extract::SCHEMA_VER, &mut bytes);
    bytes.extend_from_slice(payload);
    (format!("{}.fm.msgpack", blake3_hex(seed.as_bytes())), bytes)
}

fn place_blob(data: &DataRoot, name: &str, bytes: &[u8]) {
    let stem = blob_stem(name).expect("blob name");
    let path = blob_path(&data.global_blobs_dir(), stem, &name[stem.len()..]);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
    std::fs::write(path, bytes).expect("write blob");
}

fn record(name: &str, bytes: &[u8]) -> ManifestBlob {
    ManifestBlob {
        name: name.to_string(),
        size: bytes.len() as u64,
        blake3: blake3_hex(bytes),
    }
}

fn manifest(blobs: Vec<ManifestBlob>) -> Manifest {
    Manifest {
        archive_layout: ARCHIVE_LAYOUT,
        blob_schema: crate::extract::SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        blobs,
    }
}

/// An archive of `manifest` and the raw `entries` (path, bytes), written without the checks the
/// exporter makes, so a test can build one it would never write.
fn craft(path: &Path, manifest: &Manifest, entries: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).expect("create archive");
    let mut builder = tar::Builder::new(file);
    append_entry(
        &mut builder,
        MANIFEST_NAME,
        &serde_json::to_vec(manifest).expect("json"),
    )
    .expect("manifest");
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(bytes.len() as u64);
        header.set_mode(ENTRY_MODE);
        let raw = name.as_bytes();
        header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
        header.set_cksum();
        builder.append(&header, *bytes).expect("append");
    }
    builder.finish().expect("finish");
}

fn namespace_is_untouched(data: &DataRoot) -> bool {
    !data.global_blobs_dir().exists()
}

#[test]
fn an_exported_namespace_imports_into_a_fresh_data_home_byte_for_byte() {
    let (source_dir, source) = data_home();
    let (_target_dir, target) = data_home();
    let blobs = [blob("one", b"first"), blob("two", b"second"), blob("three", b"third")];
    for (name, bytes) in &blobs {
        place_blob(&source, name, bytes);
    }
    let archive = source_dir.path().join("seed.tar");

    let exported = export_archive(&source, &archive).expect("export");
    let imported = import_archive(&target, &archive, ImportLimits::default()).expect("import");

    assert_eq!(exported.blobs, 3);
    assert_eq!(exported.skipped, 0);
    assert_eq!(imported.imported, 3);
    assert_eq!(imported.already_present, 0);
    assert_eq!(imported.bytes, exported.bytes);
    for (name, bytes) in &blobs {
        let stem = blob_stem(name).expect("blob name");
        let path = blob_path(&target.global_blobs_dir(), stem, &name[stem.len()..]);
        assert_eq!(&std::fs::read(path).expect("imported blob"), bytes, "{name}");
    }
}

#[test]
fn export_leaves_out_a_file_that_is_not_a_blob_of_this_schema() {
    let (dir, source) = data_home();
    let (name, bytes) = blob("kept", b"payload");
    place_blob(&source, &name, &bytes);
    place_blob(
        &source,
        &format!("{}.fm.msgpack", blake3_hex(b"raw")),
        b"legacy raw msgpack",
    );

    let report = export_archive(&source, &dir.path().join("seed.tar")).expect("export");

    assert_eq!((report.blobs, report.skipped), (1, 1));
}

#[test]
fn importing_twice_keeps_the_blobs_already_present() {
    let (dir, source) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", b"payload");
    place_blob(&source, &name, &bytes);
    let archive = dir.path().join("seed.tar");
    export_archive(&source, &archive).expect("export");

    import_archive(&target, &archive, ImportLimits::default()).expect("first import");
    let again = import_archive(&target, &archive, ImportLimits::default()).expect("second import");

    assert_eq!((again.imported, again.already_present), (0, 1));
}

#[test]
fn a_blob_whose_content_changed_under_its_name_is_refused_and_nothing_is_written() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (good_name, good) = blob("good", b"payload");
    let (bad_name, bad) = blob("bad", b"payload");
    let tampered = [bad.as_slice(), b"!"].concat();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&good_name, &good), record(&bad_name, &bad)]),
        &[
            (&format!("blobs/{good_name}"), &good),
            (&format!("blobs/{bad_name}"), &tampered),
        ],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("tampered");

    assert!(matches!(error, ArchiveError::BadBlob { .. }), "{error}");
    assert!(namespace_is_untouched(&target));
}

#[test]
fn a_same_sized_tampered_blob_fails_the_digest() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, original) = blob("one", b"payload");
    let (_, other) = blob("one", b"PAYLOAD");
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&name, &original)]),
        &[(&format!("blobs/{name}"), &other)],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("tampered");

    assert!(error.to_string().contains("manifest digest"), "{error}");
    assert!(namespace_is_untouched(&target));
}

#[test]
fn a_blob_that_is_no_envelope_of_this_schema_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let name = format!("{}.fm.msgpack", blake3_hex(b"one"));
    let garbage = b"not an envelope".to_vec();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&name, &garbage)]),
        &[(&format!("blobs/{name}"), &garbage)],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("refused");

    assert!(error.to_string().contains("not a blob envelope"), "{error}");
    assert!(namespace_is_untouched(&target));
}

#[test]
fn an_entry_path_with_a_parent_component_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", b"payload");
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&name, &bytes)]),
        &[(&format!("blobs/../../{name}"), &bytes)],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("traversal");

    assert!(matches!(error, ArchiveError::UnsafePath(_)), "{error}");
    assert!(namespace_is_untouched(&target));
}

#[test]
fn an_absolute_entry_path_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", b"payload");
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&name, &bytes)]),
        &[(&format!("/etc/{name}"), &bytes)],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("absolute");

    assert!(matches!(error, ArchiveError::UnsafePath(_)), "{error}");
}

#[test]
fn an_entry_the_manifest_does_not_list_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", b"payload");
    let archive = dir.path().join("seed.tar");
    craft(&archive, &manifest(Vec::new()), &[(&format!("blobs/{name}"), &bytes)]);

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("unlisted");

    assert!(matches!(error, ArchiveError::UnexpectedEntry { .. }), "{error}");
}

#[test]
fn an_entry_outside_the_blob_directory_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(Vec::new()),
        &[("workspaces/key/index.msgpack", b"x")],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("outside");

    assert!(matches!(error, ArchiveError::UnexpectedEntry { .. }), "{error}");
}

#[test]
fn a_listed_blob_missing_from_the_archive_fails_the_import_whole() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (one, one_bytes) = blob("one", b"payload");
    let (two, two_bytes) = blob("two", b"payload");
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&one, &one_bytes), record(&two, &two_bytes)]),
        &[(&format!("blobs/{one}"), &one_bytes)],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("incomplete");

    assert!(matches!(error, ArchiveError::Incomplete { missing: 1 }), "{error}");
    assert!(namespace_is_untouched(&target));
}

#[test]
fn an_archive_over_the_byte_bound_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", &[7; 64]);
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![record(&name, &bytes)]),
        &[(&format!("blobs/{name}"), &bytes)],
    );

    let error = import_archive(&target, &archive, ImportLimits { max_bytes: 16 }).expect_err("too large");

    assert!(matches!(error, ArchiveError::TooLarge { limit: 16 }), "{error}");
    assert!(namespace_is_untouched(&target));
}

#[test]
fn an_entry_larger_than_the_manifest_says_is_refused_before_it_is_read() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", b"payload");
    let mut understated = record(&name, &bytes);
    understated.size = 1;
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &manifest(vec![understated]),
        &[(&format!("blobs/{name}"), &bytes)],
    );

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("size lie");

    assert!(error.to_string().contains("the manifest says 1"), "{error}");
}

#[test]
fn a_format_mismatch_names_both_sides_and_writes_nothing() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    let mut stale = manifest(Vec::new());
    stale.blob_schema = crate::extract::SCHEMA_VER + 1;
    craft(&archive, &stale, &[]);

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("mismatch");

    let message = error.to_string();
    assert!(message.contains("blob schema"), "{message}");
    assert!(
        message.contains(&(crate::extract::SCHEMA_VER + 1).to_string()),
        "{message}"
    );
    assert!(
        message.contains(&format!("uses {}", crate::extract::SCHEMA_VER)),
        "{message}"
    );
    assert!(!target.cache_dir().exists());
}

#[test]
fn an_archive_of_another_layout_or_epoch_is_refused() {
    let current = manifest(Vec::new());
    assert!(check_compatible(&current).is_ok());

    let mut layout = current.clone();
    layout.archive_layout += 1;
    let mut epoch = current;
    epoch.extract_epoch += 1;

    for (stale, what) in [(layout, "archive layout"), (epoch, "extract epoch")] {
        let error = check_compatible(&stale).expect_err("mismatch");
        assert!(error.to_string().contains(what), "{error}");
    }
}

#[test]
fn an_archive_that_does_not_start_with_the_manifest_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, bytes) = blob("one", b"payload");
    let archive = dir.path().join("seed.tar");
    let file = std::fs::File::create(&archive).expect("create");
    let mut builder = tar::Builder::new(file);
    append_entry(&mut builder, &format!("blobs/{name}"), &bytes).expect("append");
    builder.finish().expect("finish");

    let error = import_archive(&target, &archive, ImportLimits::default()).expect_err("no manifest");

    assert!(matches!(error, ArchiveError::Manifest(_)), "{error}");
}

#[test]
fn is_blob_name_accepts_only_a_lowercase_hash_with_a_known_suffix() {
    let hash = blake3_hex(b"x");
    for (name, expected) in [
        (format!("{hash}.fm.msgpack"), true),
        (format!("{hash}.doc.msgpack"), true),
        (format!("{hash}.chunk.msgpack"), true),
        (format!("{hash}.rref.msgpack"), true),
        (format!("{}.fm.msgpack", hash.to_uppercase()), false),
        (format!("{}.fm.msgpack", &hash[..63]), false),
        (format!("../{hash}.fm.msgpack"), false),
        (format!("{hash}.tmp"), false),
        ("manifest.json".to_string(), false),
    ] {
        assert_eq!(is_blob_name(&name), expected, "{name}");
    }
}
