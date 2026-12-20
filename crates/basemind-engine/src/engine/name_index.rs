//! The distinct symbol names of a file view, sorted and persisted beside the term index.
//!
//! `code_symbols` ranks names (exact, prefix, substring) before it needs any span, and most of a
//! corpus's symbols repeat a name another file already defines. Sweeping every file's term blob for
//! a needle costs the whole corpus; one `memmem` pass over each distinct name once costs a fraction
//! of it, and the names that match then lead, through the persisted `symbols_by_name` rows, to the
//! few outlines that define them.
//!
//! The sidecar (`term_names.bin`) is stamped with the digest [`term_index_disk::stamp`] computes for
//! the file view it was derived from and sealed with a digest of its body, so an edit, add, delete,
//! extract-epoch refresh, format change or damage makes it unreadable. A reader that cannot use it
//! falls back to the term sweep, which answers the same ranks, totals and cursors.
//!
//! Layout, little-endian: magic, `u32` format, 32-byte stamp, `u32` name count, one `u32` end offset
//! per name, `u32` blob length, the blob (every name followed by a NUL, in byte order), and the
//! 32-byte digest of everything before it.

use std::path::Path;

use ahash::AHashSet;

use crate::engine::l1_cache::FileIndexView;
use crate::engine::term_index::TermIndex;
use crate::engine::term_index_disk::{Cursor, DIGEST_LEN, stamp, write_atomic};
use crate::version::NAME_INDEX_FORMAT;

const MAGIC: &[u8; 8] = b"BMNAMES\0";
const SEP: u8 = 0;
const HEADER_LEN: usize = MAGIC.len() + size_of::<u32>() + DIGEST_LEN;

/// Longest name the persisted `symbols_by_name` rows can address (a `u16` length prefix); a longer
/// one has no holder to resolve, so it is not listed.
pub(crate) const NAME_LEN_MAX: usize = u16::MAX as usize;

/// Sorted, distinct symbol names of one file view.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NameIndex {
    /// Every name followed by [`SEP`], in byte order.
    blob: Box<[u8]>,
    /// End offset (the position of its [`SEP`]) of each name in `blob`.
    ends: Box<[u32]>,
}

impl NameIndex {
    /// The distinct names of every symbol `terms` holds.
    pub(crate) fn from_terms(terms: &TermIndex) -> Self {
        let mut distinct: AHashSet<&[u8]> = AHashSet::new();
        for (_, file) in terms.iter() {
            distinct.extend(
                file.symbols()
                    .map(|(_, name, _)| name)
                    .filter(|name| name.len() <= NAME_LEN_MAX),
            );
        }
        let mut sorted: Vec<&[u8]> = distinct.into_iter().collect();
        sorted.sort_unstable();
        Self::from_sorted(&sorted)
    }

    fn from_sorted(names: &[&[u8]]) -> Self {
        let mut blob = Vec::with_capacity(names.iter().map(|name| name.len() + 1).sum());
        let mut ends = Vec::with_capacity(names.len());
        for name in names {
            blob.extend_from_slice(name);
            ends.push(blob.len() as u32);
            blob.push(SEP);
        }
        Self {
            blob: blob.into(),
            ends: ends.into(),
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    fn name(&self, idx: usize) -> &[u8] {
        let start = if idx == 0 { 0 } else { self.ends[idx - 1] as usize + 1 };
        &self.blob[start..self.ends[idx] as usize]
    }

    /// Every name containing the needle, in byte order, or `None` once more than `cap` match (the
    /// caller then answers from the term sweep).
    pub(crate) fn matching(&self, finder: &memchr::memmem::Finder<'_>, cap: usize) -> Option<Vec<&[u8]>> {
        let mut found = Vec::new();
        let mut from = 0usize;
        let mut last = 0usize;
        while let Some(rest) = self.blob.get(from..) {
            let Some(at) = finder.find(rest) else { break };
            let pos = from + at;
            let idx = last + self.ends[last..].partition_point(|&end| (end as usize) <= pos);
            let Some(&end) = self.ends.get(idx) else { break };
            from = end as usize + 1;
            last = idx + 1;
            if pos + finder.needle().len() > end as usize {
                continue;
            }
            if found.len() >= cap {
                return None;
            }
            found.push(self.name(idx));
        }
        Some(found)
    }

    /// Whether any name contains the needle.
    pub(crate) fn contains_any(&self, finder: &memchr::memmem::Finder<'_>) -> bool {
        self.matching(finder, 0).is_none()
    }

    fn encode(&self, stamp: &[u8; DIGEST_LEN]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.blob.len() + self.ends.len() * 4 + 8 + DIGEST_LEN);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&NAME_INDEX_FORMAT.to_le_bytes());
        out.extend_from_slice(stamp);
        out.extend_from_slice(&(self.ends.len() as u32).to_le_bytes());
        for end in &self.ends {
            out.extend_from_slice(&end.to_le_bytes());
        }
        out.extend_from_slice(&(self.blob.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.blob);
        let digest = blake3::hash(&out);
        out.extend_from_slice(digest.as_bytes());
        out
    }

    /// The names a sidecar body holds, or `None` unless they are a well-formed list: every end
    /// strictly after the one before it, at a separator, the last one closing the blob.
    fn from_parts(ends: Box<[u32]>, blob: &[u8]) -> Option<Self> {
        let mut previous: Option<u32> = None;
        for &end in &ends {
            if previous.is_some_and(|prev| end <= prev) || blob.get(end as usize) != Some(&SEP) {
                return None;
            }
            previous = Some(end);
        }
        (blob.len() == previous.map_or(0, |last| last as usize + 1)).then(|| Self {
            blob: blob.into(),
            ends,
        })
    }
}

/// The stamp a sidecar's leading bytes carry, when they are those of a sidecar of this format.
fn stamp_of(bytes: &[u8]) -> Option<[u8; DIGEST_LEN]> {
    let mut cursor = Cursor(bytes);
    if cursor.take(MAGIC.len())? != MAGIC || cursor.u32()? != NAME_INDEX_FORMAT {
        return None;
    }
    cursor.take(DIGEST_LEN)?.try_into().ok()
}

fn decode(bytes: &[u8], files: &FileIndexView) -> Option<NameIndex> {
    let (body, digest) = bytes.split_at_checked(bytes.len().checked_sub(DIGEST_LEN)?)?;
    if blake3::hash(body).as_bytes() != digest || stamp_of(body)? != stamp(files) {
        return None;
    }
    let mut cursor = Cursor(body.get(HEADER_LEN..)?);
    let (_, ends) = cursor.counted(size_of::<u32>())?;
    let ends: Box<[u32]> = ends
        .as_chunks::<{ size_of::<u32>() }>()
        .0
        .iter()
        .map(|end| u32::from_le_bytes(*end))
        .collect();
    let (_, blob) = cursor.counted(1)?;
    if !cursor.0.is_empty() {
        return None;
    }
    NameIndex::from_parts(ends, blob)
}

/// The name list the sidecar at `path` holds for `files`, or `None` when there is none or it is not
/// exactly the list derived from `files`.
pub(crate) fn load(path: &Path, files: &FileIndexView) -> Option<NameIndex> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::debug!(path = %path.display(), %error, "name index sidecar unreadable; deriving");
            return None;
        }
    };
    let loaded = decode(&bytes, files);
    if loaded.is_none() {
        tracing::debug!(path = %path.display(), "name index sidecar is stale or damaged; deriving");
    }
    loaded
}

/// Whether the sidecar at `path` is the one [`write`] would produce for `files`: only its header is
/// read.
pub(crate) fn is_current(path: &Path, files: &FileIndexView) -> bool {
    use std::io::Read;
    let mut header = vec![0u8; HEADER_LEN];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut header));
    read.is_ok() && stamp_of(&header).is_some_and(|written| written == stamp(files))
}

/// Persist `names` as the sidecar of `files` at `path`, atomically.
pub(crate) fn write(path: &Path, files: &FileIndexView, names: &NameIndex) -> std::io::Result<()> {
    write_atomic(path, &names.encode(&stamp(files)))
}

#[cfg(test)]
#[path = "name_index_tests.rs"]
mod tests;
