//! The bytes of a revision view: a view named `rev-<sha>` indexes the blobs of that commit, so the
//! tools that lay an indexed fact over file content read the content from the commit's git objects,
//! never from the working tree, which holds whatever is checked out now.

use std::sync::Arc;

use crate::engine::error::EngineError;
use crate::engine::workspace::Workspace;
use crate::path::RelPath;

/// Why a revision's blob could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RevReadError {
    /// The path is not in the revision's tree (added later, or renamed or deleted since).
    Absent,
    /// The blob is larger than `scan.max_file_bytes`; a scan indexes no such file.
    TooLarge,
    /// The object database failed to produce the blob.
    Unreadable(String),
}

/// A commit whose blobs stand behind a revision view's index.
pub(crate) struct RevSource {
    repo: Arc<crate::git::Repo>,
    sha: String,
    max_bytes: u64,
}

impl RevSource {
    /// The revision behind `ws`'s view, or `None` for the working and staged views, which read the
    /// working tree.
    pub(crate) fn of(ws: &Workspace, tool: &str) -> Result<Option<Self>, EngineError> {
        let view = ws.store_read().view.clone();
        let Some(short) = view.strip_prefix("rev-") else {
            return Ok(None);
        };
        let repo = ws.repo.clone().ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "`{tool}`: view `{view}` is a git revision but this workspace is not inside a git repository, so \
                 its files cannot be read."
            ))
        })?;
        let sha = repo.resolve_rev(short).map_err(|error| {
            EngineError::invalid_argument(format!(
                "`{tool}`: revision `{short}` of view `{view}` cannot be resolved ({error}); rescan the view \
                 with `basemind scan --view {view}` or use the working view."
            ))
        })?;
        Ok(Some(Self::new(repo, sha, ws.config.scan.max_file_bytes)))
    }

    /// The commit `sha` of `repo`, whose blobs are read up to `max_bytes` each.
    pub(crate) fn new(repo: Arc<crate::git::Repo>, sha: String, max_bytes: u64) -> Self {
        Self { repo, sha, max_bytes }
    }

    /// The abbreviated commit id, as the view is named.
    pub(crate) fn short(&self) -> &str {
        &self.sha[..7.min(self.sha.len())]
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
            let message = match reason {
                RevReadError::Absent => format!(
                    "`{tool}`: `{path}` is not in revision {short}: it was added after it, or renamed or deleted \
                     before it. Locate the file as it is named there with `find_files {{\"query\":\"…\"}}` in \
                     this view."
                ),
                RevReadError::TooLarge => format!(
                    "`{tool}`: `{path}` at revision {short} is larger than {} bytes (`scan.max_file_bytes`) and is \
                     not read whole.",
                    self.max_bytes
                ),
                RevReadError::Unreadable(error) => {
                    format!("`{tool}`: `{path}` at revision {short} could not be read from git: {error}")
                }
            };
            EngineError::invalid_argument(message)
        })
    }
}

impl RevSource {
    /// `Ok` when the revision view's `store` indexes `path`, else the refusal naming the revision.
    pub(crate) fn require_indexed(
        &self,
        store: &crate::store::Store,
        tool: &str,
        path: &RelPath,
    ) -> Result<(), EngineError> {
        if store.lookup(path).is_some() || store.lookup_doc(path).is_some() {
            return Ok(());
        }
        Err(EngineError::invalid_argument(format!(
            "`{tool}`: `{path}` is not indexed in revision {}. Locate the file as it is named there with \
             `find_files {{\"query\":\"…\"}}` in this view.",
            self.short()
        )))
    }
}

#[cfg(test)]
#[path = "rev_source_tests.rs"]
pub(crate) mod tests;
