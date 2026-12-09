use std::path::Path;

use super::*;
use crate::store::Index;
use crate::store_blob_codec::{BlobKind, encode_prefix};
use crate::workspace_id::{GroupId, WorkspaceId};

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

fn record(name: &str, bytes: &[u8]) -> ManifestBlob {
    ManifestBlob {
        name: name.to_string(),
        size: bytes.len() as u64,
        blake3: blake3_hex(bytes),
    }
}

fn entry(path: &str, bytes: &[u8]) -> ManifestEntry {
    ManifestEntry {
        path: path.to_string(),
        size: bytes.len() as u64,
        blake3: blake3_hex(bytes),
    }
}

const VIEW_MAP: &[u8] = b"file map";
const GROUP_FILE: &[u8] = b"group index";

fn manifest(blobs: Vec<ManifestBlob>, entries: Vec<ManifestEntry>) -> Manifest {
    Manifest {
        archive_layout: ARCHIVE_LAYOUT,
        blob_format: crate::version::BLOB_FORMAT,
        index_format: crate::version::INDEX_FORMAT,
        git_cache_format: crate::version::GIT_CACHE_FORMAT,
        git_history_format: crate::version::GIT_HISTORY_FORMAT,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        resolve_epoch: crate::intel::model::RESOLVE_EPOCH,
        model_key: "balanced".to_string(),
        vectors: false,
        workspace_id: "ws".to_string(),
        group_id: "group".to_string(),
        view: "working".to_string(),
        blobs,
        entries,
    }
}

/// A manifest with the view map and one group file, as every real archive has.
fn listed(blobs: Vec<ManifestBlob>) -> Manifest {
    manifest(
        blobs,
        vec![
            entry(VIEW_MAP_ENTRY, VIEW_MAP),
            entry("group/index.fjall/one.sst", GROUP_FILE),
        ],
    )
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

fn options() -> ImportOptions<'static> {
    ImportOptions {
        workspace: "ws",
        group: "group",
        view: "working",
        model_key: "balanced",
        exclude_vectors: false,
        limits: ImportLimits::default(),
    }
}

fn archive_entries(blobs: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8])> {
    let mut entries: Vec<(&str, &[u8])> = vec![(VIEW_MAP_ENTRY, VIEW_MAP), ("group/index.fjall/one.sst", GROUP_FILE)];
    for (name, bytes) in blobs {
        entries.push((Box::leak(format!("blobs/{name}").into_boxed_str()), bytes));
    }
    entries
}

/// An empty but real group database plus a view record, so an export/import roundtrip has an index
/// to carry.
fn group_index(data: &DataRoot, workspace: &str, view: &str) -> (GroupId, u64, u32) {
    let group = GroupId::from_validated("group");
    let group_dir = data.group_index_dir_of(&group);
    std::fs::create_dir_all(&group_dir).expect("group dir");
    let db_dir = crate::store_layout::group_db_dir_in(&group_dir);
    let group_db = crate::index::group::GroupDb::open_shared(&db_dir, || Ok(Box::new(()))).expect("open group");
    let claim = group_db.claim_view(workspace, view).expect("claim view");
    let view_id = claim.id();
    let incarnation = group_db.incarnation();
    drop(claim);
    drop(group_db);
    (group, incarnation, view_id)
}

fn write_view_map(data: &DataRoot, workspace: &str, view: &str, incarnation: u64, view_id: u32) {
    let view_dir = data
        .workspace_cache_dir_of(&WorkspaceId::from_validated(workspace))
        .join(VIEWS_DIR)
        .join(view);
    std::fs::create_dir_all(&view_dir).expect("view dir");
    let mut map = Index::empty();
    map.group_incarnation = incarnation;
    map.view_id = view_id;
    let bytes = rmp_serde::to_vec_named(&map).expect("serialize map");
    std::fs::write(view_dir.join(crate::store::INDEX_FILE), bytes).expect("write map");
}

#[test]
fn an_exported_index_imports_under_another_workspace_and_keeps_its_rows() {
    let (source_dir, source) = data_home();
    let (_target_dir, target) = data_home();
    let (_group, incarnation, view_id) = group_index(&source, "ws", "working");
    write_view_map(&source, "ws", "working", incarnation, view_id);
    let identity = StoreIdentity {
        workspace: WorkspaceId::from_validated("ws"),
        group: GroupId::from_validated("group"),
    };
    let archive = source_dir.path().join("seed.tar");
    let exported = export_archive(
        &source,
        &archive,
        ExportOptions {
            identity: &identity,
            view: "working",
            include_vectors: false,
            model_key: "balanced".to_string(),
        },
    )
    .expect("export");
    assert!(exported.entries >= 3, "{:?}", exported);

    let imported = import_archive(
        &target,
        &archive,
        ImportOptions {
            workspace: "ws2",
            group: "group2",
            ..options()
        },
    )
    .expect("import");

    assert_eq!(imported.entries, exported.entries);
    let target_group = target.group_index_dir_of(&GroupId::from_validated("group2"));
    let target_db = crate::store_layout::group_db_dir_in(&target_group);
    let group_db = crate::index::group::GroupDb::open_shared(&target_db, || Ok(Box::new(()))).expect("open target");
    assert_eq!(group_db.view_id("ws2", "working").expect("view id"), Some(view_id));
    assert_eq!(group_db.view_id("ws", "working").expect("old view id"), None);
    let map = crate::store::read_index(
        &target
            .workspace_cache_dir_of(&WorkspaceId::from_validated("ws2"))
            .join(VIEWS_DIR)
            .join("working"),
    )
    .expect("read map")
    .expect("map");
    assert_eq!((map.group_incarnation, map.view_id), (incarnation, view_id));
}

#[test]
fn a_format_mismatch_names_both_sides_and_writes_nothing() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    let mut stale = manifest(Vec::new(), Vec::new());
    stale.blob_format = crate::version::BLOB_FORMAT + 1;
    craft(&archive, &stale, &[]);

    let error = import_archive(&target, &archive, options()).expect_err("mismatch");

    let message = error.to_string();
    assert!(message.contains("blob format"), "{message}");
    assert!(
        message.contains(&(crate::version::BLOB_FORMAT + 1).to_string()),
        "{message}"
    );
    assert!(
        message.contains(&format!("uses {}", crate::version::BLOB_FORMAT)),
        "{message}"
    );
    assert!(!target.cache_dir().exists());
}

#[test]
fn an_archive_of_another_layout_or_epoch_is_refused() {
    let current = manifest(Vec::new(), Vec::new());
    assert!(check_compatible(&current).is_ok());

    let mut layout = current.clone();
    layout.archive_layout += 1;
    let mut index = current.clone();
    index.index_format += 1;
    let mut extract = current.clone();
    extract.extract_epoch += 1;
    let mut resolve = current;
    resolve.resolve_epoch += 1;

    for (stale, what) in [
        (layout, "archive layout"),
        (index, "index format"),
        (extract, "extract epoch"),
        (resolve, "resolve epoch"),
    ] {
        let error = check_compatible(&stale).expect_err("mismatch");
        assert!(error.to_string().contains(what), "{error}");
    }
}

#[test]
fn an_archive_for_another_embedding_model_is_refused_unless_vectors_are_excluded() {
    let mut model = manifest(Vec::new(), Vec::new());
    model.vectors = true;
    model.model_key = "multilingual@aaaa".to_string();

    let error = check_model(&model, "balanced@bbbb", false).expect_err("model");
    assert!(matches!(error, ArchiveError::VectorModelMismatch { .. }), "{error}");
    assert!(error.to_string().contains("multilingual@aaaa"), "{error}");
    assert!(error.to_string().contains("balanced@bbbb"), "{error}");
    assert!(check_model(&model, "balanced@bbbb", true).is_ok());
    assert!(check_model(&model, "multilingual@aaaa", false).is_ok());
}

#[test]
fn an_archive_of_another_view_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let mut staged = listed(Vec::new());
    staged.view = "staged".to_string();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &staged,
        &[(VIEW_MAP_ENTRY, VIEW_MAP), ("group/index.fjall/one.sst", GROUP_FILE)],
    );

    let error = import_archive(&target, &archive, options()).expect_err("view");

    assert!(matches!(error, ArchiveError::ViewMismatch { .. }), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn a_vector_entry_in_an_archive_that_declares_no_vectors_is_refused() {
    let mut no_vectors = manifest(Vec::new(), Vec::new());
    no_vectors.vectors = false;
    no_vectors.entries = vec![
        entry(VIEW_MAP_ENTRY, VIEW_MAP),
        entry("group/index.fjall/one.sst", GROUP_FILE),
        entry("group/code-lance/model-4-abcd/meta.json", b"{}"),
    ];

    let error = check_listing(&no_vectors, ImportLimits::default()).expect_err("vectors");

    assert!(error.to_string().contains("carries no vectors"), "{error}");
}

#[test]
fn a_blob_whose_content_changed_under_its_name_is_refused_and_nothing_is_written() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (good_name, good) = blob("good", b"payload");
    let (bad_name, bad) = blob("bad", b"payload");
    let tampered = [bad.as_slice(), b"!"].concat();
    let archive = dir.path().join("seed.tar");
    let blobs = [(good_name.clone(), good), (bad_name.clone(), bad)];
    let mut entries = archive_entries(&blobs);
    let bad_path = format!("blobs/{bad_name}");
    for (path, bytes) in entries.iter_mut() {
        if *path == bad_path {
            *bytes = &tampered;
        }
    }
    craft(
        &archive,
        &listed(vec![record(&good_name, &blobs[0].1), record(&bad_name, &blobs[1].1)]),
        &entries,
    );

    let error = import_archive(&target, &archive, options()).expect_err("tampered");

    assert!(matches!(error, ArchiveError::BadBlob { .. }), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn a_same_sized_tampered_blob_fails_the_digest() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let (name, original) = blob("one", b"payload");
    let (_, other) = blob("one", b"PAYLOAD");
    let archive = dir.path().join("seed.tar");
    let blobs = [(name.clone(), other)];
    craft(
        &archive,
        &listed(vec![record(&name, &original)]),
        &archive_entries(&blobs),
    );

    let error = import_archive(&target, &archive, options()).expect_err("tampered");

    assert!(error.to_string().contains("manifest digest"), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn a_blob_that_is_no_envelope_of_this_schema_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let name = format!("{}.fm.msgpack", blake3_hex(b"one"));
    let garbage = b"not an envelope".to_vec();
    let archive = dir.path().join("seed.tar");
    let blobs = [(name.clone(), garbage)];
    craft(
        &archive,
        &listed(vec![record(&name, &blobs[0].1)]),
        &archive_entries(&blobs),
    );

    let error = import_archive(&target, &archive, options()).expect_err("refused");

    assert!(error.to_string().contains("not a blob envelope"), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn an_entry_path_with_a_parent_component_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &listed(Vec::new()),
        &[(VIEW_MAP_ENTRY, VIEW_MAP), ("group/../../escape.sst", GROUP_FILE)],
    );

    let error = import_archive(&target, &archive, options()).expect_err("traversal");

    assert!(matches!(error, ArchiveError::UnsafePath(_)), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn an_absolute_entry_path_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &listed(Vec::new()),
        &[(VIEW_MAP_ENTRY, VIEW_MAP), ("/etc/escape.sst", GROUP_FILE)],
    );

    let error = import_archive(&target, &archive, options()).expect_err("absolute");

    assert!(matches!(error, ArchiveError::UnsafePath(_)), "{error}");
}

#[test]
fn an_entry_the_manifest_does_not_list_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &listed(Vec::new()),
        &[(VIEW_MAP_ENTRY, VIEW_MAP), ("group/index.fjall/extra.sst", GROUP_FILE)],
    );

    let error = import_archive(&target, &archive, options()).expect_err("unlisted");

    assert!(matches!(error, ArchiveError::UnexpectedEntry { .. }), "{error}");
}

#[test]
fn an_entry_outside_the_allowed_directories_is_rejected() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &listed(Vec::new()),
        &[(VIEW_MAP_ENTRY, VIEW_MAP), ("workspaces/key/index.msgpack", GROUP_FILE)],
    );

    let error = import_archive(&target, &archive, options()).expect_err("outside");

    assert!(matches!(error, ArchiveError::UnexpectedEntry { .. }), "{error}");
}

#[test]
fn a_listed_entry_missing_from_the_archive_fails_the_import_whole() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(&archive, &listed(Vec::new()), &[(VIEW_MAP_ENTRY, VIEW_MAP)]);

    let error = import_archive(&target, &archive, options()).expect_err("incomplete");

    assert!(matches!(error, ArchiveError::Incomplete { missing: 1 }), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn a_tampered_view_map_fails_its_digest() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &listed(Vec::new()),
        &[(VIEW_MAP_ENTRY, b"tampered"), ("group/index.fjall/one.sst", GROUP_FILE)],
    );

    let error = import_archive(&target, &archive, options()).expect_err("tampered entry");

    assert!(matches!(error, ArchiveError::BadEntry { .. }), "{error}");
    assert!(!target.cache_dir().exists());
}

/// A blob is read whole to be placed, and no blob the store writes decompresses past the codec's
/// bound, so a manifest listing one larger is refused before any entry is read.
#[test]
fn a_blob_listed_over_the_codec_bound_is_refused_before_it_is_read() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    let (name, bytes) = blob("big", b"payload");
    let mut record = record(&name, &bytes);
    record.size = MAX_BLOB_BYTES + 1;
    craft(
        &archive,
        &listed(vec![record]),
        &archive_entries(&[(name.clone(), bytes)]),
    );

    let error = import_archive(&target, &archive, options()).expect_err("an oversized blob");

    assert!(
        matches!(&error, ArchiveError::BadBlob { name: refused, reason }
            if *refused == name && reason.contains("larger than")),
        "{error}"
    );
    assert!(!target.cache_dir().exists());
}

#[test]
fn an_archive_over_the_byte_bound_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    craft(
        &archive,
        &listed(Vec::new()),
        &[(VIEW_MAP_ENTRY, VIEW_MAP), ("group/index.fjall/one.sst", GROUP_FILE)],
    );

    let error = import_archive(
        &target,
        &archive,
        ImportOptions {
            limits: ImportLimits { max_bytes: 4 },
            ..options()
        },
    )
    .expect_err("too large");

    assert!(matches!(error, ArchiveError::TooLarge { limit: 4 }), "{error}");
    assert!(!target.cache_dir().exists());
}

#[test]
fn an_archive_that_does_not_start_with_the_manifest_is_refused() {
    let (dir, _) = data_home();
    let (_target_dir, target) = data_home();
    let archive = dir.path().join("seed.tar");
    let file = std::fs::File::create(&archive).expect("create");
    let mut builder = tar::Builder::new(file);
    append_entry(&mut builder, "group/index.fjall/one.sst", GROUP_FILE).expect("append");
    builder.finish().expect("finish");

    let error = import_archive(&target, &archive, options()).expect_err("no manifest");

    assert!(matches!(error, ArchiveError::Manifest(_)), "{error}");
}

#[test]
fn a_workspace_or_group_id_is_held_to_a_safe_directory_name() {
    for id in ["", ".", "..", "Upper", "a/b", "a\\b"] {
        assert!(safe_id("workspace id", id).is_err(), "{id}");
    }
    for id in ["ws", "group-1", "0.35_rc1"] {
        assert!(safe_id("workspace id", id).is_ok(), "{id}");
    }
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

#[test]
fn an_entry_name_must_be_plain_components_joined_by_single_slashes() {
    for plain in ["manifest.json", "group/file.sst", "a/b/c"] {
        assert_eq!(entry_name(Path::new(plain)).as_deref().ok(), Some(plain), "{plain}");
    }
    for bad in ["a/./b", "./a", "a/b/.", "a//b", "a/b/", "a/../b", "/a"] {
        assert!(
            matches!(entry_name(Path::new(bad)), Err(ArchiveError::UnsafePath(_))),
            "{bad}"
        );
    }
}
