//! A portable archive of the content-addressed blob store, to seed another data home.
//!
//! A first scan of a large repository is expensive, and a CI job, a container image or an air-gapped
//! install often starts with an empty data home. `basemind index export` writes the blobs of this
//! binary's namespace to a tar; `basemind index import` reads one into the current data home, so the
//! first scan finds every blob it needs already in place and extracts nothing.
//!
//! Layout (versioned by [`ARCHIVE_LAYOUT`], apart from the on-disk formats): a `manifest.json` entry
//! first, then one `blobs/<name>` entry per blob, where `<name>` is the blob file name
//! (`<64 hex>.<tier>.msgpack`) whatever layout the exporting data home shards its namespace in. The
//! manifest stamps the archive with the format constants it was written under and lists every blob
//! with its size and BLAKE3 digest.
//!
//! An archive is untrusted input to a content-addressed cache, so an import:
//! - compares the stamps first and refuses a mismatch, naming both sides, before it touches the disk;
//! - accepts only regular entries named `manifest.json` or `blobs/<valid blob name>`, rejecting any
//!   other path, and a path with a `..`, root or prefix component with its own error;
//! - bounds the bytes it reads ([`ImportLimits::max_bytes`]) and refuses an entry whose size differs
//!   from the manifest's before reading it;
//! - verifies each blob against the manifest digest and that it is a blob envelope of this binary's
//!   schema, staging it outside the namespace;
//! - places blobs only after every one has been verified, never replacing a blob already present, so a
//!   failure leaves the namespace untouched.
//!
//! A blob's name is the hash of the *source file* it was extracted from, not of its own bytes, so the
//! archive cannot prove the name matches the content: the manifest digest guards the transfer
//! against damage, and the envelope check guards the cache against a blob no reader accepts. The
//! index, file maps and vectors are not part of this layout version.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::data_root::DataRoot;
use crate::hashing;
use crate::store_blob_codec::envelope_prefix;
use crate::store_blob_layout::{blob_files, blob_path};
use crate::store_gc::blob_stem;

/// The version of the archive layout: the entry names and the manifest fields. Bumped only when an
/// archive of an older layout could no longer be read.
pub const ARCHIVE_LAYOUT: u32 = 1;

/// The default bound on the blob bytes one import reads: 32 GiB.
pub const DEFAULT_MAX_IMPORT_BYTES: u64 = 32 * 1024 * 1024 * 1024;

/// The name of the manifest entry, the first of an archive.
const MANIFEST_NAME: &str = "manifest.json";
/// The directory prefix of a blob entry.
const BLOB_PREFIX: &str = "blobs/";
/// The most bytes a manifest may take: far above a million-blob listing, far below memory trouble.
const MAX_MANIFEST_BYTES: u64 = 256 * 1024 * 1024;
/// The prefix of the directory an import stages blobs in, under the cache directory.
const STAGING_PREFIX: &str = ".import-";
/// The mode of an archive entry.
const ENTRY_MODE: u32 = 0o644;

/// What an archive was written under, and what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The archive layout ([`ARCHIVE_LAYOUT`]).
    pub archive_layout: u32,
    /// The blob schema of the namespace the blobs belong to (`extract::SCHEMA_VER`).
    pub blob_schema: u16,
    /// The extract epoch the exporting binary ran (`extract::EXTRACT_EPOCH`).
    pub extract_epoch: u16,
    /// Every blob of the archive, in name order.
    pub blobs: Vec<ManifestBlob>,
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

/// Bounds an import holds an archive to.
#[derive(Debug, Clone, Copy)]
pub struct ImportLimits {
    /// The most blob bytes the import reads, by the manifest's sizes and by what it reads.
    pub max_bytes: u64,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_IMPORT_BYTES,
        }
    }
}

/// What an export wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportReport {
    /// Blobs written to the archive.
    pub blobs: usize,
    /// Bytes of those blobs.
    pub bytes: u64,
    /// Files of the namespace left out: not a blob envelope of this binary's schema.
    pub skipped: usize,
}

/// What an import placed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Blobs placed in the namespace.
    pub imported: usize,
    /// Blobs the namespace already held, left as they were.
    pub already_present: usize,
    /// Bytes of the blobs placed.
    pub bytes: u64,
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
    /// Blobs the manifest lists are not in the archive.
    #[error("archive is incomplete: {missing} blob(s) the manifest lists are absent")]
    Incomplete {
        /// How many.
        missing: usize,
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
fn local_stamps() -> [(&'static str, u32); 3] {
    [
        ("archive layout", ARCHIVE_LAYOUT),
        ("blob schema", u32::from(crate::extract::SCHEMA_VER)),
        ("extract epoch", u32::from(crate::extract::EXTRACT_EPOCH)),
    ]
}

/// Refuse `manifest` when a format constant of it differs from this binary's, naming both sides.
pub fn check_compatible(manifest: &Manifest) -> Result<(), ArchiveError> {
    let archive = [
        manifest.archive_layout,
        u32::from(manifest.blob_schema),
        u32::from(manifest.extract_epoch),
    ];
    for ((what, local), archive) in local_stamps().into_iter().zip(archive) {
        if archive != local {
            return Err(ArchiveError::Mismatch { what, archive, local });
        }
    }
    Ok(())
}

fn append_entry(builder: &mut tar::Builder<impl Write>, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(bytes.len() as u64);
    header.set_mode(ENTRY_MODE);
    header.set_mtime(0);
    builder.append_data(&mut header, name, bytes)
}

/// Every blob file of the namespace `blobs_dir`, by name, in either layout.
fn namespace_blobs(blobs_dir: &Path) -> Result<BTreeMap<String, PathBuf>, ArchiveError> {
    let mut found = BTreeMap::new();
    for path in blob_files(blobs_dir).map_err(io_error("list blobs under", blobs_dir))? {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if is_blob_name(name) {
            found.entry(name.to_string()).or_insert(path);
        }
    }
    Ok(found)
}

/// Write the blobs of this binary's namespace of `data` to the archive `dest`, replacing it whole
/// and atomically. Blobs that are not envelopes of this binary's schema are left out and counted.
pub fn export_archive(data: &DataRoot, dest: &Path) -> Result<ExportReport, ArchiveError> {
    let mut sources = Vec::new();
    let mut blobs = Vec::new();
    let mut skipped = 0;
    for (name, path) in namespace_blobs(&data.global_blobs_dir())? {
        let bytes = std::fs::read(&path).map_err(io_error("read blob", &path))?;
        if envelope_refusal(&path, &bytes).is_some() {
            skipped += 1;
            continue;
        }
        blobs.push(ManifestBlob {
            name,
            size: bytes.len() as u64,
            blake3: blake3_hex(&bytes),
        });
        sources.push(path);
    }
    let manifest = Manifest {
        archive_layout: ARCHIVE_LAYOUT,
        blob_schema: crate::extract::SCHEMA_VER,
        extract_epoch: crate::extract::EXTRACT_EPOCH,
        blobs,
    };
    write_archive(dest, &manifest, &sources)?;
    Ok(ExportReport {
        blobs: manifest.blobs.len(),
        bytes: manifest.blobs.iter().map(|blob| blob.size).sum(),
        skipped,
    })
}

fn write_archive(dest: &Path, manifest: &Manifest, sources: &[PathBuf]) -> Result<(), ArchiveError> {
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
        for (record, source) in manifest.blobs.iter().zip(sources) {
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
    if path.components().any(|part| !matches!(part, Component::Normal(_))) {
        return Err(ArchiveError::UnsafePath(shown));
    }
    path.to_str().map(str::to_string).ok_or(ArchiveError::UnsafePath(shown))
}

fn unexpected(path: &str, reason: &'static str) -> ArchiveError {
    ArchiveError::UnexpectedEntry {
        path: path.to_string(),
        reason,
    }
}

/// Read and check the manifest, the first entry of the archive, and bound the blobs it lists.
fn read_manifest<R: Read>(entries: &mut tar::Entries<'_, R>, limits: ImportLimits) -> Result<Manifest, ArchiveError> {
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
        total = total
            .checked_add(blob.size)
            .filter(|total| *total <= limits.max_bytes)
            .ok_or(ArchiveError::TooLarge {
                limit: limits.max_bytes,
            })?;
    }
    Ok(())
}

/// Read the archive `src` into the blob namespace of `data`.
///
/// Every check, the stamp comparison first, runs before a blob reaches the namespace; a failure
/// leaves it as it was.
pub fn import_archive(data: &DataRoot, src: &Path, limits: ImportLimits) -> Result<ImportReport, ArchiveError> {
    let file = std::fs::File::open(src).map_err(io_error("open archive", src))?;
    let mut archive = tar::Archive::new(std::io::BufReader::new(file));
    let mut entries = archive
        .entries()
        .map_err(|error| ArchiveError::Manifest(format!("read: {error}")))?;
    let manifest = read_manifest(&mut entries, limits)?;
    let listed: HashMap<&str, &ManifestBlob> = manifest.blobs.iter().map(|blob| (blob.name.as_str(), blob)).collect();

    let cache = data.cache_dir();
    std::fs::create_dir_all(&cache).map_err(io_error("create cache directory", &cache))?;
    let staging = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(&cache)
        .map_err(io_error("create import staging in", &cache))?;

    let mut staged: Vec<&ManifestBlob> = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        let mut entry = entry.map_err(io_error("read archive", src))?;
        let path = entry.path().map_err(io_error("read entry path in", src))?.into_owned();
        let name = entry_name(&path)?;
        let shown = name.as_str();
        if !entry.header().entry_type().is_file() {
            return Err(unexpected(shown, "only regular files are allowed"));
        }
        let blob_name = shown
            .strip_prefix(BLOB_PREFIX)
            .filter(|blob| is_blob_name(blob))
            .ok_or_else(|| unexpected(shown, "it is not `blobs/<blob file name>`"))?;
        let record = *listed
            .get(blob_name)
            .ok_or_else(|| unexpected(shown, "the manifest does not list it"))?;
        if !seen.insert(blob_name.to_string()) {
            return Err(unexpected(shown, "it appears twice"));
        }
        let bad = |reason: String| ArchiveError::BadBlob {
            name: record.name.clone(),
            reason,
        };
        if entry.size() != record.size {
            return Err(bad(format!(
                "it is {} bytes, the manifest says {}",
                entry.size(),
                record.size
            )));
        }
        let mut bytes = Vec::new();
        entry
            .by_ref()
            .take(record.size)
            .read_to_end(&mut bytes)
            .map_err(io_error("read archive", src))?;
        if bytes.len() as u64 != record.size {
            return Err(bad("the archive ends inside it".to_string()));
        }
        if blake3_hex(&bytes) != record.blake3 {
            return Err(bad("its content does not match the manifest digest".to_string()));
        }
        if let Some(reason) = envelope_refusal(&path, &bytes) {
            return Err(bad(reason));
        }
        let target = staging.path().join(&record.name);
        std::fs::write(&target, &bytes).map_err(io_error("stage blob", &target))?;
        staged.push(record);
    }
    if staged.len() != manifest.blobs.len() {
        return Err(ArchiveError::Incomplete {
            missing: manifest.blobs.len() - staged.len(),
        });
    }
    place(data, staging.path(), &staged)
}

/// Move the verified blobs of `staging` into the namespace, leaving a blob already there alone.
fn place(data: &DataRoot, staging: &Path, staged: &[&ManifestBlob]) -> Result<ImportReport, ArchiveError> {
    let blobs_dir = data.global_blobs_dir();
    let mut report = ImportReport {
        imported: 0,
        already_present: 0,
        bytes: 0,
    };
    for record in staged {
        let Some(stem) = blob_stem(&record.name) else {
            continue;
        };
        let suffix = &record.name[stem.len()..];
        let target = blob_path(&blobs_dir, stem, suffix);
        let from = staging.join(&record.name);
        let dir = target.parent().unwrap_or(&blobs_dir);
        std::fs::create_dir_all(dir).map_err(io_error("create blob directory", dir))?;
        match std::fs::hard_link(&from, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                report.already_present += 1;
                continue;
            }
            Err(_) => {
                let bytes = std::fs::read(&from).map_err(io_error("read staged blob", &from))?;
                crate::store_blob::write_blob_bytes(target.clone(), &bytes).map_err(|error| ArchiveError::Io {
                    context: "place blob",
                    path: target.clone(),
                    source: std::io::Error::other(error.to_string()),
                })?;
            }
        }
        report.imported += 1;
        report.bytes += record.size;
    }
    Ok(report)
}

#[cfg(test)]
#[path = "index_archive_tests.rs"]
mod tests;
