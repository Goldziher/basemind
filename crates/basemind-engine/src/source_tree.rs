//! The files a scan indexes, as a trait the host can implement.
//!
//! [`SourceTree`] lists a tree's files with their sizes and reads one file's bytes. A scan over
//! [`ScanSource::Custom`](crate::scanner::ScanSource::Custom) takes its candidates and its bytes from
//! the tree and never opens the file system for them, so a bare repository's commit
//! ([`GitTreeSource`]) or a tree built in memory ([`MemTreeSource`]) is indexed with no work tree.
//!
//! Content keys stay the blake3 of the bytes: a git blob id is a SHA-1 over a header and is not
//! interchangeable with them, so the scan hashes what [`SourceTree::read`] returns.

use std::collections::BTreeMap;
use std::sync::Arc;

use thiserror::Error;

use crate::git::{GitError, Repo};
use crate::path::RelPath;

/// One file of a [`SourceTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEntry {
    /// The forward-slash path relative to the tree's root.
    pub path: RelPath,
    /// The file's size in bytes.
    pub size: u64,
}

/// Why a [`SourceTree`] could not list or read.
#[derive(Debug, Error)]
pub enum SourceError {
    /// The file is larger than the `max` the caller allows; `size` is its real size.
    #[error("the file is {size} bytes, over the allowed size")]
    TooLarge { size: u64 },
    /// The underlying store failed; the message names the operation.
    #[error("source tree error: {0}")]
    Other(String),
}

impl From<GitError> for SourceError {
    fn from(error: GitError) -> Self {
        Self::Other(error.to_string())
    }
}

/// A tree of files a scan can index.
pub trait SourceTree: Send + Sync {
    /// Every file in the tree, in any order. Directories are not entries.
    fn list(&self) -> Result<Vec<SourceEntry>, SourceError>;

    /// The bytes of `rel`; `None` when the tree has no such file. An implementation that knows the
    /// size first may answer [`SourceError::TooLarge`] for a file over `max` instead of reading it.
    fn read(&self, rel: &RelPath, max: u64) -> Result<Option<Vec<u8>>, SourceError>;
}

/// A tree held in memory: for tests and for hosts that build their files themselves.
#[derive(Debug, Clone, Default)]
pub struct MemTreeSource(BTreeMap<RelPath, Vec<u8>>);

impl MemTreeSource {
    /// A tree of `files`, each a path and its bytes.
    pub fn new<P: Into<RelPath>, B: Into<Vec<u8>>>(files: impl IntoIterator<Item = (P, B)>) -> Self {
        Self(
            files
                .into_iter()
                .map(|(path, bytes)| (path.into(), bytes.into()))
                .collect(),
        )
    }
}

impl SourceTree for MemTreeSource {
    fn list(&self) -> Result<Vec<SourceEntry>, SourceError> {
        Ok(self
            .0
            .iter()
            .map(|(path, bytes)| SourceEntry {
                path: path.clone(),
                size: bytes.len() as u64,
            })
            .collect())
    }

    fn read(&self, rel: &RelPath, max: u64) -> Result<Option<Vec<u8>>, SourceError> {
        let Some(bytes) = self.0.get(rel) else {
            return Ok(None);
        };
        let size = bytes.len() as u64;
        if size > max {
            return Err(SourceError::TooLarge { size });
        }
        Ok(Some(bytes.clone()))
    }
}

/// The tree of one commit of a git repository, bare or not, read from the object database with no
/// checkout.
pub struct GitTreeSource {
    repo: Arc<Repo>,
    sha: String,
}

impl GitTreeSource {
    /// The tree of the commit `rev` names in `repo`.
    pub fn new(repo: Arc<Repo>, rev: &str) -> Result<Self, SourceError> {
        let sha = repo.resolve_rev(rev)?;
        Ok(Self { repo, sha })
    }

    /// The 40-hex commit this tree reads.
    pub fn sha(&self) -> &str {
        &self.sha
    }
}

impl SourceTree for GitTreeSource {
    fn list(&self) -> Result<Vec<SourceEntry>, SourceError> {
        let paths = self.repo.list_paths_rev(&self.sha)?;
        let sizes = self.repo.rev_blob_sizes(&self.sha, paths.iter().map(String::as_str))?;
        if sizes.len() != paths.len() {
            return Err(SourceError::Other(format!(
                "the tree of {} lists {} files but {} have a readable header",
                self.sha,
                paths.len(),
                sizes.len()
            )));
        }
        Ok(paths
            .into_iter()
            .zip(sizes)
            .map(|(path, size)| SourceEntry {
                path: RelPath::from(path),
                size,
            })
            .collect())
    }

    fn read(&self, rel: &RelPath, max: u64) -> Result<Option<Vec<u8>>, SourceError> {
        // The object header gives the size without inflating the blob; a missing path has none.
        let path = rel.to_str_lossy();
        if let Some(&size) = self.repo.rev_blob_sizes(&self.sha, [path.as_ref()])?.first()
            && size > max
        {
            return Err(SourceError::TooLarge { size });
        }
        Ok(self.repo.read_blob_at_rev(&self.sha, rel)?)
    }
}

#[cfg(test)]
#[path = "source_tree_tests.rs"]
mod tests;
