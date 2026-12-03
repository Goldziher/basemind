//! The janitor walk's drift check: does the tree still match what the index recorded?
//!
//! The watcher can die or lose events without telling anyone. The janitor therefore samples a
//! window of indexed files now and then and compares each file's size and mtime with the stamp
//! its scan stored. A file that is gone, or whose stamp differs, means the index lags the tree.
//! A file edited a moment ago may simply not have been rescanned yet, so a caller confirms a
//! candidate with [`still_drifted`] after a grace period before it reports drift. A candidate whose
//! indexed stamp moved meanwhile was rescanned, so it is dropped rather than compared again.

use std::path::Path;

use ahash::AHashMap;

use crate::path::RelPath;
use crate::scanner_file::mtime_nanos;
use crate::store::FileEntry;

/// Whether `rel`, as it is on disk under `root`, differs from the stamp `entry` was indexed under.
/// A stamp mtime of 0 is "unknown" (see `scanner_file::settled_mtime`), so only the size is held
/// to it then. A file that cannot be read for a reason other than being absent is not drift.
pub fn differs(root: &Path, rel: &RelPath, entry: &FileEntry) -> bool {
    match std::fs::metadata(root.join(rel.to_path_buf())) {
        Ok(live) => live.len() != entry.size_bytes || (entry.mtime != 0 && mtime_nanos(&live) != entry.mtime),
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

/// A file [`sample_drifted`] found differing, with the indexed stamp it differed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The file's path.
    pub rel: RelPath,
    /// The indexed size when sampled.
    pub size_bytes: u64,
    /// The indexed mtime when sampled.
    pub mtime: i64,
}

impl Candidate {
    fn of(rel: &RelPath, entry: &FileEntry) -> Self {
        Self {
            rel: rel.clone(),
            size_bytes: entry.size_bytes,
            mtime: entry.mtime,
        }
    }

    fn indexed_as(&self, entry: &FileEntry) -> bool {
        self.size_bytes == entry.size_bytes && self.mtime == entry.mtime
    }
}

/// The files of a window of up to `sample` indexed entries, starting `cursor` entries in, that
/// [differ](differs) from the tree, and the cursor of the next window (back to 0 at the end).
pub fn sample_drifted(
    root: &Path,
    files: &AHashMap<RelPath, FileEntry>,
    cursor: usize,
    sample: usize,
) -> (Vec<Candidate>, usize) {
    let start = if cursor >= files.len() { 0 } else { cursor };
    let drifted = files
        .iter()
        .skip(start)
        .take(sample)
        .filter(|(rel, entry)| differs(root, rel, entry))
        .map(|(rel, entry)| Candidate::of(rel, entry))
        .collect();
    let next = start.saturating_add(sample);
    (drifted, if next >= files.len() { 0 } else { next })
}

/// Whether any of `candidates` still differs from the tree against the index as it is now. A
/// candidate the index no longer holds, or holds under another stamp, was rescanned since, so it
/// is not drift; the sweep meets it again on its next lap.
pub fn still_drifted(root: &Path, files: &AHashMap<RelPath, FileEntry>, candidates: &[Candidate]) -> bool {
    candidates.iter().any(|candidate| {
        files
            .get(&candidate.rel)
            .is_some_and(|entry| candidate.indexed_as(entry) && differs(root, &candidate.rel, entry))
    })
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod tests;
