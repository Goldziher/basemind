use std::collections::HashSet;
use std::path::PathBuf;

/// The resume over a scanned workspace. A guide is indexed as a document only where the build
/// extracts documents in-core; without `intelligence` that takes the `documents` component.
#[cfg(feature = "intelligence")]
mod scanned {
    use std::path::Path;
    use std::sync::Arc;

    use crate::embed_progress;
    use crate::engine::workspace::{OpenOptions, Workspace};
    use crate::scanner::EmbedMode;
    use crate::store::{Store, VIEW_WORKING};

    const GUIDES: [&str; 3] = ["a.md", "b.md", "c.md"];

    /// A workspace over three indexed guides, each recorded as owing its vectors as a killed embedding
    /// pass leaves them. The config embeds nothing, so each batch settles its guides by their stat and
    /// no model is loaded.
    fn workspace_owing_vectors(root: &Path, git_cache: &Path) -> Workspace {
        crate::store::init_isolated_cache();
        // A workspace rescans only a root the root guard admits as a project.
        std::fs::write(root.join("basemind.toml"), "").expect("basemind.toml");
        for guide in GUIDES {
            std::fs::write(
                root.join(guide),
                format!("# {guide}\n\nHow the harbour is run, long enough to index as a document.\n"),
            )
            .expect("guide");
        }
        let mut config = crate::config::Config::with_defaults();
        config.documents.enabled = true;
        config.documents.embed = false;
        let ws = Workspace::new(
            Store::open(root, VIEW_WORKING).expect("open"),
            root.to_path_buf(),
            Arc::new(config),
            None,
            Arc::new(crate::git_cache::GitCache::open(git_cache, 1, false).expect("git cache")),
            None,
            OpenOptions {
                background: false,
                read_only: false,
                forwards_writes: false,
                lazy_cache: false,
                history_sync: None,
                memory_owner: |_| "owner".to_string(),
            },
        );
        ws.rescan(None, EmbedMode::Inline, false).expect("first pass");
        let mut store = ws.store_write().expect("a local store");
        for guide in GUIDES {
            let mut entry = store.lookup_doc(guide).expect("the guide is indexed").clone();
            entry.embedded = false;
            entry.embed_attempted = false;
            store.upsert_doc(guide, entry);
        }
        drop(store);
        ws
    }

    /// The resume embeds the owed documents batch by batch, releasing the store write lock between
    /// batches so a read is answered mid-pass. The config embeds nothing, so no batch settles a guide
    /// and the progress record stays at zero: it counts settled documents, not visited ones.
    #[test]
    fn a_resumed_embedding_pass_releases_the_store_between_batches() {
        let (tmp, git_cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = workspace_owing_vectors(tmp.path(), git_cache.path());
        let cache_dir = crate::store_layout::workspace_cache_dir(tmp.path());

        let mut seen = Vec::new();
        ws.embed_owed_documents(1, &mut |done| {
            let readable = ws.try_store_read().is_ok();
            let record = embed_progress::read(&cache_dir).map(|record| (record.done, record.total));
            seen.push((done, readable, record));
        })
        .expect("resume");

        assert_eq!(
            seen,
            vec![
                (0, true, Some((0, 3))),
                (0, true, Some((0, 3))),
                (0, true, Some((0, 3))),
            ]
        );
    }

    /// A daemon-hosted workspace supplies the scan of each batch (its writer is the daemon's pool):
    /// the owed documents reach it in batches of the requested size, none of them in one pass.
    #[test]
    fn owed_documents_reach_a_supplied_scan_in_bounded_batches() {
        let (tmp, git_cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = workspace_owing_vectors(tmp.path(), git_cache.path());

        let mut batch_sizes = Vec::new();
        ws.embed_owed_documents_through(2, &mut |_| {}, &mut |batch| {
            batch_sizes.push(batch.len());
            Ok(())
        })
        .expect("resume");

        assert_eq!(batch_sizes, vec![2, 1]);
    }

    /// The whole-tree pass that ends a resume settles the record: nothing is owed, so it is removed.
    #[test]
    fn a_completed_resume_removes_the_progress_record() {
        let (tmp, git_cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = workspace_owing_vectors(tmp.path(), git_cache.path());
        let cache_dir = crate::store_layout::workspace_cache_dir(tmp.path());
        embed_progress::record_owed(&cache_dir, 3);

        ws.resume_embedding().expect("resume");

        assert_eq!(embed_progress::read(&cache_dir), None);
    }
}

/// A document a batch deferred keeps its embedding debt, so it does not count as settled.
#[test]
fn settled_documents_excludes_those_still_owed() {
    let owed: Vec<PathBuf> = ["a.md", "b.md", "c.md"].iter().map(PathBuf::from).collect();
    let still_owed: HashSet<PathBuf> = [PathBuf::from("b.md")].into();

    assert_eq!(super::settled_documents(&owed, &still_owed), 2);
    assert_eq!(super::settled_documents(&owed, &HashSet::new()), 3);
    assert_eq!(super::settled_documents(&owed, &owed.iter().cloned().collect()), 0);
}

/// The log's remaining count never underflows when a pass embedded more than it first counted.
#[test]
fn remaining_documents_saturates_at_zero() {
    assert_eq!(super::remaining_documents(10, 4), 6);
    assert_eq!(super::remaining_documents(3, 3), 0);
    assert_eq!(super::remaining_documents(3, 5), 0);
}
