//! Which already-indexed worktree could seed a new one: the key and the donor lookup.
//!
//! A linked worktree whose commit tree equals a tree another worktree of the group has indexed holds
//! the same files, so the walk, hash and file-map work of its first scan repeats the donor's. This
//! module decides whether such a donor exists:
//!
//! - The **key** is the git tree id of `HEAD` ([`crate::index_provenance::Revision::tree`]) of a
//!   work tree with no staged, modified or untracked file. A commit id would miss two commits that
//!   share a tree, and a dirty work tree is not described by its tree at all.
//! - A **donor** is the working-view file map of another workspace of the same repository group
//!   whose recorded provenance carries that tree, was written by a build with the same format,
//!   extract epoch and chunk digests, and is complete.
//!
//! Every other outcome falls back to the scan a worktree without a seed runs: a missing key, an
//! unreadable or mismatching map and a group without a donor are all [`SeedVerdict`]s, never errors.
//!
//! A donor's file map is never copied into the new view. The rows that describe a path (BM25
//! forward rows, import targets, resolved references) live under the view's own id in the group
//! index, so a copied map would call files unchanged that the view holds no rows for. Instead the
//! donor's entries are an evidence table for the scan (`crate::scanner_seed`): a file whose
//! checkout-index blob id equals the one a donor entry recorded has the donor entry's content hash,
//! and is indexed from the stored blobs without being read. See `docs/manual/worktree-seed.md`.

use std::path::Path;

use ahash::AHashMap;

use crate::config::Config;
use crate::index_provenance::{Builder, Revision};
use crate::path::RelPath;
use crate::store::{FileEntry, INDEX_FILE, Index, Store, VIEW_WORKING, VIEWS_DIR};

/// How many sibling workspaces one lookup decodes the file map of. A map is read whole, so the bound
/// keeps a group of hundreds of worktrees from turning a seed lookup into a scan of its own.
pub(crate) const MAX_DONORS_CONSIDERED: usize = 16;

/// Why a work tree has no key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyMiss {
    /// Not a git checkout, or `HEAD` names no commit.
    NoRevision,
    /// The revision has no tree id.
    NoTree,
    /// A staged, modified or untracked file: the tree does not describe the files on disk.
    Dirty,
}

/// What a lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedVerdict {
    /// The work tree has no key, so no donor can be named.
    NoKey(KeyMiss),
    /// No other workspace of the group holds a matching map; `considered` maps were decoded.
    NoDonor { considered: usize },
    /// The working view of `workspace` indexed this tree, with `files` entries.
    Donor { workspace: String, files: usize },
}

/// The git tree id keying `revision`, when it describes the files on disk.
pub fn key_of(revision: Option<&Revision>) -> Result<&str, KeyMiss> {
    let revision = revision.ok_or(KeyMiss::NoRevision)?;
    if revision.dirty {
        return Err(KeyMiss::Dirty);
    }
    revision.tree.as_deref().ok_or(KeyMiss::NoTree)
}

/// Whether `index` is a map a view built under `builder` could have produced for the tree `key`.
pub(crate) fn donor_matches(index: &Index, key: &str, builder: &Builder) -> bool {
    if index.files.is_empty() || index.rebuild_pending {
        return false;
    }
    let Some(provenance) = index.provenance.as_ref() else {
        return false;
    };
    let same_tree = provenance
        .revision
        .as_ref()
        .is_some_and(|revision| key_of(Some(revision)) == Ok(key));
    let same = &provenance.builder;
    same_tree
        && same.format == builder.format
        && same.extract_epoch == builder.extract_epoch
        && same.code_digest == builder.code_digest
        && same.doc_digest == builder.doc_digest
}

/// Look through the workspaces of `workspaces_dir` other than `own_workspace` that belong to
/// `group`, and report the first whose working view matches `key` and `builder`. A workspace whose
/// map cannot be read is passed over: it is cache, and the lookup must not fail a scan.
pub(crate) fn survey(
    workspaces_dir: &Path,
    own_workspace: &str,
    group: &str,
    key: &str,
    builder: &Builder,
) -> SeedVerdict {
    locate(workspaces_dir, own_workspace, group, key, builder).0
}

/// [`survey`], also returning the donor's decoded map when one was found.
pub(crate) fn locate(
    workspaces_dir: &Path,
    own_workspace: &str,
    group: &str,
    key: &str,
    builder: &Builder,
) -> (SeedVerdict, Option<Index>) {
    let mut considered = 0;
    let Ok(entries) = std::fs::read_dir(workspaces_dir) else {
        return (SeedVerdict::NoDonor { considered }, None);
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != own_workspace)
        .collect();
    names.sort_unstable();
    for name in names {
        let workspace_dir = workspaces_dir.join(&name);
        if crate::store_layout::group_of_workspace(&workspace_dir).as_deref() != Some(group) {
            continue;
        }
        let view_dir = workspace_dir.join(VIEWS_DIR).join(VIEW_WORKING);
        if !view_dir.join(INDEX_FILE).exists() {
            continue;
        }
        if considered == MAX_DONORS_CONSIDERED {
            break;
        }
        considered += 1;
        match crate::store::read_index(&view_dir) {
            Ok(Some(index)) if donor_matches(&index, key, builder) => {
                let verdict = SeedVerdict::Donor {
                    workspace: name,
                    files: index.files.len(),
                };
                return (verdict, Some(index));
            }
            Ok(_) => {}
            Err(error) => tracing::debug!(%error, workspace = %name, "worktree seed: donor map unreadable"),
        }
    }
    (SeedVerdict::NoDonor { considered }, None)
}

/// The verdict for the work tree of `store` at `root`, under `config`, and the donor's map when
/// there is one.
pub(crate) fn plan(store: &Store, root: &Path, config: &Config) -> (SeedVerdict, Option<Index>) {
    let revision = crate::index_provenance::revision_at(root);
    let key = match key_of(revision.as_ref()) {
        Ok(key) => key,
        Err(miss) => return (SeedVerdict::NoKey(miss), None),
    };
    let workspaces_dir = crate::data_root::DataRoot::current().workspaces_dir();
    locate(
        &workspaces_dir,
        store.identity.workspace.as_str(),
        store.identity.group.as_str(),
        key,
        &Builder::current(config),
    )
}

/// The donor entries a first scan of a view that holds no entry yet may use as evidence, when
/// `[scan] seed_worktree_map` is on, and a log line of what the lookup found. `None` for every other
/// scan and for every verdict but a donor.
pub(crate) fn donor_files(store: &Store, root: &Path, config: &Config) -> Option<AHashMap<RelPath, FileEntry>> {
    if !config.scan.seed_worktree_map || !store.index.files.is_empty() || store.view != VIEW_WORKING {
        return None;
    }
    let started = std::time::Instant::now();
    let (verdict, donor) = plan(store, root, config);
    tracing::info!(
        ?verdict,
        lookup_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "worktree seed plan"
    );
    donor.map(|index| index.files)
}

#[cfg(test)]
#[path = "store_seed_tests.rs"]
mod tests;
