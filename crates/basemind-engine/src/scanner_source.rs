//! Where a scan takes its files from: the working-tree walk, the git index, a commit, or a tree the
//! host supplies. Split out of `scanner.rs` to keep that module under the size cap; `scanner`
//! re-exports everything here so `crate::scanner::ScanSource` stays the public name.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::git::Repo;
use crate::source_tree::{GitTreeSource, SourceTree, StagedTree};

/// What state of the repository the scanner indexes from.
///
/// Every variant is a tree: `WorkingTree` walks the checkout and reads it through
/// [`WorkTreeSource`](crate::source_tree::WorkTreeSource), `Staged` lists and reads the git index
/// through [`StagedTree`], and `Rev` reads a commit's tree through
/// [`GitTreeSource`](crate::source_tree::GitTreeSource). `Custom` is a tree the host supplies (a
/// bare repository's commit, a tree in memory). `scan`'s `root` still names the workspace the index
/// is stored under.
///
/// [`ScanSource::root`] says whether a real directory stands behind the source. One that reports no
/// root (a bare commit, an in-memory tree) needs no directory on disk: the scan skips the workspace
/// root guard, dependency documentation, the status sidecar and the scan breadcrumbs, all of which
/// describe a real source directory.
#[derive(Clone)]
#[non_exhaustive]
pub enum ScanSource {
    WorkingTree,
    Staged(Arc<Repo>),
    Rev { repo: Arc<Repo>, sha: String },
    Custom(Arc<dyn SourceTree>),
}

impl ScanSource {
    pub(crate) fn label(&self) -> String {
        match self {
            ScanSource::WorkingTree => "working tree".to_string(),
            ScanSource::Staged(_) => "staged index".to_string(),
            ScanSource::Rev { sha, .. } => format!("rev {}", &sha[..7.min(sha.len())]),
            ScanSource::Custom(_) => "custom source tree".to_string(),
        }
    }

    /// The tree this source lists and reads through, or `None` for the working-tree walk, whose
    /// candidates come from the gitignore-aware walker.
    pub(crate) fn tree(&self) -> Option<Arc<dyn SourceTree>> {
        match self {
            ScanSource::WorkingTree => None,
            ScanSource::Staged(repo) => Some(Arc::new(StagedTree::new(repo.clone()))),
            ScanSource::Rev { repo, sha } => Some(Arc::new(GitTreeSource::at(repo.clone(), sha.clone()))),
            ScanSource::Custom(tree) => Some(tree.clone()),
        }
    }

    /// The directory the source's files stand on, or `None` when no directory describes them.
    ///
    /// `workspace_root` names the directory a working-tree pass walks. A bare repository's index or
    /// commit and a tree held in memory have no checkout, so they report `None`; a custom tree
    /// reports whatever its [`SourceTree::root`] does.
    pub fn root(&self, workspace_root: &Path) -> Option<PathBuf> {
        match self {
            ScanSource::WorkingTree => Some(workspace_root.to_path_buf()),
            ScanSource::Staged(repo) | ScanSource::Rev { repo, .. } => {
                repo.has_work_tree().then(|| workspace_root.to_path_buf())
            }
            ScanSource::Custom(tree) => tree.root().map(Path::to_path_buf),
        }
    }
}

/// Pull submodule roots for the active scan source. WorkingTree opens a fresh `Repo` on the root
/// (cheap; fails silently when the directory isn't a repo). Staged/Rev reuses the repo handle
/// already carried by `ScanSource`. Failures degrade to an empty Vec so a missing or malformed
/// `.gitmodules` never blocks the scan.
pub(crate) fn submodule_roots_for_source(root: &Path, source: &ScanSource) -> Vec<String> {
    let paths = match source {
        ScanSource::Staged(repo) | ScanSource::Rev { repo, .. } => repo.submodule_paths(),
        ScanSource::WorkingTree => match Repo::discover(root) {
            Ok(r) => r.submodule_paths(),
            Err(_) => Vec::new(),
        },
        ScanSource::Custom(_) => Vec::new(),
    };
    paths.into_iter().map(|p| p.to_str_lossy().into_owned()).collect()
}
