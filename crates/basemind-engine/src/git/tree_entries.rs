//! Staging-index and revision inventories for a Git-backed source tree.

use std::collections::VecDeque;

use super::{GitError, Repo, resolve_tree};
use crate::call_control::CallControl;
use crate::path::RelPath;
use crate::source_tree::{SourceEntry, SourceError, check};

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

    // The breadth-first walk retains each object ID so wide trees take one pass. ~keep
    pub(crate) fn revision_tree_entries(
        &self,
        rev: &str,
        control: &CallControl,
    ) -> Result<Vec<SourceEntry>, SourceError> {
        check(control)?;
        let local = self.local();
        let root = resolve_tree(&local, rev)?;
        let mut pending = VecDeque::new();
        let mut entries = Vec::new();
        let mut current = (Vec::new(), root);
        loop {
            let (prefix, tree) = current;
            for entry in tree.iter() {
                check(control)?;
                let entry = entry.map_err(|error| tree_error(rev, error))?;
                let component: &[u8] = entry.filename().as_ref();
                if matches!(component, b"" | b"." | b"..")
                    || component.iter().any(|&byte| std::path::is_separator(char::from(byte)))
                {
                    return Err(tree_error(rev, "invalid tree entry path component").into());
                }
                let mode = entry.mode();
                if !(mode.is_tree() || mode.is_blob_or_symlink()) {
                    continue;
                }
                let mut path = prefix.clone();
                path.extend_from_slice(component);
                let id = entry.object_id();
                if mode.is_tree() {
                    path.push(b'/');
                    pending.push_back((path, id));
                } else if let Ok(path) = String::from_utf8(path) {
                    check(control)?;
                    #[cfg(test)]
                    tests::observe_lookup();
                    let header = local.find_header(id).map_err(|error| tree_error(rev, error))?;
                    entries.push(SourceEntry {
                        path: RelPath::from(path),
                        size: header.size(),
                    });
                    #[cfg(test)]
                    tests::observe_append(entries.last().expect("appended entry"));
                }
            }
            check(control)?;
            let Some((path, id)) = pending.pop_front() else {
                return Ok(entries);
            };
            current = (path, local.find_tree(id).map_err(|error| tree_error(rev, error))?);
        }
    }
}

fn tree_error(rev: &str, error: impl std::fmt::Display) -> GitError {
    GitError::Read {
        what: format!("tree {rev}"),
        msg: error.to_string(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::{cell::RefCell, sync::Arc};

    use super::*;
    use crate::scanner::ScanCancel;
    use crate::source_tree::{GitTreeSource, SourceTree};
    use crate::testing::git_fixture::{commit, empty_repo};

    struct InventoryTrace {
        cancel_after_append: Option<ScanCancel>,
        lookups: usize,
        appended: Vec<SourceEntry>,
    }

    thread_local! {
        static TRACE: RefCell<Option<InventoryTrace>> = const { RefCell::new(None) };
    }

    pub(super) fn observe_lookup() {
        TRACE.with_borrow_mut(|trace| {
            if let Some(trace) = trace {
                trace.lookups += 1;
            }
        });
    }

    pub(super) fn observe_append(entry: &SourceEntry) {
        TRACE.with_borrow_mut(|trace| {
            if let Some(trace) = trace {
                trace.appended.push(entry.clone());
                if let Some(cancel) = trace.cancel_after_append.take() {
                    cancel.cancel();
                }
            }
        });
    }

    pub(crate) fn cancel_after_first_header<T>(
        cancel: &ScanCancel,
        run: impl FnOnce() -> T,
    ) -> (T, usize, Vec<SourceEntry>) {
        TRACE.set(Some(InventoryTrace {
            cancel_after_append: Some(cancel.clone()),
            lookups: 0,
            appended: Vec::new(),
        }));
        let result = run();
        let trace = TRACE.take().expect("inventory trace");
        (result, trace.lookups, trace.appended)
    }

    #[test]
    fn a_revision_inventory_cancels_between_blob_header_reads() {
        let fixture = empty_repo();
        commit(
            fixture.path(),
            &[("a.txt", b"first\n"), ("b.txt", b"second\n")],
            "two blobs",
        );
        let repo = Arc::new(Repo::discover(fixture.path()).expect("repo"));
        let source = GitTreeSource::new(repo, "HEAD").expect("pinned tree");
        let complete = source.list(&CallControl::new()).expect("complete inventory");
        assert_eq!(
            complete,
            [
                SourceEntry {
                    path: RelPath::from("a.txt"),
                    size: 6
                },
                SourceEntry {
                    path: RelPath::from("b.txt"),
                    size: 7
                },
            ]
        );

        let cancel = ScanCancel::new();
        let control = CallControl::new().with_cancel(cancel.clone());
        let (result, lookups, appended) = cancel_after_first_header(&cancel, || source.list(&control));
        assert!(matches!(result, Err(SourceError::Cancelled)));
        assert!(cancel.is_cancelled(), "the first append must trip the token");
        assert_eq!(lookups, 1, "the second candidate's header must not be read");
        assert_eq!(appended, complete[..1]);
    }
}
