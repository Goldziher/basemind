//! The bytes of a view whose index does not describe the working tree: a revision view indexes a
//! commit's blobs, and a workspace over a [`SourceTree`](crate::source_tree::SourceTree) indexes the
//! tree's bytes. The tools that lay an indexed fact over file content read it from there, never from
//! the working tree, which holds whatever is checked out now.

use std::sync::Arc;

use crate::engine::call_control::CallControl;
use crate::engine::error::EngineError;
use crate::engine::workspace::Workspace;
use crate::index::view::IndexView;
use crate::path::RelPath;
use crate::source_tree::{SourceError, SourceTree};
use crate::store::Store;

/// The exact publication a query started against, for a check before returning evidence.
pub(crate) struct RevisionRead {
    revision: String,
    snapshot: Option<crate::scanner_source::RevisionSnapshot>,
}

impl RevisionRead {
    pub(crate) fn capture(store: &Store, tool: &str) -> Result<Option<Self>, EngineError> {
        Ok(certified_revision(store, tool)?.map(|revision| Self {
            revision: revision.to_owned(),
            snapshot: store.revision_snapshot,
        }))
    }

    pub(crate) fn verify(&self, store: &Store, tool: &str) -> Result<(), EngineError> {
        if store.revision_snapshot != self.snapshot || certified_revision(store, tool)? != Some(self.revision.as_str())
        {
            return Err(revision_unavailable(store, tool));
        }
        Ok(())
    }
}

pub(crate) fn certified_revision<'a>(store: &'a Store, tool: &str) -> Result<Option<&'a str>, EngineError> {
    if !store.view().starts_with("rev-") {
        return Ok(None);
    }
    crate::scanner_source::certified_view_revision(store)?
        .map(Some)
        .ok_or_else(|| revision_unavailable(store, tool))
}

fn revision_unavailable(store: &Store, tool: &str) -> EngineError {
    EngineError::index_unavailable(format!(
        "`{tool}`: view `{}` has no verified completed revision for this reader; scan the revision and reopen it.",
        store.view()
    ))
}

/// Borrow an existing read handle or acquire the certified revision's brief read-only lease.
/// A hosted workspace keeps the daemon's index policy, even when the daemon has released its handle.
pub(crate) fn read_query_index(store: &Store, tool: &str) -> Result<Option<Arc<dyn IndexView>>, EngineError> {
    let revision = certified_revision(store, tool)?;
    let index = store.read_index_view();
    if index.is_some() || store.index_source.is_some() {
        return Ok(index);
    }
    let Some(revision) = revision else {
        return Ok(None);
    };
    if !store.data_root.same_home(&crate::data_root::DataRoot::current()) {
        return Err(revision_unavailable(store, tool));
    }
    let query = Store::open_for_query_with_identity(store.root(), store.view(), store.identity.clone())?;
    if store.revision_snapshot != query.revision_snapshot || certified_revision(&query, tool)? != Some(revision) {
        return Err(revision_unavailable(store, tool));
    }
    Ok(query.read_index_view())
}

/// Why a view's content could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RevReadError {
    /// The path is not in the revision's tree (added later, or renamed or deleted since).
    Absent,
    /// The blob is larger than `scan.max_file_bytes`; a scan indexes no such file.
    TooLarge,
    /// The object database failed to produce the blob.
    Unreadable(String),
    /// The call was cancelled before the tree read it.
    Cancelled,
}

/// A Git object whose tree stands behind a revision view's index.
pub(crate) struct RevSource {
    repo: Arc<crate::git::Repo>,
    sha: String,
    max_bytes: u64,
}

impl RevSource {
    /// The revision behind `ws`'s view, or `None` for the working and staged views.
    pub(crate) fn of(ws: &Workspace, tool: &str) -> Result<Option<Self>, EngineError> {
        let store = ws.store_read();
        let view = &store.view;
        if !view.starts_with("rev-") {
            return Ok(None);
        }
        let repo = ws.repo.clone().ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "`{tool}`: view `{view}` is a git revision but this workspace is not inside a git repository, so \
                 its files cannot be read."
            ))
        })?;
        let unavailable = || {
            EngineError::IndexUnavailable(format!(
                "`{tool}`: view `{view}` has no verified completed revision; scan the revision before reading it."
            ))
        };
        let sha = crate::scanner_source::certified_view_revision(&store)
            .map_err(EngineError::from)?
            .ok_or_else(unavailable)?;
        let tree = store
            .index
            .provenance
            .as_ref()
            .and_then(|stamp| stamp.revision.as_ref())
            .and_then(|revision| revision.tree.as_deref());
        let verified = match tree {
            Some(tree) => {
                repo.resolve_rev(sha).as_deref().ok() == Some(sha)
                    && repo.resolve_rev(&format!("{sha}^{{tree}}")).as_deref().ok() == Some(tree)
            }
            None => repo.resolve_rev(&format!("{sha}^{{commit}}")).as_deref().ok() == Some(sha),
        };
        if !verified {
            return Err(unavailable());
        }
        Ok(Some(Self::new(repo, sha.to_owned(), ws.config.scan.max_file_bytes)))
    }

    /// The revision object `sha` of `repo`, whose blobs are read up to `max_bytes` each.
    pub(crate) fn new(repo: Arc<crate::git::Repo>, sha: String, max_bytes: u64) -> Self {
        Self { repo, sha, max_bytes }
    }

    /// The abbreviated object ID, as the view is named.
    pub(crate) fn short(&self) -> &str {
        &self.sha[..7.min(self.sha.len())]
    }

    pub(crate) fn revision(&self) -> &str {
        &self.sha
    }

    /// The content of `path` at the revision, refused past `scan.max_file_bytes`. The blob's size is
    /// read from its object header first, so an oversized blob is never inflated.
    pub(crate) fn read(&self, path: &RelPath) -> Result<Vec<u8>, RevReadError> {
        let rel = path.as_str().ok_or(RevReadError::Absent)?;
        if path.is_external() {
            return Err(RevReadError::Absent);
        }
        let unreadable = |error: crate::git::GitError| RevReadError::Unreadable(error.to_string());
        let sizes = self.repo.rev_blob_sizes(&self.sha, [rel]).map_err(unreadable)?;
        match sizes.first() {
            None => return Err(RevReadError::Absent),
            Some(&size) if size > self.max_bytes => return Err(RevReadError::TooLarge),
            Some(_) => {}
        }
        self.repo
            .read_blob_at_rev(&self.sha, rel)
            .map_err(unreadable)?
            .ok_or(RevReadError::Absent)
    }

    /// [`read`](Self::read) with its refusal phrased as the next call to make.
    pub(crate) fn load(&self, tool: &str, path: &RelPath) -> Result<Vec<u8>, EngineError> {
        self.read(path).map_err(|reason| {
            let short = self.short();
            let shown = crate::quote::excerpt(&path.to_string());
            let message = match reason {
                RevReadError::Absent => format!(
                    "`{tool}`: `{shown}` is not in revision {short}: it was added after it, or renamed or deleted \
                     before it. Locate the file as it is named there with `find_files {{\"query\":\"…\"}}` in \
                     this view."
                ),
                RevReadError::TooLarge => format!(
                    "`{tool}`: `{shown}` at revision {short} is larger than {} bytes (`scan.max_file_bytes`) and is \
                     not read whole.",
                    self.max_bytes
                ),
                RevReadError::Unreadable(error) => {
                    format!("`{tool}`: `{shown}` at revision {short} could not be read from git: {error}")
                }
                RevReadError::Cancelled => format!("`{tool}`: the call was cancelled before `{shown}` was read"),
            };
            EngineError::invalid_argument(message)
        })
    }
}

/// Where an indexed view's file content comes from when the working tree does not hold it: a
/// revision's git objects, or a [`SourceTree`] the workspace was opened over.
pub(crate) enum ContentSource {
    /// A `rev-<sha>` view's commit.
    Rev(RevSource),
    /// The tree the workspace was built over (a staged index, a commit, memory).
    Tree { tree: Arc<dyn SourceTree>, max_bytes: u64 },
}

impl ContentSource {
    /// The content source behind `ws`, or `None` when the working tree holds the indexed bytes.
    pub(crate) fn of(ws: &Workspace, tool: &str) -> Result<Option<Self>, EngineError> {
        if let Some(rev) = RevSource::of(ws, tool)? {
            return Ok(Some(Self::Rev(rev)));
        }
        let max_bytes = ws.config.scan.max_file_bytes;
        if let Some(tree) = ws.source_tree() {
            return Ok(Some(Self::Tree {
                tree: tree.clone(),
                max_bytes,
            }));
        }
        // The staged view indexes the git index's blobs, which the working tree may have moved past.
        if ws.store_read().view == crate::store::VIEW_STAGED
            && let Some(repo) = &ws.repo
        {
            return Ok(Some(Self::Tree {
                tree: Arc::new(crate::source_tree::StagedTree::new(repo.clone())),
                max_bytes,
            }));
        }
        Ok(None)
    }

    /// The content of `path`, refused past `scan.max_file_bytes`.
    pub(crate) fn read(&self, path: &RelPath) -> Result<Vec<u8>, RevReadError> {
        match self {
            Self::Rev(rev) => rev.read(path),
            Self::Tree { tree, max_bytes } => match tree.read(path, *max_bytes, &CallControl::new()) {
                Ok(Some(bytes)) => Ok(bytes),
                Ok(None) => Err(RevReadError::Absent),
                Err(SourceError::TooLarge { .. }) => Err(RevReadError::TooLarge),
                Err(SourceError::Cancelled) => Err(RevReadError::Cancelled),
                Err(SourceError::Other(error)) => Err(RevReadError::Unreadable(error)),
            },
        }
    }

    /// [`read`](Self::read) with its refusal phrased as the next call to make.
    pub(crate) fn load(&self, tool: &str, path: &RelPath) -> Result<Vec<u8>, EngineError> {
        match self {
            Self::Rev(rev) => rev.load(tool, path),
            Self::Tree { max_bytes, .. } => self.read(path).map_err(|reason| {
                let shown = crate::quote::excerpt(&path.to_string());
                let message = match reason {
                    RevReadError::Absent => format!(
                        "`{tool}`: `{shown}` is not in the source tree this workspace indexes. Locate the file as \
                         it is named there with `find_files {{\"query\":\"…\"}}` in this view."
                    ),
                    RevReadError::TooLarge => format!(
                        "`{tool}`: `{shown}` in the source tree is larger than {max_bytes} bytes \
                         (`scan.max_file_bytes`) and is not read whole."
                    ),
                    RevReadError::Unreadable(error) => {
                        format!("`{tool}`: `{shown}` could not be read from the source tree: {error}")
                    }
                    RevReadError::Cancelled => {
                        format!("`{tool}`: the call was cancelled before `{shown}` was read")
                    }
                };
                EngineError::invalid_argument(message)
            }),
        }
    }

    /// `Ok` when the view's `store` indexes `path`, else the refusal naming the revision or tree.
    pub(crate) fn require_indexed(
        &self,
        store: &crate::store::Store,
        tool: &str,
        path: &RelPath,
    ) -> Result<(), EngineError> {
        if store.lookup(path).is_some() || store.lookup_doc(path).is_some() {
            return Ok(());
        }
        let shown = crate::quote::excerpt(&path.to_string());
        let message = match self {
            Self::Rev(rev) => format!(
                "`{tool}`: `{shown}` is not indexed in revision {}. Locate the file as it is named there with \
                 `find_files {{\"query\":\"…\"}}` in this view.",
                rev.short()
            ),
            Self::Tree { .. } => format!(
                "`{tool}`: `{shown}` is not indexed in this workspace's source tree. Locate the file as it is \
                 named there with `find_files {{\"query\":\"…\"}}` in this view."
            ),
        };
        Err(EngineError::invalid_argument(message))
    }
}

#[cfg(test)]
#[path = "rev_source_tests.rs"]
pub(crate) mod tests;
