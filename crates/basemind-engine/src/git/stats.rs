//! What each file of a commit changed in lines, and where a renamed file came from: the numbers the
//! git-history index stores beside a commit's changed-file list.
//!
//! The counts come from the first parent this clone holds, as `git log --numstat` prints them for a
//! merge by default. A binary file, a file over [`DIFF_SIDE_MAX_BYTES`] and a submodule count zero
//! lines: there is no line count to report for them, and zero keeps them out of a ranking by lines
//! rather than letting one generated blob dominate it.

use super::commit::{build_commit_info, classify_tree_change, commit_files_with_stats, decode_path};
use super::diff::{DIFF_SIDE_MAX_BYTES, looks_binary};
use super::{CommitInfo, Repo};
use crate::path::RelPath;

/// One file a commit changed: its line counts and, for a file git paired with a rename, the path it
/// had before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub path: RelPath,
    /// Lines the commit added to the file.
    pub added: u32,
    /// Lines the commit removed from the file.
    pub removed: u32,
    /// The path the file had in the parent, when the commit moved it.
    pub renamed_from: Option<RelPath>,
}

impl Repo {
    /// [`Repo::commit_records`] with each commit's [`FileStat`]s, from one tree diff per commit and
    /// one thread-local repository per call. A root commit has none.
    pub fn commit_records_with_stats(&self, shas: &[&str]) -> Vec<Option<(CommitInfo, Vec<FileStat>)>> {
        let local = self.local();
        shas.iter()
            .map(|sha| {
                let id = local.rev_parse_single(*sha).ok()?.detach();
                let mut info = build_commit_info(&local, id, false)?;
                let mut stats = Vec::new();
                info.files = commit_files_with_stats(&local, id, Some(&mut stats)).unwrap_or_default();
                // `info.files` is sorted by path; a stat of a file the commit does not list (a merge
                // keeps only what it changed against every parent) is dropped.
                stats.retain(|stat| info.files.binary_search_by(|(path, _)| path.cmp(&stat.path)).is_ok());
                Some((info, stats))
            })
            .collect()
    }
}

/// The [`FileStat`] of one change of a tree diff; `None` for a directory.
pub(super) fn change_stat(
    local: &gix::Repository,
    change: &gix::object::tree::diff::Change<'_, '_, '_>,
) -> Option<FileStat> {
    use gix::object::tree::diff::Change;
    let (path, _) = classify_tree_change(change)?;
    let (old, new, renamed_from) = match change {
        Change::Addition { id, .. } => (None, Some((*id).detach()), None),
        Change::Deletion { id, .. } => (Some((*id).detach()), None, None),
        Change::Modification { previous_id, id, .. } => (Some((*previous_id).detach()), Some((*id).detach()), None),
        Change::Rewrite {
            source_id,
            id,
            source_location,
            source_entry_mode,
            copy,
            ..
        } => {
            let from = (!*copy && !source_entry_mode.is_tree())
                .then(|| decode_path(source_location))
                .flatten();
            (Some((*source_id).detach()), Some((*id).detach()), from)
        }
    };
    let (added, removed) = if change.entry_mode().is_commit() {
        (0, 0)
    } else {
        line_delta(local, old, new)
    };
    Some(FileStat {
        path,
        added,
        removed,
        renamed_from,
    })
}

/// Lines added and removed going from the blob `old` to the blob `new` (`None` is an absent file).
fn line_delta(local: &gix::Repository, old: Option<gix::ObjectId>, new: Option<gix::ObjectId>) -> (u32, u32) {
    if old == new {
        return (0, 0);
    }
    let load = |id: Option<gix::ObjectId>| id.map_or(Some(Vec::new()), |id| blob_bytes(local, id));
    let (Some(old), Some(new)) = (load(old), load(new)) else {
        return (0, 0);
    };
    if looks_binary(&old) || looks_binary(&new) {
        return (0, 0);
    }
    line_changes(&old, &new)
}

/// The bytes of the blob `id`, `None` when it is over [`DIFF_SIDE_MAX_BYTES`] (read from its header,
/// so it is never inflated) or does not read.
fn blob_bytes(local: &gix::Repository, id: gix::ObjectId) -> Option<Vec<u8>> {
    let header = local.find_header(id).ok()?;
    if header.size() > DIFF_SIDE_MAX_BYTES {
        return None;
    }
    local.find_blob(id).ok().map(|blob| blob.data.clone())
}

/// Lines in `bytes`, the last one counted whether or not it ends in a newline.
fn line_count(bytes: &[u8]) -> u32 {
    let newlines = memchr::memchr_iter(b'\n', bytes).count();
    let unterminated = bytes.last().is_some_and(|last| *last != b'\n');
    (newlines + usize::from(unterminated)) as u32
}

/// Lines added and removed turning `old` into `new`, by the histogram diff `git diff --histogram`
/// runs.
fn line_changes(old: &[u8], new: &[u8]) -> (u32, u32) {
    if old.is_empty() {
        return (line_count(new), 0);
    }
    if new.is_empty() {
        return (0, line_count(old));
    }
    use gix::diff::blob::{Algorithm, InternedInput, diff_with_slider_heuristics, sources};
    let input = InternedInput::new(sources::byte_lines(old), sources::byte_lines(new));
    let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);
    (diff.count_additions(), diff.count_removals())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_line_edit_and_a_hundred_line_addition_count_their_own_lines() {
        let old = "a\nb\nc\n".as_bytes();
        assert_eq!(line_changes(old, "a\nB\nc\n".as_bytes()), (1, 1));
        let grown = format!("a\nb\nc\n{}", "x\n".repeat(100));
        assert_eq!(line_changes(old, grown.as_bytes()), (100, 0));
    }

    #[test]
    fn an_added_or_deleted_file_counts_every_line_including_an_unterminated_last() {
        assert_eq!(line_changes(b"", b"a\nb"), (2, 0));
        assert_eq!(line_changes(b"a\nb\n", b""), (0, 2));
        assert_eq!(line_count(b""), 0);
        assert_eq!(line_count(b"\n"), 1);
    }
}
