//! Which workspace a request names: its root and the identities it opens under.
//!
//! The engine already keeps a workspace by a `WorkspaceId` and its repository group by a
//! `GroupId` ([`crate::workspace_id`]); this is the value a front end carries between the wire and
//! the engine so a caller-supplied id reaches the directory it names. Without one, the identity is
//! the root-derived key every current caller already uses, unchanged.

use std::path::PathBuf;

#[cfg(all(feature = "comms", any(unix, windows)))]
use std::path::Path;

use crate::engine::EngineError;
use crate::workspace_id::{GroupId, StoreIdentity, WorkspaceId};

/// A workspace a request names: where its files are, and the identity its cache and group open
/// under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkspaceTarget {
    /// The workspace's root. The cache directory, its lock and its marker follow
    /// [`identity`](Self::identity), never this path.
    pub root: PathBuf,
    /// The names the store opens under: a caller-supplied id each, or the derivation from `root`.
    pub identity: StoreIdentity,
}

impl WorkspaceTarget {
    /// The target of `root` under ids the caller supplied; each defaults to the root-derived key,
    /// so neither given is the default identity every current caller uses.
    ///
    /// # Errors
    ///
    /// `InvalidArgument` when an id is not 1 to 128 characters of `[a-z0-9._-]`, or is `.` or `..`.
    pub(crate) fn with_ids(
        root: impl Into<PathBuf>,
        workspace_id: Option<&str>,
        group_id: Option<&str>,
    ) -> Result<Self, EngineError> {
        let root = root.into();
        let workspace = workspace_id.map(WorkspaceId::new).transpose()?;
        let group = group_id.map(GroupId::new).transpose()?;
        Ok(Self {
            identity: StoreIdentity::resolve(&root, workspace, group),
            root,
        })
    }

    /// The target's cache directory, named by its workspace id.
    pub(crate) fn cache_dir(&self) -> PathBuf {
        crate::data_root::DataRoot::current().workspace_cache_dir_of(&self.identity.workspace)
    }

    /// The target's repository-group index directory, named by its group id.
    pub(crate) fn group_dir(&self) -> PathBuf {
        crate::data_root::DataRoot::current().group_index_dir_of(&self.identity.group)
    }

    /// The target of `root` with no caller-supplied id.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    pub(crate) fn at(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            identity: StoreIdentity::from_root(&root),
            root,
        }
    }

    /// The target of an opened [`Workspace`](crate::engine::Workspace): the identity it opened
    /// under, so a scan forwarded from a hosted session reaches the same store.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    pub(crate) fn of(workspace: &crate::engine::Workspace) -> Self {
        Self {
            root: workspace.root.clone(),
            identity: workspace.identity.clone(),
        }
    }

    /// The pool key: the workspace id. Two targets at one root under different ids differ here.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    pub(crate) fn key(&self) -> &str {
        self.identity.workspace.as_str()
    }
}

#[cfg(all(feature = "comms", any(unix, windows)))]
impl From<&Path> for WorkspaceTarget {
    fn from(root: &Path) -> Self {
        Self::at(root)
    }
}

#[cfg(all(feature = "comms", any(unix, windows)))]
impl From<&PathBuf> for WorkspaceTarget {
    fn from(root: &PathBuf) -> Self {
        Self::at(root)
    }
}

#[cfg(all(feature = "comms", any(unix, windows)))]
impl From<PathBuf> for WorkspaceTarget {
    fn from(root: PathBuf) -> Self {
        Self::at(root)
    }
}

#[cfg(all(feature = "comms", any(unix, windows)))]
impl From<&WorkspaceTarget> for WorkspaceTarget {
    fn from(target: &WorkspaceTarget) -> Self {
        target.clone()
    }
}
