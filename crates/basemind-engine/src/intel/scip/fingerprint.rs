//! The identity of an index file, cheap enough to check on every scan.
//!
//! Hashing a gigabyte index to learn it is unchanged would cost more than the stage it saves. The
//! fingerprint is the path, the size, the mtime and a blake3 of the first and last MiB (where the
//! metadata and the most recently appended documents sit), plus the resolver epoch, so an unchanged
//! index costs one `stat` and two bounded reads, and a resolver change invalidates it. An index store
//! is a directory: its identity is its path and the modification time of the directory, which moves
//! when a unit or record file is added or removed.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

const EDGE_BYTES: u64 = 1024 * 1024;

/// The identity of one index file at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFingerprint {
    pub path: String,
    pub size: u64,
    pub modified_ns: u128,
    pub edge_digest: String,
    pub resolve_epoch: u16,
}

impl IndexFingerprint {
    /// Fingerprint the index at `path` under `resolve_epoch`.
    pub fn of(path: &Path, resolve_epoch: u16) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let size = meta.len();
        let modified_ns = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        if meta.is_dir() {
            return Ok(Self {
                path: path.to_string_lossy().into_owned(),
                size: 0,
                modified_ns,
                edge_digest: String::new(),
                resolve_epoch,
            });
        }
        let mut hasher = blake3::Hasher::new();
        let mut head = Vec::new();
        (&mut file).take(EDGE_BYTES).read_to_end(&mut head)?;
        hasher.update(&head);
        file.seek(SeekFrom::Start(size.saturating_sub(EDGE_BYTES)))?;
        let mut tail = Vec::new();
        (&mut file).take(EDGE_BYTES).read_to_end(&mut tail)?;
        hasher.update(&tail);
        Ok(Self {
            path: path.to_string_lossy().into_owned(),
            size,
            modified_ns,
            edge_digest: hasher.finalize().to_hex().to_string(),
            resolve_epoch,
        })
    }

    /// The fingerprint as one cache key.
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.path, self.size, self.modified_ns, self.edge_digest, self.resolve_epoch
        )
    }
}

#[cfg(test)]
#[path = "fingerprint_tests.rs"]
mod tests;
