//! A portable archive of one workspace's index, file map and blobs, to seed another data home.
//!
//! A first scan of a large repository is expensive, and a CI job, a container image or an air-gapped
//! install often starts with an empty data home. `basemind index export` writes one workspace's group
//! index, its view's file map and the blobs those maps reference to a tar; `basemind index import`
//! reads one into the current data home and attaches the index to a target workspace, so the first
//! scan finds every file unchanged instead of walking, hashing and rebuilding the index.
//!
//! Layout (versioned by [`ARCHIVE_LAYOUT`], apart from the on-disk formats): a `manifest.json` entry
//! first, then the entries the manifest lists:
//!
//! - `group/index.fjall/...`: the files of the workspace group's Fjall index, relative to its
//!   database directory, so an archive attaches to whichever release-minor namespace the importing
//!   binary uses. `group/lance/...` and `group/code-lance/...` are its vector stores.
//! - `view/index.msgpack`: the workspace view's file map, written as one base file (its delta log is
//!   applied before export, so the archive never needs the log's base stamp).
//! - `blobs/<name>`: every blob referenced by the file map (`<64 hex>.<tier>.msgpack`), whatever
//!   layout the exporting data home shards its namespace in.
//!
//! The manifest stamps the archive with the format constants it was written under, the workspace and
//! group ids, the view name, the embedding model key, and every entry with its size and BLAKE3
//! digest. Vectors are included by default (the group's `lance/` and `code-lance/` stores); an import
//! refuses an archive whose embedding model key differs from the target's unless `--no-vectors`
//! excludes them.
//!
//! An archive is untrusted input, so an import:
//! - compares the stamps first and refuses a mismatch, naming both sides, before it touches the disk;
//! - compares the embedding model key before staging when vectors are included;
//! - accepts only regular entries named `manifest.json`, `view/index.msgpack`, `group/<safe path>` or
//!   `blobs/<valid blob name>`, rejecting any other path and a path with a `..`, root or prefix
//!   component with its own error;
//! - bounds the bytes it reads ([`ImportLimits::max_bytes`]) and refuses an entry whose size differs
//!   from the manifest's before reading it;
//! - verifies every entry against its manifest digest and every blob against the blob envelope of
//!   this binary's schema, staging all of them under the data home;
//! - refuses a target workspace or group that already holds data, and only then renames the staged
//!   group and view into place, so a failure leaves the data home as it was.
//!
//! A blob's name is the hash of the *source file* it was extracted from, not of its own bytes, so the
//! archive cannot prove the name matches the content: the manifest digest guards the transfer
//! against damage, and the envelope check guards the cache against a blob no reader accepts.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::data_root::DataRoot;
use crate::hashing;
use crate::store_blob_codec::envelope_prefix;
use crate::store_blob_layout::{blob_files, blob_path};
use crate::store_gc::blob_stem;
use crate::store_layout::{GROUP_CODE_LANCE_DIR, GROUP_LANCE_DIR, VIEWS_DIR, group_db_dir_in};
use crate::workspace_id::StoreIdentity;

/// The version of the archive layout: the entry names and the manifest fields. Bumped only when an
/// archive of an older layout could no longer be read.
pub const ARCHIVE_LAYOUT: u32 = 2;

/// The default bound on the bytes one import reads: 32 GiB.
pub const DEFAULT_MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024 * 1024;

/// The most bytes one blob of an archive may take: the bound its decompression already keeps.
const MAX_BLOB_BYTES: u64 = crate::store_blob_codec::MAX_DECOMPRESSED_BLOB_BYTES as u64;

/// The name of the manifest entry, the first of an archive.
const MANIFEST_NAME: &str = "manifest.json";
/// The directory prefix of a blob entry.
const BLOB_PREFIX: &str = "blobs/";
/// The directory prefix of a group-directory entry.
const GROUP_PREFIX: &str = "group/";
/// The one entry of a view: its file map.
const VIEW_MAP_ENTRY: &str = "view/index.msgpack";
/// The most bytes a manifest may take: far above a million-blob listing, far below memory trouble.
const MAX_MANIFEST_BYTES: u64 = 256 * 1024 * 1024;
/// Items one manifest may list. The byte bound cannot stop a manifest of millions of zero-byte
/// entries, which then cost an inode and a metadata write each when staged.
const MAX_ARCHIVE_ITEMS: usize = 1_000_000;
/// The prefix of the directory an import stages in, under the data home.
const STAGING_PREFIX: &str = ".import-";
/// The mode of an archive entry.
const ENTRY_MODE: u32 = 0o644;

/// What an archive was written under, and what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The archive layout ([`ARCHIVE_LAYOUT`]).
    pub archive_layout: u32,
    /// The blob format of the namespace the blobs belong to.
    pub blob_format: u16,
    /// The group index's on-disk layout.
    pub index_format: u32,
    /// The git-cache payload format.
    pub git_cache_format: u16,
    /// The git-history store format.
    pub git_history_format: u32,
    /// The extract epoch the exporting binary ran.
    pub extract_epoch: u16,
    /// The resolution epoch the exporting binary ran.
    pub resolve_epoch: u16,
    /// The embedding model key of the vectors the archive carries (or would carry).
    pub model_key: String,
    /// Whether the archive carries the group's vector stores.
    pub vectors: bool,
    /// The workspace id the archive was exported from.
    pub workspace_id: String,
    /// The repository group id the archive was exported from.
    pub group_id: String,
    /// The view the file map belongs to (`working` by default).
    pub view: String,
    /// Every blob of the archive, in name order.
    pub blobs: Vec<ManifestBlob>,
    /// The group files and the view file map, in path order.
    pub entries: Vec<ManifestEntry>,
}

/// One blob of a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestBlob {
    /// The blob file name, `<64 hex>.<tier>.msgpack`.
    pub name: String,
    /// The blob's size in bytes.
    pub size: u64,
    /// The hex BLAKE3 digest of the blob's bytes.
    pub blake3: String,
}

/// One group-index file or the view file map of a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// The archive-relative path (`group/...` or [`VIEW_MAP_ENTRY`]).
    pub path: String,
    /// The entry's size in bytes.
    pub size: u64,
    /// The hex BLAKE3 digest of the entry's bytes.
    pub blake3: String,
}

/// What to export.
#[derive(Debug, Clone)]
pub struct ExportOptions<'a> {
    /// The workspace and group identities whose index is exported.
    pub identity: &'a StoreIdentity,
    /// The view whose file map is exported.
    pub view: &'a str,
    /// Include the group's vector stores.
    pub include_vectors: bool,
    /// The embedding model key to stamp on the archive.
    pub model_key: String,
}

/// Bounds an import holds an archive to.
#[derive(Debug, Clone, Copy)]
pub struct ImportLimits {
    /// The most bytes the import reads, by the manifest's sizes and by what it reads.
    pub max_bytes: u64,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_IMPORT_BYTES,
        }
    }
}

/// Where an import attaches the archive.
#[derive(Debug, Clone)]
pub struct ImportOptions<'a> {
    /// The target workspace id, a directory name.
    pub workspace: &'a str,
    /// The target group id, a directory name.
    pub group: &'a str,
    /// The target view name.
    pub view: &'a str,
    /// The target's embedding model key, compared when the archive carries vectors.
    pub model_key: &'a str,
    /// Leave the vector payload out, also lifting the embedding-model check.
    pub exclude_vectors: bool,
    /// The archive's byte bound.
    pub limits: ImportLimits,
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportReport {
    /// Blobs written to the archive.
    pub blobs: usize,
    /// Group and view entries written to the archive.
    pub entries: usize,
    /// Bytes of those blobs and entries.
    pub bytes: u64,
    /// Blobs of the namespace left out: not referenced by the file map.
    pub skipped: usize,
    /// Whether the vector stores were included.
    pub vectors: bool,
}

/// What an import placed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Blobs placed in the namespace.
    pub imported: usize,
    /// Blobs the namespace already held, left as they were.
    pub already_present: usize,
    /// Group files and the view file map placed.
    pub entries: usize,
    /// Bytes of the blobs placed.
    pub bytes: u64,
    /// Whether the vector payload was placed.
    pub vectors: bool,
}

/// Why an export or import failed.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// A filesystem or archive-stream operation failed.
    #[error("{context} {}: {source}", path.display())]
    Io {
        /// What was being done.
        context: &'static str,
        /// The path the operation targeted.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The manifest is absent, not first, or does not parse.
    #[error("archive manifest: {0}")]
    Manifest(String),
    /// A format constant of the archive differs from this binary's.
    #[error("archive was written with {what} {archive}, this basemind uses {local}; export it again with this release")]
    Mismatch {
        /// The constant.
        what: &'static str,
        /// The archive's value.
        archive: u32,
        /// This binary's value.
        local: u32,
    },
    /// An entry path leaves the archive's own tree.
    #[error("archive entry `{0}` has a path outside the archive (a `..`, root or prefix component)")]
    UnsafePath(String),
    /// An entry that an archive of this layout does not hold.
    #[error("archive entry `{path}` is not allowed: {reason}")]
    UnexpectedEntry {
        /// The entry's path.
        path: String,
        /// Why it is refused.
        reason: &'static str,
    },
    /// The archive holds more bytes than the import may read.
    #[error("archive holds more than the {limit} bytes an import may read (raise it with `--max-bytes`)")]
    TooLarge {
        /// The bound.
        limit: u64,
    },
    /// A blob does not match what the manifest says of it.
    #[error("blob `{name}` is refused: {reason}")]
    BadBlob {
        /// The blob's name.
        name: String,
        /// What is wrong.
        reason: String,
    },
    /// An entry does not match what the manifest says of it.
    #[error("archive entry `{path}` is refused: {reason}")]
    BadEntry {
        /// The entry's path.
        path: String,
        /// What is wrong.
        reason: String,
    },
    /// Items the manifest lists are not in the archive.
    #[error("archive is incomplete: {missing} item(s) the manifest lists are absent")]
    Incomplete {
        /// How many.
        missing: usize,
    },
    /// The workspace has no index to export.
    #[error("this workspace has no {view} index at {}: run `basemind scan` first", path.display())]
    MissingIndex {
        /// The view.
        view: String,
        /// Where the index would be.
        path: PathBuf,
    },
    /// The workspace owes a rebuild, so its file map does not describe the tree.
    #[error("the {0} index owes a rebuild: run `basemind scan` before exporting it")]
    RebuildPending(String),
    /// The group is held by another writer.
    #[error("cannot read the index at {}: {reason}", path.display())]
    Busy {
        /// The group directory.
        path: PathBuf,
        /// The lock contention.
        reason: String,
    },
    /// The target workspace or group already holds data.
    #[error("{} already holds an index; import into a fresh data home, or remove it first", path.display())]
    TargetOccupied {
        /// The directory.
        path: PathBuf,
    },
    /// The archive's vectors were built with another embedding model.
    #[error(
        "archive vectors were built with embedding model `{archive}`, this workspace embeds with `{local}`; import with `--no-vectors` to leave the vector payload out"
    )]
    VectorModelMismatch {
        /// The archive's model key.
        archive: String,
        /// The target's model key.
        local: String,
    },
    /// The archive's file map belongs to another view.
    #[error("archive holds the `{archive}` view, and this import targets `{target}`; import with `--view {archive}`")]
    ViewMismatch {
        /// The archive's view.
        archive: String,
        /// The target view.
        target: String,
    },
}

fn io_error(context: &'static str, path: &Path) -> impl Fn(std::io::Error) -> ArchiveError {
    let path = path.to_path_buf();
    move |source| ArchiveError::Io {
        context,
        path: path.clone(),
        source,
    }
}

/// Whether `name` is a blob file name: 64 lowercase hex digits and a known tier suffix.
pub fn is_blob_name(name: &str) -> bool {
    blob_stem(name)
        .is_some_and(|stem| stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// Whether `path` is a safe archive-relative path: non-empty, `/`-separated, no `..`, root or
/// prefix component, and no backslash a Windows separator could read as one.
pub(super) fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// Whether `id` is a safe directory name, matching the engine's validated workspace and group ids.
pub(super) fn safe_id(what: &'static str, id: &str) -> Result<(), ArchiveError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-');
    if id.is_empty() || id.chars().count() > 128 || !id.chars().all(allowed) || matches!(id, "." | "..") {
        return Err(ArchiveError::Manifest(format!(
            "{what} must be 1 to 128 characters of lowercase letters, digits, `.`, `_` and `-`, and not `.` or `..`"
        )));
    }
    Ok(())
}

/// Whether `path` is a vector-store entry the import may leave out.
pub(super) fn is_vector_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(GROUP_PREFIX) else {
        return false;
    };
    rest.starts_with(&format!("{GROUP_LANCE_DIR}/")) || rest.starts_with(&format!("{GROUP_CODE_LANCE_DIR}/"))
}

/// Why `bytes` is not a blob envelope of this binary's schema, or `None` when it is one.
fn envelope_refusal(path: &Path, bytes: &[u8]) -> Option<String> {
    match envelope_prefix(path, bytes) {
        Ok(Some(prefix)) if prefix.schema_ver == crate::extract::SCHEMA_VER => None,
        Ok(Some(prefix)) => Some(format!(
            "its envelope is schema {}, this basemind reads {}",
            prefix.schema_ver,
            crate::extract::SCHEMA_VER
        )),
        Ok(None) => Some("it is not a blob envelope".to_string()),
        Err(error) => Some(error.to_string()),
    }
}

fn blake3_hex(bytes: &[u8]) -> String {
    hashing::hex(&hashing::hash_bytes(bytes))
}

/// The stamps this binary writes and accepts.
fn local_stamps() -> [(&'static str, u32); 7] {
    [
        ("archive layout", ARCHIVE_LAYOUT),
        ("blob format", u32::from(crate::version::BLOB_FORMAT)),
        ("index format", crate::version::INDEX_FORMAT),
        ("git-cache format", u32::from(crate::version::GIT_CACHE_FORMAT)),
        ("git-history format", crate::version::GIT_HISTORY_FORMAT),
        ("extract epoch", u32::from(crate::extract::EXTRACT_EPOCH)),
        ("resolve epoch", u32::from(crate::intel::model::RESOLVE_EPOCH)),
    ]
}

/// Refuse `manifest` when a format constant of it differs from this binary's, naming both sides.
pub fn check_compatible(manifest: &Manifest) -> Result<(), ArchiveError> {
    let archive = [
        manifest.archive_layout,
        u32::from(manifest.blob_format),
        manifest.index_format,
        u32::from(manifest.git_cache_format),
        manifest.git_history_format,
        u32::from(manifest.extract_epoch),
        u32::from(manifest.resolve_epoch),
    ];
    for ((what, local), archive) in local_stamps().into_iter().zip(archive) {
        if archive != local {
            return Err(ArchiveError::Mismatch { what, archive, local });
        }
    }
    Ok(())
}

/// Refuse an archive whose vectors were built with another embedding model.
pub(super) fn check_model(manifest: &Manifest, local: &str, exclude_vectors: bool) -> Result<(), ArchiveError> {
    if !manifest.vectors || exclude_vectors || manifest.model_key == local {
        return Ok(());
    }
    Err(ArchiveError::VectorModelMismatch {
        archive: manifest.model_key.clone(),
        local: local.to_string(),
    })
}

fn append_entry(builder: &mut tar::Builder<impl Write>, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(bytes.len() as u64);
    header.set_mode(ENTRY_MODE);
    header.set_mtime(0);
    builder.append_data(&mut header, name, bytes)
}

/// Every blob file of the namespace, by name, in either layout.
fn namespace_blobs(namespace: &Path) -> Result<BTreeMap<String, PathBuf>, ArchiveError> {
    let mut found = BTreeMap::new();
    for path in blob_files(namespace).map_err(io_error("list blobs under", namespace))? {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if is_blob_name(name) {
            found.entry(name.to_string()).or_insert(path);
        }
    }
    Ok(found)
}

/// Every regular file under `root`, as `(path relative to root, absolute path)`, sorted by path.
fn tree_files(root: &Path) -> Result<Vec<(PathBuf, PathBuf)>, ArchiveError> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(io_error("list directory", &dir))?;
        for entry in entries {
            let entry = entry.map_err(io_error("list directory", &dir))?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(io_error("read file type of", &path))?;
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|_| ArchiveError::Manifest(format!("{} is outside {}", path.display(), root.display())))?
                    .to_path_buf();
                files.push((relative, path));
            }
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

fn record(path: PathBuf, size: u64, blake3: String) -> ManifestEntry {
    ManifestEntry {
        path: path.to_string_lossy().replace('\\', "/"),
        size,
        blake3,
    }
}

/// An archive entry staged for writing: its manifest record, the file it came from and, for the
/// file map, the bytes already in memory.
struct EntrySource {
    record: ManifestEntry,
    source: PathBuf,
    bytes: Vec<u8>,
}

fn add_entry(
    relative: PathBuf,
    source: PathBuf,
    bytes: Vec<u8>,
    entries: &mut Vec<ManifestEntry>,
    sources: &mut Vec<EntrySource>,
    total: &mut u64,
) -> Result<(), ArchiveError> {
    let payload = if bytes.is_empty() {
        std::fs::read(&source).map_err(io_error("read index entry", &source))?
    } else {
        bytes.clone()
    };
    let record = record(relative, payload.len() as u64, blake3_hex(&payload));
    *total = total.saturating_add(record.size);
    entries.push(record.clone());
    sources.push(EntrySource { record, source, bytes });
    Ok(())
}

/// Write the workspace `options.identity` names to the archive `dest`, replacing it whole and
/// atomically: its group index, its view's file map and the blobs that map references, plus the
/// group's vector stores unless `include_vectors` is off.
pub fn export_archive(data: &DataRoot, dest: &Path, options: ExportOptions<'_>) -> Result<ExportReport, ArchiveError> {
    let workspace_dir = data.workspace_cache_dir_of(&options.identity.workspace);
    let view_dir = workspace_dir.join(VIEWS_DIR).join(options.view);
    let group_dir = data.group_index_dir_of(&options.identity.group);
    let db_dir = group_db_dir_in(&group_dir);
    if !db_dir.is_dir() {
        return Err(ArchiveError::MissingIndex {
            view: options.view.to_string(),
            path: db_dir,
        });
    }
    // Take the group lock before reading the file map: a scan that advanced the index between the
    // map read and this lock would leave the archive with an older map than its database.
    let _lock =
        crate::store_lock::try_acquire_lock_as(&group_dir, crate::store::LockHolder::Maintenance).map_err(|error| {
            ArchiveError::Busy {
                path: group_dir.clone(),
                reason: error.to_string(),
            }
        })?;
    let index = crate::store::read_index(&view_dir)
        .map_err(|_error| ArchiveError::MissingIndex {
            view: options.view.to_string(),
            path: view_dir.clone(),
        })?
        .ok_or_else(|| ArchiveError::MissingIndex {
            view: options.view.to_string(),
            path: view_dir.join(crate::store::INDEX_FILE),
        })?;
    if index.rebuild_pending {
        return Err(ArchiveError::RebuildPending(options.view.to_string()));
    }
    let view_bytes = rmp_serde::to_vec_named(&index)
        .map_err(|error| ArchiveError::Manifest(format!("serialize the file map: {error}")))?;

    let mut entry_sources: Vec<EntrySource> = Vec::new();
    let mut entries = Vec::new();
    let mut total: u64 = 0;
    for (relative, source) in tree_files(&db_dir)? {
        add_entry(
            Path::new(GROUP_PREFIX).join(relative),
            source,
            Vec::new(),
            &mut entries,
            &mut entry_sources,
            &mut total,
        )?;
    }
    add_entry(
        PathBuf::from(VIEW_MAP_ENTRY),
        view_dir.join(crate::store::INDEX_FILE),
        view_bytes,
        &mut entries,
        &mut entry_sources,
        &mut total,
    )?;

    let mut vectors = false;
    if options.include_vectors {
        for dir in [GROUP_LANCE_DIR, GROUP_CODE_LANCE_DIR] {
            let root = group_dir.join(dir);
            if !root.is_dir() {
                continue;
            }
            for (relative, source) in tree_files(&root)? {
                vectors = true;
                add_entry(
                    Path::new(GROUP_PREFIX).join(dir).join(relative),
                    source,
                    Vec::new(),
                    &mut entries,
                    &mut entry_sources,
                    &mut total,
                )?;
            }
        }
    }

    let mut referenced: HashSet<String> = index.files.values().map(|entry| entry.hash_hex.clone()).collect();
    referenced.extend(index.doc_files.values().map(|entry| entry.hash_hex.clone()));
    referenced.extend(index.rebuild_pins.iter().cloned());
    let mut blobs = Vec::new();
    let mut blob_sources: Vec<PathBuf> = Vec::new();
    let mut found: HashSet<String> = HashSet::new();
    let mut skipped = 0;
    for (name, path) in namespace_blobs(&data.global_blobs_dir())? {
        let Some(stem) = blob_stem(&name) else {
            skipped += 1;
            continue;
        };
        if !referenced.contains(stem) {
            skipped += 1;
            continue;
        }
        let bytes = std::fs::read(&path).map_err(io_error("read blob", &path))?;
        if let Some(reason) = envelope_refusal(&path, &bytes) {
            return Err(ArchiveError::BadBlob { name, reason });
        }
        total = total.saturating_add(bytes.len() as u64);
        blobs.push(ManifestBlob {
            name: name.clone(),
            size: bytes.len() as u64,
            blake3: blake3_hex(&bytes),
        });
        blob_sources.push(path);
        found.insert(stem.to_string());
    }
    if let Some(missing) = referenced.iter().find(|stem| !found.contains(*stem)) {
        return Err(ArchiveError::BadBlob {
            name: missing.clone(),
            reason: "the file map references it, but the blob store does not hold it".to_string(),
        });
    }

    let manifest = Manifest {
        archive_layout: ARCHIVE_LAYOUT,
        blob_format: crate::version::BLOB_FORMAT,
        index_format: crate::version::INDEX_FORMAT,
        git_cache_format: crate::version::GIT_CACHE_FORMAT,
        git_history_format: crate::version::GIT_HISTORY_FORMAT,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        resolve_epoch: crate::intel::model::RESOLVE_EPOCH,
        model_key: options.model_key,
        vectors,
        workspace_id: options.identity.workspace.as_str().to_string(),
        group_id: options.identity.group.as_str().to_string(),
        view: options.view.to_string(),
        blobs,
        entries,
    };
    write_archive(dest, &manifest, &blob_sources, &entry_sources)?;
    Ok(ExportReport {
        blobs: manifest.blobs.len(),
        entries: manifest.entries.len(),
        bytes: total,
        skipped,
        vectors,
    })
}

fn write_archive(
    dest: &Path,
    manifest: &Manifest,
    blob_sources: &[PathBuf],
    entry_sources: &[EntrySource],
) -> Result<(), ArchiveError> {
    let dir = dest
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(io_error("create archive in", dir))?;
    let write_err = io_error("write archive", dest);
    {
        let mut builder = tar::Builder::new(std::io::BufWriter::new(staged.as_file_mut()));
        let manifest_json =
            serde_json::to_vec(manifest).map_err(|error| ArchiveError::Manifest(format!("serialize: {error}")))?;
        append_entry(&mut builder, MANIFEST_NAME, &manifest_json).map_err(&write_err)?;
        for entry in entry_sources {
            let payload = if entry.bytes.is_empty() {
                std::fs::read(&entry.source).map_err(io_error("read index entry", &entry.source))?
            } else {
                entry.bytes.clone()
            };
            if payload.len() as u64 != entry.record.size || blake3_hex(&payload) != entry.record.blake3 {
                return Err(ArchiveError::BadEntry {
                    path: entry.record.path.clone(),
                    reason: "it changed while the archive was written".to_string(),
                });
            }
            append_entry(&mut builder, &entry.record.path, &payload).map_err(&write_err)?;
        }
        for (record, source) in manifest.blobs.iter().zip(blob_sources) {
            let bytes = std::fs::read(source).map_err(io_error("read blob", source))?;
            if bytes.len() as u64 != record.size || blake3_hex(&bytes) != record.blake3 {
                return Err(ArchiveError::BadBlob {
                    name: record.name.clone(),
                    reason: "it changed while the archive was written".to_string(),
                });
            }
            append_entry(&mut builder, &format!("{BLOB_PREFIX}{}", record.name), &bytes).map_err(&write_err)?;
        }
        let mut writer = builder.into_inner().map_err(&write_err)?;
        writer.flush().map_err(&write_err)?;
    }
    staged.persist(dest).map_err(|error| ArchiveError::Io {
        context: "place archive at",
        path: dest.to_path_buf(),
        source: error.error,
    })?;
    Ok(())
}

/// The name an entry path stands for, refusing a path that leaves the archive's tree.
fn entry_name(path: &Path) -> Result<String, ArchiveError> {
    let shown = path.display().to_string();
    let Some(text) = path.to_str() else {
        return Err(ArchiveError::UnsafePath(shown));
    };
    let mut rejoined = String::with_capacity(text.len());
    for part in path.components() {
        let Component::Normal(name) = part else {
            return Err(ArchiveError::UnsafePath(shown));
        };
        if !rejoined.is_empty() {
            rejoined.push('/');
        }
        rejoined.push_str(&name.to_string_lossy());
    }
    if rejoined != text {
        return Err(ArchiveError::UnsafePath(shown));
    }
    Ok(rejoined)
}

fn unexpected(path: &str, reason: &'static str) -> ArchiveError {
    ArchiveError::UnexpectedEntry {
        path: path.to_string(),
        reason,
    }
}

/// Read and check the manifest, the first entry of the archive, and bound what it lists.
pub(super) fn read_manifest<R: Read>(
    entries: &mut tar::Entries<'_, R>,
    limits: ImportLimits,
) -> Result<Manifest, ArchiveError> {
    let mut entry = entries
        .next()
        .ok_or_else(|| ArchiveError::Manifest("the archive is empty".to_string()))?
        .map_err(|error| ArchiveError::Manifest(format!("read: {error}")))?;
    let path = entry
        .path()
        .map_err(|error| ArchiveError::Manifest(format!("read entry path: {error}")))?
        .into_owned();
    if entry_name(&path)? != MANIFEST_NAME {
        return Err(ArchiveError::Manifest(format!(
            "the first entry is `{}`, not `{MANIFEST_NAME}`",
            path.display()
        )));
    }
    if entry.size() > MAX_MANIFEST_BYTES {
        return Err(ArchiveError::TooLarge {
            limit: MAX_MANIFEST_BYTES,
        });
    }
    let mut raw = Vec::new();
    entry
        .by_ref()
        .take(MAX_MANIFEST_BYTES)
        .read_to_end(&mut raw)
        .map_err(|error| ArchiveError::Manifest(format!("read: {error}")))?;
    let manifest: Manifest =
        serde_json::from_slice(&raw).map_err(|error| ArchiveError::Manifest(format!("parse: {error}")))?;
    check_compatible(&manifest)?;
    check_listing(&manifest, limits)?;
    Ok(manifest)
}

/// Refuse a listing with a bad name, a bad digest, a repeated name or more bytes than `limits` allow.
fn check_listing(manifest: &Manifest, limits: ImportLimits) -> Result<(), ArchiveError> {
    let items = manifest.blobs.len().saturating_add(manifest.entries.len());
    if items > MAX_ARCHIVE_ITEMS {
        return Err(ArchiveError::Manifest(format!(
            "it lists {items} items, more than the {MAX_ARCHIVE_ITEMS} an archive may hold"
        )));
    }
    safe_id("workspace id", &manifest.workspace_id)?;
    safe_id("group id", &manifest.group_id)?;
    safe_id("view", &manifest.view)?;
    let mut names = HashSet::new();
    let mut total: u64 = 0;
    for blob in &manifest.blobs {
        let bad = |reason: &str| ArchiveError::BadBlob {
            name: blob.name.clone(),
            reason: reason.to_string(),
        };
        if !is_blob_name(&blob.name) {
            return Err(bad("the manifest names it with something that is not a blob file name"));
        }
        if hashing::from_hex(&blob.blake3).is_none_or(|_| blob.blake3.bytes().any(|b| b.is_ascii_uppercase())) {
            return Err(bad(
                "the manifest gives it a digest that is not 64 lowercase hex digits",
            ));
        }
        if !names.insert(blob.name.as_str()) {
            return Err(bad("the manifest lists it twice"));
        }
        if blob.size > MAX_BLOB_BYTES {
            return Err(bad(
                "the manifest gives it a size larger than any blob the store writes",
            ));
        }
        total = total
            .checked_add(blob.size)
            .filter(|total| *total <= limits.max_bytes)
            .ok_or(ArchiveError::TooLarge {
                limit: limits.max_bytes,
            })?;
    }
    let mut paths = HashSet::new();
    let (mut has_view, mut has_group) = (false, false);
    for entry in &manifest.entries {
        let bad = |reason: &str| ArchiveError::BadEntry {
            path: entry.path.clone(),
            reason: reason.to_string(),
        };
        if !safe_relative(&entry.path) {
            return Err(ArchiveError::UnsafePath(entry.path.clone()));
        }
        if hashing::from_hex(&entry.blake3).is_none_or(|_| entry.blake3.bytes().any(|b| b.is_ascii_uppercase())) {
            return Err(bad(
                "the manifest gives it a digest that is not 64 lowercase hex digits",
            ));
        }
        if !paths.insert(entry.path.as_str()) {
            return Err(bad("the manifest lists it twice"));
        }
        if entry.path == VIEW_MAP_ENTRY {
            has_view = true;
        } else if let Some(rest) = entry.path.strip_prefix(GROUP_PREFIX) {
            if rest.is_empty() {
                return Err(bad("it names the group directory, not a file in it"));
            }
            if is_vector_path(&entry.path) && !manifest.vectors {
                return Err(bad("the manifest says the archive carries no vectors"));
            }
            has_group = true;
        } else {
            return Err(bad(
                "it is not `view/index.msgpack`, `group/<path>` or `blobs/<blob file name>`",
            ));
        }
        total = total
            .checked_add(entry.size)
            .filter(|total| *total <= limits.max_bytes)
            .ok_or(ArchiveError::TooLarge {
                limit: limits.max_bytes,
            })?;
    }
    if !has_view {
        return Err(ArchiveError::Manifest(format!(
            "the manifest lists no `{VIEW_MAP_ENTRY}`"
        )));
    }
    if !has_group {
        return Err(ArchiveError::Manifest(
            "the manifest lists no `group/` index files".to_string(),
        ));
    }
    Ok(())
}

#[path = "index_archive_import.rs"]
mod import;
pub use import::import_archive;

#[cfg(test)]
#[path = "index_archive_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "index_archive_fuzz_tests.rs"]
mod fuzz_tests;
