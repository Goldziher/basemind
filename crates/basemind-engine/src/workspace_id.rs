//! The identity of a workspace and of its repository group, as the names the data home keeps them
//! under.
//!
//! By default both derive from a path: [`WorkspaceId::from_root`] is [`workspace_key`] and
//! [`GroupId::from_root`] is [`repo_group_key`], so every current caller names the same directories
//! as before. A host whose paths are not stable or unique (containers and CI runners that mount
//! different repositories at one path, an index built where the checkout lives elsewhere) passes its
//! own id instead, validated here so it is a safe directory name.

use std::fmt;
use std::path::Path;

use crate::engine::EngineError;
use crate::store_layout::{repo_group_key, workspace_key};

/// Longest caller-supplied id, in characters.
const MAX_ID_LEN: usize = 128;

/// The opaque, stable identity of one workspace: the name of its cache directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceId(String);

/// The opaque, stable identity of one repository group: the name of its group index and memory
/// directories. A caller-supplied id must be unique among the engines that share a data home, since
/// two that supply the same one share a group index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GroupId(String);

/// Check `id` against `[a-z0-9._-]{1,128}`, refusing `.` and `..` too, which that pattern allows
/// but which name the directory itself or its parent. Uppercase is refused so two ids that differ
/// only in case cannot name one directory on a case-insensitive file system. `what` names the id in the error, which never
/// repeats the rejected text.
fn validate(what: &str, id: &str) -> Result<(), EngineError> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-');
    if id.is_empty() || id.chars().count() > MAX_ID_LEN || !id.chars().all(allowed) || matches!(id, "." | "..") {
        return Err(EngineError::invalid_argument(format!(
            "{what} must be 1 to {MAX_ID_LEN} characters of lowercase letters, digits, `.`, `_` and `-`, and not `.` or `..`"
        )));
    }
    Ok(())
}

macro_rules! identity {
    ($name:ident, $what:literal, $derive:path) => {
        impl $name {
            #[doc = concat!("The default ", $what, " of the workspace at `root`, derived from its path.")]
            pub fn from_root(root: &Path) -> Self {
                Self($derive(root))
            }

            #[doc = concat!("A caller-supplied ", $what, ".")]
            ///
            /// # Errors
            ///
            /// `InvalidArgument` when `id` is not 1 to 128 characters of `[a-z0-9._-]`, or is `.`
            /// or `..`. Nothing is created.
            pub fn new(id: &str) -> Result<Self, EngineError> {
                validate($what, id)?;
                Ok(Self(id.to_string()))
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

#[cfg(test)]
#[path = "workspace_id_tests.rs"]
mod tests;
