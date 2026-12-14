//! Where the vector stores live: one directory per `(group, model, dimension)`.
//!
//! The layout is pure path arithmetic over the data root, with no store handle and no LanceDB type,
//! so a build without the in-core vector store can still name the directories a `semantic` component
//! is handed (ADR-0064, ADR-0065). A helper opens exactly the dataset the core would have opened, so
//! switching between them re-embeds nothing and an index written by either stays readable.

use std::path::{Path, PathBuf};

use crate::data_root::DataRoot;
use crate::store_layout::{GROUP_CODE_LANCE_DIR, GROUP_LANCE_DIR};
use crate::workspace_id::GroupId;

/// The three store directories of one repository group, for one model at one dimension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupStoreDirs {
    /// The code-chunk store: `cache/groups/<group>/code-lance/<model>-<dim>-<hash>`.
    pub code: PathBuf,
    /// The document store: `cache/groups/<group>/lance/<model>-<dim>-<hash>`.
    pub docs: PathBuf,
    /// The memory store: `cache/workspaces/<workspace>/memory.lance/<model>-<dim>-<hash>`.
    pub memory: PathBuf,
}

/// The directory of one store for `model` at `dim`, under `parent`. The name ends in a hash of the
/// model's own name, so two models whose readable slug collides never share, and wipe, one directory.
#[must_use]
pub fn store_dir(parent: &Path, model: &str, dim: u16) -> PathBuf {
    let model = crate::embed_presets::model_key(model);
    let slug: String = model
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let hash = crate::hashing::hex(&crate::hashing::hash_bytes(model.as_bytes()));
    parent.join(format!("{slug}-{dim}-{}", &hash[..8]))
}

/// [`GroupStoreDirs`] of `group` for `model` at `dim`: the same three directories
/// `LanceBackend::for_group` derives.
#[must_use]
pub fn group_store_dirs(group: &GroupId, model: &str, dim: u16) -> GroupStoreDirs {
    let root = DataRoot::current();
    let index = root.group_index_dir_of(group);
    GroupStoreDirs {
        code: store_dir(&index.join(GROUP_CODE_LANCE_DIR), model, dim),
        docs: store_dir(&index.join(GROUP_LANCE_DIR), model, dim),
        memory: store_dir(&root.memory_vectors_dir_of(group), model, dim),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_directory_names_the_model_and_its_dimension() {
        let dir = store_dir(Path::new("/stores"), "balanced", 768);
        let name = dir.file_name().and_then(|name| name.to_str()).expect("a name");
        assert!(name.starts_with("balanced-"), "{name}");
        assert!(name.contains("-768-"), "{name}");
        assert_eq!(dir.parent(), Some(Path::new("/stores")));
        assert_ne!(
            dir,
            store_dir(Path::new("/stores"), "balanced", 384),
            "a dimension never shares another's directory"
        );
        assert_ne!(
            store_dir(Path::new("/stores"), "fast", 768),
            store_dir(Path::new("/stores"), "quality", 768),
            "two models never share one directory"
        );
    }

    #[test]
    fn the_groups_three_stores_are_distinct_and_named_after_the_group() {
        let group = GroupId::from_root(Path::new("/repo"));
        let dirs = group_store_dirs(&group, "balanced", 768);
        assert_ne!(dirs.code, dirs.docs);
        assert_ne!(dirs.code, dirs.memory);
        assert_ne!(dirs.docs, dirs.memory);
        for dir in [&dirs.code, &dirs.docs] {
            assert!(
                dir.to_string_lossy().contains(group.as_str()),
                "{dir:?} does not name the group {}",
                group.as_str()
            );
        }
        // The memory store is named for the workspace, not the group: a note is found from every
        // worktree of the group, but the directory is the workspace's.
        assert!(dirs.memory.to_string_lossy().contains("memory"), "{:?}", dirs.memory);
    }
}
