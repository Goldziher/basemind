//! The identity of a workspace and of its repository group, as the names the data home keeps them
//! under.
//!
//! By default both derive from a path: [`WorkspaceId::from_root`] is [`workspace_key`] and
//! [`GroupId::from_root`] is [`repo_group_key`], so every current caller names the same directories
//! as before. A host whose paths are not stable or unique (containers and CI runners that mount
//! different repositories at one path, an index built where the checkout lives elsewhere) passes its
//! own id instead, validated at construction so it is a safe directory name.

use std::fmt;
use std::path::Path;

use crate::store_layout::{repo_group_key, workspace_key};

/// Longest caller-supplied id, in characters.
pub(crate) const MAX_ID_LEN: usize = 128;

/// The opaque, stable identity of one workspace: the name of its cache directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceId(String);

/// The opaque, stable identity of one repository group: the name of its group index and memory
/// directories. A caller-supplied id must be unique among the engines that share a data home, since
/// two that supply the same one share a group index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GroupId(String);

macro_rules! identity {
    ($name:ident, $what:literal, $derive:path) => {
        impl $name {
            #[doc = concat!("The default ", $what, " of the workspace at `root`, derived from its path.")]
            pub fn from_root(root: &Path) -> Self {
                Self($derive(root))
            }

            /// The identity `id` names, which the caller has validated.
            pub(crate) fn from_validated(id: &str) -> Self {
                Self(id.to_string())
            }

            /// The id as the directory name it is kept under.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

identity!(WorkspaceId, "workspace id", workspace_key);
identity!(GroupId, "group id", repo_group_key);

/// The two identities a store opens under. Each defaults to the derivation from the root, so a
/// host that supplies neither names the directories it always has.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StoreIdentity {
    /// Names the workspace cache directory, its lock, `status.json` and the view claim.
    pub workspace: WorkspaceId,
    /// Names the group index and the memory directories.
    pub group: GroupId,
}

impl StoreIdentity {
    /// The identity of the workspace at `root`, each part the caller's when given and otherwise
    /// derived from the path.
    pub fn resolve(root: &Path, workspace: Option<WorkspaceId>, group: Option<GroupId>) -> Self {
        Self {
            workspace: workspace.unwrap_or_else(|| WorkspaceId::from_root(root)),
            group: group.unwrap_or_else(|| GroupId::from_root(root)),
        }
    }

    /// The identity derived from `root` alone.
    pub fn from_root(root: &Path) -> Self {
        Self::resolve(root, None, None)
    }
}

#[cfg(test)]
#[path = "workspace_id_tests.rs"]
mod tests;
