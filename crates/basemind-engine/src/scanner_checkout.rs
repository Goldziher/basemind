//! A git checkout's staging index as evidence that a file is unchanged.
//!
//! A fresh clone gives every file a new mtime, so the mtime gate of `process_file` finds nothing
//! unchanged and reads and hashes the whole tree, however little differs from the index being
//! reused. The staging index records the blob id git itself resolved each file to and the stat it
//! saw. When a file's stat still matches that record and the record is not racily clean (git's own
//! rule: an entry stamped no earlier than the index file could hide an edit made in the same
//! timestamp tick), git would call the file unmodified. This module takes git's word for it:
//! [`FileEntry::git_oid`](crate::store::FileEntry::git_oid) records that id, and an entry whose
//! recorded id equals the checkout's is unchanged with no read.
//!
//! Untracked and modified files have no vouching entry and fall through to the mtime and hash gate.

use std::path::Path;

use gix::index::entry::{Mode, stat::Options};

use crate::git::Repo;
use crate::store::FileEntry;

/// The staging index of the checkout a scan walks.
pub(crate) struct CheckoutIndex {
    index: gix::worktree::Index,
    stat_options: Options,
}

impl CheckoutIndex {
    /// The staging index of the git checkout rooted at `root`; `None` for a directory that is not
    /// one's root, a bare repository, or an index that cannot be read.
    pub(crate) fn load(root: &Path) -> Option<Self> {
        let repo = Repo::discover(root).ok()?;
        if !repo.has_work_tree() || !repo.origin_is_workdir() {
            return None;
        }
        let index = repo.local().index_or_empty().ok()?;
        Some(Self {
            index,
            stat_options: Options::default(),
        })
    }

    /// The blob id (hex) git's index holds for `rel`, when the index vouches that `meta` is the
    /// file it describes: a regular tracked file, a matching size and mtime second, and an entry
    /// that is not racily clean.
    pub(crate) fn clean_oid(&self, rel: &str, meta: &std::fs::Metadata) -> Option<String> {
        let entry = self.index.entry_by_path(gix::bstr::BStr::new(rel.as_bytes()))?;
        if entry.flags.stage_raw() != 0 || !is_regular(entry.mode) {
            return None;
        }
        if entry.stat.is_racy(self.index.timestamp(), self.stat_options) {
            return None;
        }
        let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        // The index stores the size truncated to 32 bits, as git does.
        let size = u32::try_from(meta.len() & u64::from(u32::MAX)).ok()?;
        let same_stat = u64::from(entry.stat.mtime.secs) == modified.as_secs() && entry.stat.size == size;
        same_stat.then(|| entry.id.to_string())
    }
}

fn is_regular(mode: Mode) -> bool {
    mode == Mode::FILE || mode == Mode::FILE_EXECUTABLE
}

/// Whether the checkout's index vouches that the file at `meta` is the content `existing` recorded.
pub(crate) fn vouches(
    checkout: Option<&CheckoutIndex>,
    rel: &str,
    meta: &std::fs::Metadata,
    existing: &FileEntry,
) -> bool {
    let (Some(checkout), Some(recorded)) = (checkout, existing.git_oid.as_deref()) else {
        return false;
    };
    checkout.clean_oid(rel, meta).is_some_and(|oid| oid == recorded)
}

/// The blob id to record for a file just read at `root/rel`, when the checkout's index vouches for it.
pub(crate) fn oid_to_record(checkout: Option<&CheckoutIndex>, root: &Path, rel: &str) -> Option<String> {
    let meta = std::fs::metadata(root.join(rel)).ok()?;
    checkout?.clean_oid(rel, &meta)
}

#[cfg(test)]
#[path = "scanner_checkout_tests.rs"]
mod tests;
