//! The janitor walk's drift check: does the tree still match what the index recorded?
//!
//! The watcher can die or lose events without telling anyone. The janitor therefore samples a
//! window of indexed files now and then and compares each file's size and mtime with the stamp
//! its scan stored. A file that is gone, or whose stamp differs, means the index lags the tree.
//! A file edited a moment ago may simply not have been rescanned yet, so a caller confirms a
//! candidate with [`still_drifted`] after a grace period before it reports drift.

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
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The files of a window of up to `sample` indexed entries, starting `cursor` entries in, that
/// [differ](differs) from the tree, and the cursor of the next window (back to 0 at the end).
pub fn sample_drifted(
    root: &Path,
    files: &AHashMap<RelPath, FileEntry>,
    cursor: usize,
    sample: usize,
) -> (Vec<RelPath>, usize) {
    let start = if cursor >= files.len() { 0 } else { cursor };
    let drifted = files
        .iter()
        .skip(start)
        .take(sample)
        .filter(|(rel, entry)| differs(root, rel, entry))
        .map(|(rel, _)| rel.clone())
        .collect();
    let next = start.saturating_add(sample);
    (drifted, if next >= files.len() { 0 } else { next })
}

/// Whether any of `candidates` still differs from the tree against the index as it is now. A
/// candidate the index no longer holds was removed by a rescan since, so it is not drift.
pub fn still_drifted(root: &Path, files: &AHashMap<RelPath, FileEntry>, candidates: &[RelPath]) -> bool {
    candidates
        .iter()
        .any(|rel| files.get(rel).is_some_and(|entry| differs(root, rel, entry)))
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod tests;
