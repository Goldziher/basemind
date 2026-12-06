//! Staging-index listings a [`SourceTree`](crate::source_tree::SourceTree) reads, kept out of
//! `git/mod.rs` so that module stays under the size cap.

use super::{GitError, Repo};

impl Repo {
    /// Every blob recorded in the staging index, with the size its object header records, so a
    /// [`SourceTree`](crate::source_tree::SourceTree) over the index needs one index open.
    pub fn staged_tree_entries(&self) -> Result<Vec<(String, u64)>, GitError> {
        let local = self.local();
        let index = local.index().map_err(|e| GitError::Read {
            what: "git index".to_string(),
            msg: e.to_string(),
        })?;
        let mut out = Vec::with_capacity(index.entries().len());
        for entry in index.entries() {
            let path = entry.path(&index);
            let Ok(path) = std::str::from_utf8(path) else {
                continue;
            };
            let Ok(header) = local.find_header(entry.id) else {
                continue;
            };
            out.push((path.to_string(), header.size()));
        }
        Ok(out)
    }
}
