//! The files two revisions differ in: the tree-to-tree diff a change scope between two revisions
//! reads (`engine::scope`), and the merge base a three-dot or bare-revision scope starts from. Kept
//! beside `commit.rs` so the gix boundary stays inside `git`.

use super::commit::{classify_tree_change, decode_path};
use super::{ChangeKind, GitError, Repo};
use crate::path::RelPath;

/// A file that differs between two revisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevFileChange {
    /// The path at the newer revision (at the older one, for a deleted file).
    pub path: RelPath,
    /// The path at the older revision, when git paired the file with a rename.
    pub old_path: Option<RelPath>,
    pub kind: ChangeKind,
}

impl Repo {
    /// The files that differ between the trees of `from` and `to`, sorted by path, with rename
    /// detection: a moved file is one `Renamed` entry naming its source, not an add and a delete.
    /// Each side is peeled to its tree as in [`Repo::changed_paths_between`]; a directory is never
    /// named.
    pub fn changed_files_between(&self, from: &str, to: &str) -> Result<Vec<RevFileChange>, GitError> {
        let local = self.local();
        let old = peeled_tree(&local, from)?;
        let new = peeled_tree(&local, to)?;
        let read_error = |msg: String| GitError::Read {
            what: format!("diff {from}..{to}"),
            msg,
        };
        let mut platform = old.changes().map_err(|e| read_error(e.to_string()))?;
        let mut out = Vec::new();
        platform
            .for_each_to_obtain_tree(&new, |change| {
                if let Some((path, kind)) = classify_tree_change(&change) {
                    let old_path = match &change {
                        gix::object::tree::diff::Change::Rewrite {
                            source_location,
                            source_entry_mode,
                            copy: false,
                            ..
                        } if !source_entry_mode.is_tree() => decode_path(source_location),
                        _ => None,
                    };
                    out.push(RevFileChange { path, old_path, kind });
                }
                Ok(gix::object::tree::diff::Action::Continue(()))
            })
            .map_err(|e| read_error(e.to_string()))?;
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Every file whose entry differs between the trees of `from` and `to`, sorted and
    /// deduplicated, as `git diff --name-only from to` lists them. Each side is any revision git
    /// can parse and is peeled to its tree, so an annotated tag names its commit's tree. A rename
    /// names both its source and its destination; a directory is never named.
    pub fn changed_paths_between(&self, from: &str, to: &str) -> Result<Vec<RelPath>, GitError> {
        let local = self.local();
        let old = peeled_tree(&local, from)?;
        let new = peeled_tree(&local, to)?;
        let read_error = |msg: String| GitError::Read {
            what: format!("diff {from}..{to}"),
            msg,
        };
        let mut platform = old.changes().map_err(|e| read_error(e.to_string()))?;
        let mut out = Vec::new();
        platform
            .for_each_to_obtain_tree(&new, |change| {
                if let Some((path, _)) = classify_tree_change(&change) {
                    out.push(path);
                }
                if let gix::object::tree::diff::Change::Rewrite {
                    source_location,
                    source_entry_mode,
                    copy: false,
                    ..
                } = &change
                    && !source_entry_mode.is_tree()
                    && let Some(source) = decode_path(source_location)
                {
                    out.push(source);
                }
                Ok(gix::object::tree::diff::Action::Continue(()))
            })
            .map_err(|e| read_error(e.to_string()))?;
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// The best common ancestor of `one` and `two` (40-hex), as `git merge-base one two` prints it,
    /// or `None` when their histories share no commit. Each side is any revision git can parse and
    /// is peeled to its commit, so an annotated tag names its commit.
    pub fn merge_base(&self, one: &str, two: &str) -> Result<Option<String>, GitError> {
        let local = self.local();
        let first = peeled_commit(&local, one)?;
        let second = peeled_commit(&local, two)?;
        let base = local.merge_base(first, second).map_err(|e| GitError::Read {
            what: format!("merge base of {one} and {two}"),
            msg: e.to_string(),
        })?;
        Ok(base.map(|id| id.to_string()))
    }
}

/// The commit `rev` names, through any tag on the way.
fn peeled_commit(local: &gix::Repository, rev: &str) -> Result<gix::ObjectId, GitError> {
    local
        .rev_parse_single(format!("{rev}^{{commit}}").as_str())
        .map(|id| id.detach())
        .map_err(|e| GitError::RevParse {
            rev: rev.to_string(),
            msg: e.to_string(),
        })
}

/// The tree `rev` names, through any tag or commit on the way.
fn peeled_tree<'r>(local: &'r gix::Repository, rev: &str) -> Result<gix::Tree<'r>, GitError> {
    let id = local.rev_parse_single(rev).map_err(|e| GitError::RevParse {
        rev: rev.to_string(),
        msg: e.to_string(),
    })?;
    let object = id.object().map_err(|e| GitError::Read {
        what: rev.to_string(),
        msg: e.to_string(),
    })?;
    object.peel_to_tree().map_err(|e| GitError::RevParse {
        rev: rev.to_string(),
        msg: format!("does not name a tree: {e}"),
    })
}
