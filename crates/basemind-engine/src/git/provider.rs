//! The read surface of git history as a crate-private trait: a seam for tests that need a
//! deterministic history, not an extension point.
//!
//! There is one real implementation, [`Repo`], and no consumer routes through the trait: the git
//! operations, the history-index builder and `ChangeScope` call `Repo` directly, and a second real
//! provider is not planned. The trait stays crate-private so a test can supply a small history;
//! making it public would promise an extension point nothing exercises.

#[cfg(test)]
use super::{BlameResult, ChangeKind, CommitInfo, GitError, Repo, WorkingTreeStatus};
use crate::path::RelPath;

/// One blob or symlink in a commit's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// The forward-slash path relative to the repository root.
    pub path: RelPath,
}

/// What a blame covers beyond the file and the commit it starts from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlameOpts {
    /// A 1-based inclusive line range to clamp the blame to; `None` blames the whole file.
    pub line_range: Option<(u32, u32)>,
}

/// Read-only access to a repository's history.
///
/// Every method takes the commit as a revision string a provider can resolve; [`resolve_rev`]
/// turns a rev-spec into the 40-hex commit id the others accept. An operation that needs a work
/// tree is absent from the trait: [`status`] returns `None` for a provider that has none.
///
/// [`resolve_rev`]: GitProvider::resolve_rev
/// [`status`]: GitProvider::status
#[cfg(test)]
// A test seam: the tests use the subset of the surface they need, so not every method is read.
#[allow(dead_code)]
pub(crate) trait GitProvider: Send + Sync {
    /// Resolve a rev-spec (`HEAD`, a branch, a partial id) to a full commit id.
    fn resolve_rev(&self, rev: &str) -> Result<String, GitError>;

    /// The commit `id` names, with the files it changed.
    fn commit(&self, id: &str) -> Result<CommitInfo, GitError>;

    /// Up to `limit` commits reachable from `from`, newest first; with `path`, only the commits
    /// that touched it.
    fn walk(&self, from: &str, path: Option<&RelPath>, limit: usize) -> Result<Vec<CommitInfo>, GitError>;

    /// The files the commit `id` changed against its first parent.
    fn commit_files(&self, id: &str) -> Result<Vec<(RelPath, ChangeKind)>, GitError>;

    /// The bytes of `path` at the commit `id`; `None` when the path does not exist there.
    fn read_blob(&self, id: &str, path: &RelPath) -> Result<Option<Vec<u8>>, GitError>;

    /// Every blob and symlink in the tree of the commit `id`.
    fn list_tree(&self, id: &str) -> Result<Vec<TreeEntry>, GitError>;

    /// Blame `path` as of the commit `id`.
    fn blame(&self, id: &str, path: &RelPath, opts: &BlameOpts) -> Result<BlameResult, GitError>;

    /// Whether history stops at a shallow boundary.
    fn is_shallow(&self) -> bool;

    /// The working-tree status; `None` when the provider has no work tree.
    fn status(&self) -> Option<WorkingTreeStatus>;
}

#[cfg(test)]
impl GitProvider for Repo {
    fn resolve_rev(&self, rev: &str) -> Result<String, GitError> {
        Repo::resolve_rev(self, rev)
    }

    fn commit(&self, id: &str) -> Result<CommitInfo, GitError> {
        self.commit_record(id).ok_or_else(|| GitError::Read {
            what: format!("commit {id}"),
            msg: "not a commit in this repository".to_string(),
        })
    }

    fn walk(&self, from: &str, path: Option<&RelPath>, limit: usize) -> Result<Vec<CommitInfo>, GitError> {
        match path {
            Some(path) => self.log_for_path_at(from, path, limit),
            None => self.log_paths_at(from, limit, false),
        }
    }

    fn commit_files(&self, id: &str) -> Result<Vec<(RelPath, ChangeKind)>, GitError> {
        self.commit_files_uncached(id)
    }

    fn read_blob(&self, id: &str, path: &RelPath) -> Result<Option<Vec<u8>>, GitError> {
        self.read_blob_at_rev(id, path)
    }

    fn list_tree(&self, id: &str) -> Result<Vec<TreeEntry>, GitError> {
        Ok(self
            .list_paths_rev(id)?
            .into_iter()
            .map(|path| TreeEntry {
                path: RelPath::from(path),
            })
            .collect())
    }

    fn blame(&self, id: &str, path: &RelPath, opts: &BlameOpts) -> Result<BlameResult, GitError> {
        self.blame_file(id, path, opts.line_range)
    }

    fn is_shallow(&self) -> bool {
        Repo::is_shallow(self)
    }

    fn status(&self) -> Option<WorkingTreeStatus> {
        self.status_porcelain().ok()
    }
}
