//! Where a scan takes its files from: the working-tree walk, the git index, a commit, or a tree the
//! host supplies. Split out of `scanner.rs` to keep that module under the size cap; `scanner`
//! re-exports everything here so `crate::scanner::ScanSource` stays the public name.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::git::Repo;
use crate::source_tree::{GitTreeSource, SourceTree, StagedTree};
use crate::store::{Index, Store, StoreError, ViewOnOpen, ViewStamp};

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
    pub(crate) fn revision_for_view(&self, view: &str) -> Result<Option<&str>, StoreError> {
        if !view.starts_with("rev-") {
            return Ok(None);
        }
        match self {
            Self::Rev { sha, .. } => Ok(Some(sha)),
            _ => Err(StoreError::RevisionViewRequiresRevision { view: view.to_owned() }),
        }
    }

    pub(crate) fn finish_revision_view(&self, store: &mut Store) -> Result<(), StoreError> {
        if self.revision_for_view(&store.view)?.is_some() {
            store.revision_snapshot = Some(publish_revision(&store.view_dir)?);
        }
        Ok(())
    }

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

const REVISION_OWNER: &str = "revision-owner";
const REVISION_IN_PROGRESS: &str = "revision-in-progress";
const REVISION_PUBLICATIONS: &str = "revision-publications";
const FULL_COMMIT_LENGTH: usize = 40;

/// A completed view at a particular map and publication sequence. Even identical maps advance
/// the sequence, so a reader that loaded during a concurrent scan cannot become certified by it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RevisionSnapshot {
    map: ViewStamp,
    publications: u64,
}

fn is_full_commit(sha: &str) -> bool {
    sha.len() == FULL_COMMIT_LENGTH && sha.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn stamped_revision(index: &Index) -> Option<&str> {
    let revision = index.provenance.as_ref()?.revision.as_ref()?;
    revision
        .commit
        .as_deref()
        .filter(|sha| !revision.dirty && is_full_commit(sha))
}

/// A durable owner survives an interrupted rebuild; only a usable index can certify it for reads.
pub(crate) fn certified_view_revision(store: &Store) -> Result<Option<&str>, StoreError> {
    let Some(short) = store.view.strip_prefix("rev-") else {
        return Ok(None);
    };
    let Some(revision) = stamped_revision(&store.index).filter(|sha| sha.starts_with(short)) else {
        return Ok(None);
    };
    if store.rescan_owed()
        || store.revision_snapshot.is_none()
        || store.revision_snapshot != revision_snapshot(&store.view_dir)?
    {
        return Ok(None);
    }
    let owner = revision_view_owner(&store.view_dir)?;
    Ok(owner
        .as_deref()
        .is_none_or(|owner| owner == revision)
        .then_some(revision))
}

/// Under the writer lock, verify the revision before recovery. Returns whether its group rows
/// must be empty because neither a durable owner nor a completed stamp establishes ownership.
pub(crate) fn check_revision_open(
    view: &str,
    view_dir: &Path,
    revision: &str,
    on_open: &ViewOnOpen,
) -> Result<bool, StoreError> {
    if !is_full_commit(revision)
        || !view
            .strip_prefix("rev-")
            .is_some_and(|short| revision.starts_with(short))
    {
        return Err(StoreError::RevisionViewRequiresRevision { view: view.to_owned() });
    }
    let owner = revision_view_owner(view_dir)?;
    let historical = match on_open {
        ViewOnOpen::Keep(index) => stamped_revision(index),
        _ => None,
    };
    if owner.is_none() && historical.is_none() {
        let cached_data = match on_open {
            ViewOnOpen::Keep(index) => index.generation > 0 || !index.files.is_empty() || !index.doc_files.is_empty(),
            ViewOnOpen::OlderSchema { .. } | ViewOnOpen::Discard(_) => true,
            ViewOnOpen::Absent | ViewOnOpen::Refuse(_) => false,
        };
        if cached_data {
            return Err(StoreError::RevisionViewUnowned { view: view.to_owned() });
        }
    }
    check_revision_owner(view, revision, owner.as_deref(), historical)?;
    Ok(owner.is_none() && historical.is_none())
}

fn check_revision_owner(
    view: &str,
    revision: &str,
    owner: Option<&str>,
    historical: Option<&str>,
) -> Result<(), StoreError> {
    if let Some(owner) = owner.into_iter().chain(historical).find(|owner| *owner != revision) {
        return Err(StoreError::RevisionViewConflict {
            view: view.to_owned(),
            revision: revision.to_owned(),
            owner: owner.to_owned(),
        });
    }
    Ok(())
}

/// Called only after the writer validated the existing map and, if ownerless, the scoped rows.
pub(crate) fn claim_revision_owner(store: &mut Store, sha: &str) -> Result<(), StoreError> {
    let owner = revision_view_owner(&store.view_dir)?;
    let historical = stamped_revision(&store.index);
    check_revision_owner(&store.view, sha, owner.as_deref(), historical)?;
    if owner.is_some() {
        sync_revision_owner(store)?;
    } else {
        write_revision_owner(store, sha)?;
    }
    mark_revision_in_progress(&store.view_dir)?;
    store.revision_snapshot = None;
    store.revision_writer = true;
    Ok(())
}

fn revision_view_owner(view_dir: &Path) -> Result<Option<String>, StoreError> {
    let path = view_dir.join(REVISION_OWNER);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(StoreError::Io { path, source }),
    };
    let mut sha = String::new();
    file.take((FULL_COMMIT_LENGTH + 1) as u64)
        .read_to_string(&mut sha)
        .map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
    if !is_full_commit(&sha) {
        return Err(StoreError::Io {
            path,
            source: std::io::Error::new(ErrorKind::InvalidData, "invalid revision view owner"),
        });
    }
    Ok(Some(sha))
}

fn write_revision_owner(store: &Store, sha: &str) -> Result<(), StoreError> {
    let path = store.view_dir.join(REVISION_OWNER);
    // The writer lock guards this single assignment. If it dies during the write, an invalid
    // marker refuses the next scan. The marker is durable before the scan can write rows. ~keep
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
    file.write_all(sha.as_bytes())
        .map_err(|source| StoreError::Io { path, source })?;
    sync_revision_owner(store)
}

fn sync_revision_owner(store: &Store) -> Result<(), StoreError> {
    let path = store.view_dir.join(REVISION_OWNER);
    // Retry an earlier durability failure before allowing any row write. ~keep
    OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|file| file.sync_all())
        .map_err(|source| StoreError::Io { path, source })?;
    sync_revision_directory(&store.view_dir)?;
    if let Some(parent) = store.view_dir.parent() {
        crate::store_layout::sync_directory(parent).map_err(|source| StoreError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }
    Ok(())
}

pub(crate) fn mark_revision_in_progress(view_dir: &Path) -> Result<(), StoreError> {
    let path = view_dir.join(REVISION_IN_PROGRESS);
    match OpenOptions::new().create_new(true).write(true).open(&path) {
        Ok(file) => file.sync_all().map_err(|source| StoreError::Io { path, source })?,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(source) => return Err(StoreError::Io { path, source }),
    }
    sync_revision_directory(view_dir)
}

/// A public flush can write a revision only after the scan or qualified open checked its owner.
pub(crate) fn fence_revision_flush(store: &mut Store) -> Result<(), StoreError> {
    if !store.view.starts_with("rev-") {
        return Ok(());
    }
    if !store.revision_writer {
        return Err(StoreError::RevisionViewRequiresRevision {
            view: store.view.clone(),
        });
    }
    // A failed publish may already have unlinked the marker. Reestablish the durable fence
    // before every qualified flush, even when the in-memory snapshot is already unavailable. ~keep
    mark_revision_in_progress(&store.view_dir)?;
    store.revision_snapshot = None;
    Ok(())
}

/// A snapshot is available only outside a publish. Readers compare this value across their map read.
pub(crate) fn revision_snapshot(view_dir: &Path) -> Result<Option<RevisionSnapshot>, StoreError> {
    let path = view_dir.join(REVISION_IN_PROGRESS);
    match std::fs::symlink_metadata(&path) {
        Ok(_) => Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Some(RevisionSnapshot {
            map: ViewStamp::of(view_dir),
            publications: publication_count(view_dir)?,
        })),
        Err(source) => Err(StoreError::Io { path, source }),
    }
}

fn publication_count(view_dir: &Path) -> Result<u64, StoreError> {
    let path = view_dir.join(REVISION_PUBLICATIONS);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(metadata.len()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        Ok(_) => Err(StoreError::Io {
            path,
            source: std::io::Error::new(ErrorKind::InvalidData, "invalid revision publication record"),
        }),
        Err(source) => Err(StoreError::Io { path, source }),
    }
}

fn publish_revision(view_dir: &Path) -> Result<RevisionSnapshot, StoreError> {
    let path = view_dir.join(REVISION_PUBLICATIONS);
    let publications = publication_count(view_dir)?
        .checked_add(1)
        .ok_or_else(|| StoreError::Io {
            path: path.clone(),
            source: std::io::Error::other("revision publication sequence exhausted"),
        })?;
    // The writer lock serializes appends. Keep the progress marker until the new sequence and
    // its directory entry are durable, so a crash cannot certify an intermediate map. ~keep
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| file.write_all(&[0]).and_then(|()| file.sync_all()))
        .map_err(|source| StoreError::Io { path, source })?;
    sync_revision_directory(view_dir)?;
    let path = view_dir.join(REVISION_IN_PROGRESS);
    std::fs::remove_file(&path).map_err(|source| StoreError::Io { path, source })?;
    sync_revision_directory(view_dir)?;
    Ok(RevisionSnapshot {
        map: ViewStamp::of(view_dir),
        publications,
    })
}

fn sync_revision_directory(view_dir: &Path) -> Result<(), StoreError> {
    crate::store_layout::sync_directory(view_dir).map_err(|source| StoreError::Io {
        path: view_dir.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_republished_identical_file_map_changes_its_revision_certificate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(crate::store::INDEX_FILE), b"fixed map bytes").unwrap();
        mark_revision_in_progress(dir.path()).unwrap();
        let first = publish_revision(dir.path()).unwrap();
        assert!(
            revision_snapshot(dir.path())
                .unwrap()
                .is_some_and(|stamp| stamp == first)
        );

        mark_revision_in_progress(dir.path()).unwrap();
        assert!(revision_snapshot(dir.path()).unwrap().is_none());
        let second = publish_revision(dir.path()).unwrap();
        assert_eq!(first.map, second.map);
        assert_eq!(second.publications, first.publications + 1);
        assert!(
            revision_snapshot(dir.path())
                .unwrap()
                .is_some_and(|stamp| stamp == second)
        );
    }
}
