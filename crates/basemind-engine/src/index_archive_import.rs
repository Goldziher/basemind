//! Reading an index archive: validation first, staging under the data home, then renaming into
//! place. See [`super`] for the layout and the hardening this shares with the blob-only archive.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::{
    ArchiveError, BLOB_PREFIX, GROUP_PREFIX, ImportOptions, ImportReport, MANIFEST_NAME, ManifestBlob, ManifestEntry,
    VIEWS_DIR, blob_path, blob_stem, check_model, entry_name, envelope_refusal, io_error, is_blob_name, is_vector_path,
    read_manifest, safe_id, unexpected,
};
use crate::data_root::DataRoot;
use crate::store_blob_codec::ENVELOPE_PREFIX_LEN;
use crate::store_layout::group_db_dir_in;
use crate::workspace_id::{GroupId, WorkspaceId};

/// Whether `path` holds nothing yet: absent, or an empty directory.
fn free(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Copy `from` to `to` in bounded chunks, so an entry is never held whole: the bytes copied and
/// their blake3 digest as hex.
fn stream_entry(mut from: impl Read, mut to: impl std::io::Write) -> std::io::Result<(u64, String)> {
    let mut hasher = blake3::Hasher::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut copied = 0u64;
    loop {
        let read = from.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
        to.write_all(&chunk[..read])?;
        copied += read as u64;
    }
    to.flush()?;
    Ok((copied, crate::hashing::hex(hasher.finalize().as_bytes())))
}

/// A writer that keeps the first [`ENVELOPE_PREFIX_LEN`] bytes written through it, the only part of
/// a blob its envelope check reads.
struct EnvelopeTap<W> {
    head: Vec<u8>,
    inner: W,
}

impl<W> EnvelopeTap<W> {
    fn new(inner: W) -> Self {
        Self {
            head: Vec::with_capacity(ENVELOPE_PREFIX_LEN),
            inner,
        }
    }
}

impl<W: std::io::Write> std::io::Write for EnvelopeTap<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        let room = ENVELOPE_PREFIX_LEN.saturating_sub(self.head.len());
        self.head.extend_from_slice(&buf[..written.min(room)]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Read the archive `src` into `data`, attaching its index to the workspace and group `options`
/// names.
///
/// Every check runs before anything is renamed into place; a failure leaves the data home as it was.
pub fn import_archive(data: &DataRoot, src: &Path, options: ImportOptions<'_>) -> Result<ImportReport, ArchiveError> {
    safe_id("workspace id", options.workspace)?;
    safe_id("group id", options.group)?;
    safe_id("view", options.view)?;

    let file = std::fs::File::open(src).map_err(io_error("open archive", src))?;
    let mut archive = tar::Archive::new(std::io::BufReader::new(file));
    let mut entries = archive
        .entries()
        .map_err(|error| ArchiveError::Manifest(format!("read: {error}")))?;
    let manifest = read_manifest(&mut entries, options.limits)?;
    check_model(&manifest, options.model_key, options.exclude_vectors)?;
    if manifest.view != options.view {
        return Err(ArchiveError::ViewMismatch {
            archive: manifest.view.clone(),
            target: options.view.to_string(),
        });
    }

    let workspace_id = WorkspaceId::from_validated(options.workspace);
    let group_id = GroupId::from_validated(options.group);
    let target_group = data.group_index_dir_of(&group_id);
    let target_workspace = data.workspace_cache_dir_of(&workspace_id);
    let target_view = target_workspace.join(VIEWS_DIR).join(options.view);
    for path in [&target_group, &target_workspace] {
        if !free(path) {
            return Err(ArchiveError::TargetOccupied { path: path.clone() });
        }
    }

    std::fs::create_dir_all(data.path()).map_err(io_error("create data home", data.path()))?;
    let staging = tempfile::Builder::new()
        .prefix(super::STAGING_PREFIX)
        .tempdir_in(data.path())
        .map_err(io_error("create import staging in", data.path()))?;
    let tree = staging.path().join("tree");
    let blob_stage = staging.path().join("blobs");
    for dir in [tree.join("group"), tree.join("view"), blob_stage.clone()] {
        std::fs::create_dir_all(&dir).map_err(io_error("create import staging", &dir))?;
    }

    let listed_blobs: HashMap<&str, &ManifestBlob> =
        manifest.blobs.iter().map(|blob| (blob.name.as_str(), blob)).collect();
    let listed_entries: HashMap<&str, &ManifestEntry> = manifest
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();

    let mut staged: Vec<&ManifestBlob> = Vec::new();
    let mut seen_blobs = HashSet::new();
    let mut seen_entries = HashSet::new();
    for entry in entries {
        let mut entry = entry.map_err(io_error("read archive", src))?;
        let path = entry.path().map_err(io_error("read entry path in", src))?.into_owned();
        let name = entry_name(&path)?;
        if !entry.header().entry_type().is_file() {
            return Err(unexpected(&name, "only regular files are allowed"));
        }
        if name == MANIFEST_NAME {
            return Err(unexpected(&name, "it appears twice"));
        }
        if let Some(blob_name) = name.strip_prefix(BLOB_PREFIX) {
            if !is_blob_name(blob_name) {
                return Err(unexpected(&name, "it is not a blob file name"));
            }
            let record = *listed_blobs
                .get(blob_name)
                .ok_or_else(|| unexpected(&name, "the manifest does not list it"))?;
            if !seen_blobs.insert(blob_name.to_string()) {
                return Err(unexpected(&name, "it appears twice"));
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
            let target = blob_stage.join(&record.name);
            let out = std::fs::File::create(&target).map_err(io_error("stage blob", &target))?;
            let mut tap = EnvelopeTap::new(std::io::BufWriter::new(out));
            let (copied, digest) = stream_entry(entry.by_ref().take(record.size), &mut tap)
                .map_err(io_error("stage blob", &target))?;
            if copied != record.size {
                return Err(bad("the archive ends inside it".to_string()));
            }
            if digest != record.blake3 {
                return Err(bad("its content does not match the manifest digest".to_string()));
            }
            if let Some(reason) = envelope_refusal(&path, &tap.head) {
                return Err(bad(reason));
            }
            staged.push(record);
            continue;
        }

        let record = *listed_entries
            .get(name.as_str())
            .ok_or_else(|| unexpected(&name, "the manifest does not list it"))?;
        if options.exclude_vectors && is_vector_path(&name) {
            continue;
        }
        if !seen_entries.insert(name.clone()) {
            return Err(unexpected(&name, "it appears twice"));
        }
        let bad = |reason: String| ArchiveError::BadEntry {
            path: record.path.clone(),
            reason,
        };
        if entry.size() != record.size {
            return Err(bad(format!(
                "it is {} bytes, the manifest says {}",
                entry.size(),
                record.size
            )));
        }
        let target = staged_entry(&tree, &name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io_error("create import staging", parent))?;
        }
        let out = std::fs::File::create(&target).map_err(io_error("stage index entry", &target))?;
        let (copied, digest) =
            stream_entry(entry.by_ref().take(record.size), std::io::BufWriter::new(out)).map_err(|error| {
                ArchiveError::Io {
                    context: "stage index entry",
                    path: target.clone(),
                    source: error,
                }
            })?;
        if copied != record.size {
            return Err(bad("the archive ends inside it".to_string()));
        }
        if digest != record.blake3 {
            return Err(bad("its content does not match the manifest digest".to_string()));
        }
    }

    let excluded = if options.exclude_vectors {
        manifest
            .entries
            .iter()
            .filter(|entry| is_vector_path(&entry.path))
            .count()
    } else {
        0
    };
    let missing = manifest.blobs.len().saturating_sub(staged.len())
        + manifest.entries.len().saturating_sub(excluded + seen_entries.len());
    if missing > 0 {
        return Err(ArchiveError::Incomplete { missing });
    }

    let staged_group = tree.join(GROUP_PREFIX.trim_end_matches('/'));
    let staged_db = group_db_dir_in(&staged_group);
    crate::index::group::rebind_imported_view(
        &staged_db,
        &manifest.workspace_id,
        &manifest.view,
        options.workspace,
        options.view,
    )
    .map_err(|error| ArchiveError::BadEntry {
        path: format!(
            "{GROUP_PREFIX}{}",
            staged_db.file_name().unwrap_or_default().to_string_lossy()
        ),
        reason: format!("the group index cannot be attached: {error}"),
    })?;

    stamp_imported_provenance(&tree.join("view"), src);
    let (imported, already_present, bytes) = place(data, &blob_stage, &staged)?;

    let groups_parent = target_group
        .parent()
        .unwrap_or(data.cache_dir().as_path())
        .to_path_buf();
    std::fs::create_dir_all(&groups_parent).map_err(io_error("create groups directory", &groups_parent))?;
    let views_parent = target_view.parent().unwrap_or(&target_workspace).to_path_buf();
    std::fs::create_dir_all(&views_parent).map_err(io_error("create views directory", &views_parent))?;
    std::fs::rename(&staged_group, &target_group).map_err(io_error("place group index", &target_group))?;
    if let Err(error) = std::fs::rename(tree.join("view"), &target_view) {
        let _ = std::fs::remove_dir_all(&target_group);
        return Err(ArchiveError::Io {
            context: "place file map",
            path: target_view,
            source: error,
        });
    }

    Ok(ImportReport {
        imported,
        already_present,
        entries: seen_entries.len(),
        bytes,
        vectors: manifest.vectors && !options.exclude_vectors,
    })
}

/// Mark the staged file map as taken over by an import, so `index_status` names the import instead
/// of reading the exporter's `scanned` step. Best-effort: a map that cannot be read or rewritten
/// keeps the exporter's provenance, which the first scan replaces anyway.
fn stamp_imported_provenance(view_stage: &Path, src: &Path) {
    let Ok(Some(mut index)) = crate::store::read_index(view_stage) else {
        return;
    };
    // Keep the builder the exporter recorded: the manifest already checked every format constant
    // and the model key, and no configuration is installed on every import path.
    let Some(previous) = index.provenance.clone() else {
        return;
    };
    let Some(digest) = blake3_of_file(src) else {
        return;
    };
    let builder = previous.builder.clone();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    index.provenance = Some(crate::index_provenance::Provenance::after_import(
        Some(&previous),
        builder,
        None,
        digest,
        at,
    ));
    if let Ok(bytes) = rmp_serde::to_vec_named(&index) {
        let _ = std::fs::write(view_stage.join(crate::store::INDEX_FILE), bytes);
    }
}

/// The BLAKE3 digest of the archive file, streamed so a large archive is not read whole.
fn blake3_of_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(hasher.finalize().to_hex().to_string())
}

/// Where an archive's `group/index.fjall/...` entry is staged: under this release's group-index
/// namespace, so an archive from another release minor attaches to this one's database directory.
fn staged_entry(tree: &Path, name: &str) -> PathBuf {
    let Some(rest) = name.strip_prefix(GROUP_PREFIX) else {
        return tree.join(name);
    };
    let group = tree.join("group");
    let Some(index) = rest
        .strip_prefix("index.fjall/")
        .or_else(|| (rest == "index.fjall").then_some(""))
    else {
        return group.join(rest);
    };
    group.join(local_db_prefix()).join("index.fjall").join(index)
}

/// This release's group-index namespace relative to a group directory (`v<minor>`, or empty).
fn local_db_prefix() -> PathBuf {
    group_db_dir_in(Path::new(""))
        .strip_prefix("")
        .unwrap_or(Path::new(""))
        .to_path_buf()
}

/// Move the verified blobs of `staging` into the namespace, leaving a blob already there alone.
fn place(data: &DataRoot, staging: &Path, staged: &[&ManifestBlob]) -> Result<(usize, usize, u64), ArchiveError> {
    let namespace = data.global_blobs_dir();
    let mut imported = 0;
    let mut already_present = 0;
    let mut bytes = 0;
    for record in staged {
        let Some(stem) = blob_stem(&record.name) else {
            continue;
        };
        let suffix = &record.name[stem.len()..];
        let target = blob_path(&namespace, stem, suffix);
        let from = staging.join(&record.name);
        let dir = target.parent().unwrap_or(&namespace);
        std::fs::create_dir_all(dir).map_err(io_error("create blob directory", dir))?;
        match std::fs::hard_link(&from, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                already_present += 1;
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
        imported += 1;
        bytes += record.size;
    }
    Ok((imported, already_present, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_entry_copies_in_chunks_and_digests_the_whole() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut out = Vec::new();
        let (copied, digest) = stream_entry(std::io::Cursor::new(&data), &mut out).unwrap();
        assert_eq!(copied, data.len() as u64);
        assert_eq!(out, data);
        assert_eq!(digest, super::super::blake3_hex(&data));
    }

    #[test]
    fn the_envelope_tap_keeps_only_the_prefix_across_chunked_writes() {
        use std::io::Write;

        let mut tap = EnvelopeTap::new(Vec::new());
        for chunk in [&b"BMB"[..], b"1\x01\x00\x02", b"\x00tail past the prefix"] {
            tap.write_all(chunk).unwrap();
        }
        assert_eq!(tap.head, b"BMB1\x01\x00\x02\x00");
        assert_eq!(tap.inner, b"BMB1\x01\x00\x02\x00tail past the prefix");
    }

    #[test]
    fn stream_entry_reports_a_short_source_by_its_count() {
        let (copied, _) = stream_entry(std::io::Cursor::new(vec![1u8; 10]), Vec::new()).unwrap();
        assert_eq!(copied, 10);
    }
}
