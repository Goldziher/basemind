//! The files a scan indexes, as a trait the host can implement.
//!
//! [`SourceTree`] lists a tree's files with their sizes and reads one file's bytes. A scan over
//! [`ScanSource::Custom`](crate::scanner::ScanSource::Custom) takes its candidates and its bytes from
//! the tree and never opens the file system for them, so a bare repository's commit
//! ([`GitTreeSource`]) or a tree built in memory ([`MemTreeSource`]) is indexed with no work tree.
//! The three built-in sources are trees too: [`WorkTreeSource`] over a checkout, [`StagedTree`] over
//! the git index and [`GitTreeSource`] over a commit.
//!
//! A tree may report no root ([`SourceTree::root`]): the files exist only in memory or in a bare
//! repository's object database, so a scan over it skips everything that describes a real directory
//! (see [`ScanSource::root`](crate::scanner::ScanSource::root)).
//!
//! Content keys stay the blake3 of the bytes: a git blob id is a SHA-1 over a header and is not
//! interchangeable with them, so the scan hashes what [`SourceTree::read`] returns.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use thiserror::Error;

use crate::call_control::CallControl;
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
    /// The call was cancelled before the tree read it.
    #[error("the source tree call was cancelled")]
    Cancelled,
    /// The underlying store failed; the message names the operation.
    #[error("source tree error: {0}")]
    Other(String),
}

impl From<GitError> for SourceError {
    fn from(error: GitError) -> Self {
        Self::Other(error.to_string())
    }
}

/// `Err(Cancelled)` once the caller's control is stopped, so a tree stops between files.
fn check(control: &CallControl) -> Result<(), SourceError> {
    if control.is_stopped() {
        Err(SourceError::Cancelled)
    } else {
        Ok(())
    }
}

/// A tree of files a scan can index.
pub trait SourceTree: Send + Sync {
    /// The directory the tree's files stand on, when it has one. `None` for a tree held in memory or
    /// read from a bare repository's object database: no directory on disk describes it, so a scan
    /// skips the root guard, dependency documentation, the status sidecar and the scan breadcrumbs.
    fn root(&self) -> Option<&Path> {
        None
    }

    /// Every file in the tree, in any order. Directories are not entries.
    fn list(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError>;

    /// The bytes of `rel`; `None` when the tree has no such file. An implementation that knows the
    /// size first answers [`SourceError::TooLarge`] for a file over `max` instead of reading it.
    fn read(&self, rel: &RelPath, max: u64, control: &CallControl) -> Result<Option<Vec<u8>>, SourceError>;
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
    fn list(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError> {
        check(control)?;
        Ok(self
            .0
            .iter()
            .map(|(path, bytes)| SourceEntry {
                path: path.clone(),
                size: bytes.len() as u64,
            })
            .collect())
    }

    fn read(&self, rel: &RelPath, max: u64, control: &CallControl) -> Result<Option<Vec<u8>>, SourceError> {
        check(control)?;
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

/// A checked-out directory: the files a working-tree scan sees, read with the scan's confinement
/// rules (symlinks not followed unless the operator granted it, the size cap enforced on the read).
pub struct WorkTreeSource {
    root: PathBuf,
    follow_symlinks: bool,
}

impl WorkTreeSource {
    /// The checkout at `root`, refusing symlinks as a scan does by default.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            follow_symlinks: false,
        }
    }

    /// [`new`](Self::new) with `scan.follow_symlinks` as the scan applied it.
    pub fn following_symlinks(root: impl Into<PathBuf>, follow_symlinks: bool) -> Self {
        Self {
            root: root.into(),
            follow_symlinks,
        }
    }

    /// The bytes of `rel`, its size and its modified time in nanoseconds, as a scan reads them.
    pub(crate) fn read_stamped(
        root: &Path,
        rel: &str,
        max: u64,
        follow_symlinks: bool,
    ) -> Result<Option<(Vec<u8>, u64, i64)>, SourceError> {
        match crate::scanner_file::read_working_tree(root, rel, max, follow_symlinks) {
            Ok(triple) => Ok(Some(triple)),
            Err(crate::scanner::FileStatus::SkippedTooLarge { size }) => Err(SourceError::TooLarge { size }),
            Err(crate::scanner::FileStatus::ReadFailed {
                kind: ErrorKind::NotFound,
                ..
            }) => Ok(None),
            Err(other) => Err(SourceError::Other(format!("{other:?}"))),
        }
    }

    /// Every regular file under the root, in path order, skipping `.git`. Gitignored files are listed
    /// too: a scan applies its own include/exclude filters to the entries. A symlink is followed only
    /// when the source was built with [`following_symlinks`](Self::following_symlinks), the same rule
    /// [`read`](SourceTree::read) applies.
    fn walk(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError> {
        fn visit(
            root: &Path,
            dir: &Path,
            out: &mut Vec<SourceEntry>,
            control: &CallControl,
            follow: bool,
            seen: &mut std::collections::HashSet<PathBuf>,
        ) -> Result<(), SourceError> {
            check(control)?;
            let entries = std::fs::read_dir(dir).map_err(|error| SourceError::Other(error.to_string()))?;
            for entry in entries {
                let entry = entry.map_err(|error| SourceError::Other(error.to_string()))?;
                let path = entry.path();
                let name = entry.file_name();
                if name == std::ffi::OsStr::new(".git") {
                    continue;
                }
                // `DirEntry::metadata` never follows a link; a following source stats the target and
                // remembers each directory it enters, so a link cycle cannot recurse forever.
                let metadata = if follow {
                    std::fs::metadata(&path)
                } else {
                    entry.metadata()
                }
                .map_err(|error| SourceError::Other(error.to_string()))?;
                if metadata.is_dir() {
                    if follow {
                        let canonical = path
                            .canonicalize()
                            .map_err(|error| SourceError::Other(error.to_string()))?;
                        if !seen.insert(canonical) {
                            continue;
                        }
                    }
                    visit(root, &path, out, control, follow, seen)?;
                } else if metadata.is_file() {
                    let Some(rel) = path.strip_prefix(root).ok().and_then(|rel| rel.to_str()) else {
                        continue;
                    };
                    out.push(SourceEntry {
                        path: RelPath::from(rel.replace('\\', "/")),
                        size: metadata.len(),
                    });
                }
            }
            Ok(())
        }

        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if self.follow_symlinks
            && let Ok(root) = self.root.canonicalize()
        {
            seen.insert(root);
        }
        visit(
            &self.root,
            &self.root,
            &mut out,
            control,
            self.follow_symlinks,
            &mut seen,
        )?;
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

impl SourceTree for WorkTreeSource {
    fn root(&self) -> Option<&Path> {
        Some(&self.root)
    }

    fn list(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError> {
        self.walk(control)
    }

    fn read(&self, rel: &RelPath, max: u64, control: &CallControl) -> Result<Option<Vec<u8>>, SourceError> {
        check(control)?;
        // `read_working_tree` exempts a leading `/` as a `scan.extra_roots` key, so a path this
        // tree's root does not contain must be refused before it reaches that read: this tree
        // indexes one checkout and nothing outside it.
        if crate::path::lexical_file(Path::new(""), rel).is_err() {
            return Ok(None);
        }
        let Some(rel) = rel.as_str() else {
            return Ok(None);
        };
        Self::read_stamped(&self.root, rel, max, self.follow_symlinks).map(|read| read.map(|(bytes, _, _)| bytes))
    }
}

/// The staging index of a repository: what `git commit` would record, whether or not it was
/// committed.
pub struct StagedTree {
    repo: Arc<Repo>,
}

impl StagedTree {
    /// The index of `repo`.
    pub fn new(repo: Arc<Repo>) -> Self {
        Self { repo }
    }
}

impl SourceTree for StagedTree {
    fn root(&self) -> Option<&Path> {
        self.repo.has_work_tree().then(|| self.repo.workdir())
    }

    fn list(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError> {
        check(control)?;
        Ok(self
            .repo
            .staged_tree_entries()?
            .into_iter()
            .map(|(path, size)| SourceEntry {
                path: RelPath::from(path),
                size,
            })
            .collect())
    }

    fn read(&self, rel: &RelPath, max: u64, control: &CallControl) -> Result<Option<Vec<u8>>, SourceError> {
        check(control)?;
        let Some(path) = rel.as_str() else {
            return Ok(None);
        };
        // The object header gives the size without inflating the blob; a path the index lacks has none.
        if let Some(&size) = self.repo.staged_blob_sizes([path])?.first()
            && size > max
        {
            return Err(SourceError::TooLarge { size });
        }
        Ok(self.repo.read_blob_staged(path)?)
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

    /// The tree of the already-resolved commit `sha`, without resolving a rev-spec again.
    pub(crate) fn at(repo: Arc<Repo>, sha: String) -> Self {
        Self { repo, sha }
    }

    /// The 40-hex commit this tree reads.
    pub fn sha(&self) -> &str {
        &self.sha
    }
}

impl SourceTree for GitTreeSource {
    fn root(&self) -> Option<&Path> {
        self.repo.has_work_tree().then(|| self.repo.workdir())
    }

    fn list(&self, control: &CallControl) -> Result<Vec<SourceEntry>, SourceError> {
        check(control)?;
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

    fn read(&self, rel: &RelPath, max: u64, control: &CallControl) -> Result<Option<Vec<u8>>, SourceError> {
        check(control)?;
        // The object header gives the size without inflating the blob; a missing path has none. A
        // non-UTF-8 path has no header lookup form, so it is read without the size precheck.
        if let Some(path) = rel.as_str()
            && let Some(&size) = self.repo.rev_blob_sizes(&self.sha, [path])?.first()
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
