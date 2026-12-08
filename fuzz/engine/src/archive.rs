//! An index archive (a tar with a manifest first) the fuzzer steers.
//!
//! The importer refuses an archive at its first stamp mismatch, so raw mutation of a tar file seldom
//! reaches the entry checks. This input builds a tar whose manifest carries this build's stamps and
//! honest digests, and each field can be bent: a size or digest that lies, an entry the manifest does
//! not list, a link or directory entry, an unsafe path, a torn tail.

use arbitrary::Arbitrary;
use basemind_engine::hashing;
use basemind_engine::index_archive::{ARCHIVE_LAYOUT, Manifest, ManifestBlob, ManifestEntry};
use basemind_engine::store_blob_backend::BlobTier;
use basemind_engine::version::{BLOB_FORMAT, GIT_CACHE_FORMAT, GIT_HISTORY_FORMAT, INDEX_FORMAT};

use crate::envelope::EnvelopeInput;

/// The workspace id every fuzzed archive names.
pub const WORKSPACE: &str = "ws1";
/// The group id every fuzzed archive names.
pub const GROUP: &str = "grp1";
/// The view every fuzzed import targets.
pub const VIEW: &str = "working";
/// The embedding model key of the importing side.
pub const MODEL_KEY: &str = "model";

const VIEW_MAP_ENTRY: &str = "view/index.msgpack";

/// One blob of the archive.
#[derive(Debug, Arbitrary)]
pub struct BlobInput {
    /// The hash the blob is named by.
    pub seed: [u8; 32],
    /// The tier, taken modulo the tier count.
    pub tier: u8,
    /// The blob's bytes.
    pub envelope: EnvelopeInput,
    /// A size for the manifest other than the blob's.
    pub size_lie: Option<u64>,
    /// List a digest that is not the blob's.
    pub bad_digest: bool,
    /// List the blob but leave it out of the tar.
    pub omit: bool,
}

/// One group-index file of the archive.
#[derive(Debug, Arbitrary)]
pub struct EntryInput {
    /// The path under `group/`.
    pub name: String,
    /// The file's bytes.
    pub bytes: Vec<u8>,
    /// A size for the manifest other than the file's.
    pub size_lie: Option<u64>,
    /// List a digest that is not the file's.
    pub bad_digest: bool,
    /// List the file but leave it out of the tar.
    pub omit: bool,
}

/// A steerable index archive.
#[derive(Debug, Arbitrary)]
pub struct ArchiveInput {
    /// The blobs.
    pub blobs: Vec<BlobInput>,
    /// The bytes of `view/index.msgpack`.
    pub view_map: Vec<u8>,
    /// The group files.
    pub group_files: Vec<EntryInput>,
    /// Bend one of the seven format stamps of the manifest.
    pub corrupt_stamp: Option<u8>,
    /// Name another view than the import targets.
    pub other_view: bool,
    /// The manifest says the archive carries vectors.
    pub vectors: bool,
    /// Put the manifest after the other entries.
    pub manifest_last: bool,
    /// An extra tar entry the manifest does not list: its raw name.
    pub extra_name: Option<Vec<u8>>,
    /// The extra entry's type, taken modulo the types written.
    pub extra_kind: u8,
    /// The extra entry's bytes.
    pub extra_bytes: Vec<u8>,
    /// Bytes after the tar's end.
    pub trailing: Vec<u8>,
    /// Import without the vector payload.
    pub exclude_vectors: bool,
}

fn digest_of(bytes: &[u8], bad: bool) -> String {
    let shown: &[u8] = if bad { b"not the content" } else { bytes };
    hashing::hex(&hashing::hash_bytes(shown))
}

fn append(builder: &mut tar::Builder<Vec<u8>>, name: &[u8], bytes: &[u8], kind: tar::EntryType) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(kind);
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    let old = header.as_old_mut();
    let kept = name.len().min(old.name.len());
    old.name[..kept].copy_from_slice(&name[..kept]);
    header.set_cksum();
    builder.append(&header, bytes).expect("appending to a Vec cannot fail");
}

fn entry_type(kind: u8) -> tar::EntryType {
    match kind % 5 {
        0 => tar::EntryType::Regular,
        1 => tar::EntryType::Symlink,
        2 => tar::EntryType::Directory,
        3 => tar::EntryType::Link,
        _ => tar::EntryType::GNULongName,
    }
}

impl ArchiveInput {
    fn manifest(&self, blobs: &[(String, Vec<u8>)], entries: &[(String, Vec<u8>)]) -> Manifest {
        let view = if self.other_view { "other" } else { VIEW };
        let mut manifest = Manifest {
            archive_layout: ARCHIVE_LAYOUT,
            blob_format: BLOB_FORMAT,
            index_format: INDEX_FORMAT,
            git_cache_format: GIT_CACHE_FORMAT,
            git_history_format: GIT_HISTORY_FORMAT,
            extract_epoch: basemind_engine::extract::EXTRACT_EPOCH,
            resolve_epoch: basemind_engine::intel::model::RESOLVE_EPOCH,
            model_key: MODEL_KEY.to_string(),
            vectors: self.vectors,
            workspace_id: WORKSPACE.to_string(),
            group_id: GROUP.to_string(),
            view: view.to_string(),
            blobs: self
                .blobs
                .iter()
                .zip(blobs)
                .map(|(input, (name, bytes))| ManifestBlob {
                    name: name.clone(),
                    size: input.size_lie.unwrap_or(bytes.len() as u64),
                    blake3: digest_of(bytes, input.bad_digest),
                })
                .collect(),
            entries: entries
                .iter()
                .enumerate()
                .map(|(at, (path, bytes))| {
                    let (lie, bad) = match at.checked_sub(1).and_then(|i| self.group_files.get(i)) {
                        Some(file) => (file.size_lie, file.bad_digest),
                        None => (None, false),
                    };
                    ManifestEntry {
                        path: path.clone(),
                        size: lie.unwrap_or(bytes.len() as u64),
                        blake3: digest_of(bytes, bad),
                    }
                })
                .collect(),
        };
        if let Some(which) = self.corrupt_stamp {
            match which % 7 {
                0 => manifest.archive_layout = manifest.archive_layout.wrapping_add(1),
                1 => manifest.blob_format = manifest.blob_format.wrapping_add(1),
                2 => manifest.index_format = manifest.index_format.wrapping_add(1),
                3 => manifest.git_cache_format = manifest.git_cache_format.wrapping_add(1),
                4 => manifest.git_history_format = manifest.git_history_format.wrapping_add(1),
                5 => manifest.extract_epoch = manifest.extract_epoch.wrapping_add(1),
                _ => manifest.resolve_epoch = manifest.resolve_epoch.wrapping_add(1),
            }
        }
        manifest
    }

    /// The tar bytes this input describes.
    pub fn build(&self) -> Vec<u8> {
        let blobs: Vec<(String, Vec<u8>)> = self
            .blobs
            .iter()
            .map(|blob| {
                let suffix = BlobTier::ALL[usize::from(blob.tier) % BlobTier::ALL.len()].suffix();
                (format!("{}{suffix}", hashing::hex(&blob.seed)), blob.envelope.build())
            })
            .collect();
        let mut entries: Vec<(String, Vec<u8>)> = vec![(VIEW_MAP_ENTRY.to_string(), self.view_map.clone())];
        entries.extend(
            self.group_files
                .iter()
                .map(|file| (format!("group/{}", file.name), file.bytes.clone())),
        );
        let manifest = serde_json::to_vec(&self.manifest(&blobs, &entries)).expect("a manifest serializes");

        let mut builder = tar::Builder::new(Vec::new());
        let regular = tar::EntryType::Regular;
        if !self.manifest_last {
            append(&mut builder, b"manifest.json", &manifest, regular);
        }
        for (input, (name, bytes)) in self.blobs.iter().zip(&blobs) {
            if !input.omit {
                append(&mut builder, format!("blobs/{name}").as_bytes(), bytes, regular);
            }
        }
        for (at, (path, bytes)) in entries.iter().enumerate() {
            let omitted = at
                .checked_sub(1)
                .and_then(|i| self.group_files.get(i))
                .is_some_and(|f| f.omit);
            if !omitted {
                append(&mut builder, path.as_bytes(), bytes, regular);
            }
        }
        if let Some(name) = &self.extra_name {
            append(&mut builder, name, &self.extra_bytes, entry_type(self.extra_kind));
        }
        if self.manifest_last {
            append(&mut builder, b"manifest.json", &manifest, regular);
        }
        let mut out = builder.into_inner().expect("finishing a tar in memory cannot fail");
        out.extend_from_slice(&self.trailing);
        out
    }
}
