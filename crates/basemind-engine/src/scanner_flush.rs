//! Post-drive flush helpers for [`crate::scanner`]: push buffered document and code-chunk batches
//! into LanceDB, purge removed files' rows, maintain the tables and refresh the BM25 stats. Each has
//! a no-op twin when its feature is compiled out.

use std::path::Path;

use crate::config::Config;
use crate::scanner_drive::{PendingCodeBatchOpt, PendingDocBatchOpt};
use crate::scanner_filter::Filters;
use crate::scanner_lanes::{LANE_CODE_BATCHES, LANE_DOC_BATCHES, run_optional_lane};
use crate::store::Store;

/// Compact fragments and prune old table versions of the LanceDB store once this scan's writes are
/// done (#76). No-op when the scan never opened the store or wrote nothing.
pub(crate) fn maintain_lance_if_open(store: &Store, filters: &Filters) {
    #[cfg(any(feature = "documents", feature = "code-search"))]
    filters.retrieval.vectors.maintain(store);
    #[cfg(not(any(feature = "documents", feature = "code-search")))]
    let _ = (store, filters);
}

/// How many owed paths an incremental scan re-queues. A watcher batch that embeds one file must not
/// also re-read every blob a long outage left owing; a full pass takes them all.
pub(crate) const REQUEUE_PER_INCREMENTAL: usize = 64;

/// The re-queue budget of a full pass: every owed path. A document flush given it also sweeps
/// every dead row of the group's store; any other budget checks only the keys the pass dropped.
pub(crate) const REQUEUE_ALL: usize = usize::MAX;

/// Write the vector rows this scan owes and up to `requeue` of the ones an earlier scan left
/// owing, then rewrite the owed set beside the file map (see [`crate::store_pending`]).
///
/// The lanes are fault-contained and report nothing: what they could not write simply stays owed.
/// Only the write of the owed set can fail.
pub(crate) fn flush_vector_lanes(
    store: &mut Store,
    config: &Config,
    filters: &Filters,
    scope: &str,
    mut doc_batches: Vec<PendingDocBatchOpt>,
    mut code_batches: Vec<PendingCodeBatchOpt>,
    requeue: usize,
) -> Result<(), crate::store::StoreError> {
    owe_rows_that_may_be_lost(store, filters)?;
    // The vector stores are the first thing a workspace byte cap leaves out (ADR-0061): the paths
    // stay owed, so a pass with room again writes their rows.
    if let Some(cap) = &filters.cap
        && !cap.may_write_vectors(&store.basemind_dir)
    {
        tracing::warn!("workspace byte cap reached; this pass leaves its vector rows owed");
        return store.pending_vectors.persist(&store.view_dir);
    }
    let mut budget = requeue;
    if owes_beyond(store, &doc_batches, &code_batches) && vector_store_opens(store, config, filters) {
        requeue_pending_docs(store, config, filters, scope, &mut doc_batches, &mut budget);
        requeue_pending_code(store, config, filters, &mut code_batches, &mut budget);
    }
    // Re-queuing code rows spends the budget; a full pass stays full for the document lane, which
    // sweeps every dead row only then. ~keep
    let doc_budget = if requeue == REQUEUE_ALL { REQUEUE_ALL } else { budget };
    run_optional_lane(LANE_DOC_BATCHES, || {
        flush_doc_batches_if_any(store, config, filters, doc_batches, doc_budget);
    });
    run_optional_lane(LANE_CODE_BATCHES, || {
        flush_code_batches_if_any(store, config, filters, code_batches);
    });
    record_vector_store(store, filters);
    store.pending_vectors.persist(&store.view_dir)
}

/// Put every indexed path back in the owed set when the rows the file map counts on may not be in
/// the vector store: the store this view's rows were written to is gone or was replaced (wiped
/// for another model or schema, deleted, its `meta.json` unreadable), the owed set itself could
/// not be read, or this is the pass that verifies blobs after the machine went down, when LanceDB
/// commits made shortly before may not have reached the disk although their debts were settled. The re-queue rebuilds the rows from
/// the cached blobs and settles every path that has none.
///
/// The set is written before the record of the lost store is dropped: between the two, a process
/// that dies leaves the loss to be found again, not a debt nobody knows of.
#[cfg(any(feature = "documents", feature = "code-search"))]
fn owe_rows_that_may_be_lost(store: &mut Store, filters: &Filters) -> Result<(), crate::store::StoreError> {
    // A view an earlier build last scanned records no store, so only the verifying pass can
    // tell that its rows were lost.
    let lost = crate::store_pending::recorded_store(&store.view_dir)
        .is_some_and(|recorded| !filters.retrieval.vectors.holds_store(store, &recorded));
    if !lost && !filters.vector_rows_unsure && !store.pending_vectors.unreadable() {
        return Ok(());
    }
    if lost {
        tracing::warn!(
            view = %store.view,
            "the vector store this view's rows were written to is gone; rewriting them from the cached blobs"
        );
        // A handle kept from an earlier scan is on the store that went.
        filters.retrieval.vectors.close(store);
    }
    #[cfg(feature = "documents")]
    for rel in store.index.doc_files.keys() {
        store.pending_vectors.owe_doc(&rel.to_str_lossy());
    }
    #[cfg(feature = "code-search")]
    for rel in store.index.files.keys() {
        store.pending_vectors.owe_code(&rel.to_str_lossy());
    }
    store.pending_vectors.owed_everything();
    store.pending_vectors.persist(&store.view_dir)?;
    if lost {
        let _ = std::fs::remove_file(store.view_dir.join(crate::store_pending::STORE_ID_FILE));
    }
    Ok(())
}

#[cfg(not(any(feature = "documents", feature = "code-search")))]
fn owe_rows_that_may_be_lost(_store: &mut Store, _filters: &Filters) -> Result<(), crate::store::StoreError> {
    Ok(())
}

/// Record, beside the file map, which vector store this scan had open: the one its rows went to.
#[cfg(any(feature = "documents", feature = "code-search"))]
fn record_vector_store(store: &Store, filters: &Filters) {
    if let Some(id) = filters.retrieval.vectors.open_store_id(store) {
        crate::store_pending::record_store(&store.view_dir, &id);
    }
}

#[cfg(not(any(feature = "documents", feature = "code-search")))]
fn record_vector_store(_store: &Store, _filters: &Filters) {}

/// Whether an earlier scan left a path owing rows that this scan has no batch for.
fn owes_beyond(store: &Store, doc_batches: &[PendingDocBatchOpt], code_batches: &[PendingCodeBatchOpt]) -> bool {
    let pending = &store.pending_vectors;
    #[cfg(feature = "documents")]
    let docs = pending.docs().len() > doc_batches.len()
        || doc_batches
            .iter()
            .any(|batch| !pending.docs().contains(bstr::BStr::new(batch.rel_path.as_bytes())));
    #[cfg(not(feature = "documents"))]
    let docs = {
        let _ = doc_batches;
        false
    };
    #[cfg(feature = "code-search")]
    let code = pending.code().len() > code_batches.len()
        || code_batches
            .iter()
            .any(|batch| !pending.code().contains(bstr::BStr::new(batch.rel_path.as_bytes())));
    #[cfg(not(feature = "code-search"))]
    let code = {
        let _ = code_batches;
        false
    };
    !pending.is_empty() && (docs || code)
}

/// Open the vector store before any owed path is looked at: when it cannot be opened nothing can
/// be written, and re-reading a blob per owed path would be repeated by every scan until it can.
#[cfg(any(feature = "documents", feature = "code-search"))]
fn vector_store_opens(store: &mut Store, config: &Config, filters: &Filters) -> bool {
    let opened = filters.retrieval.vectors.open(store, config);
    if let Err(error) = &opened {
        tracing::warn!(%error, owed = store.pending_vectors.len(), "vector store unavailable; owed rows stay owed");
    }
    opened.is_ok()
}

#[cfg(not(any(feature = "documents", feature = "code-search")))]
fn vector_store_opens(_store: &mut Store, _config: &Config, _filters: &Filters) -> bool {
    false
}

/// Queue a batch for documents an earlier scan left owing rows and this scan did not process, at
/// most `budget` of them. See [`crate::scan_retrieval::DocumentSink::requeue`].
#[cfg(feature = "documents")]
fn requeue_pending_docs(
    store: &mut Store,
    config: &Config,
    filters: &Filters,
    scope: &str,
    batches: &mut Vec<PendingDocBatchOpt>,
    budget: &mut usize,
) {
    filters
        .retrieval
        .documents
        .requeue(store, config, filters, scope, batches, budget);
}

#[cfg(not(feature = "documents"))]
fn requeue_pending_docs(
    _store: &mut Store,
    _config: &Config,
    _filters: &Filters,
    _scope: &str,
    _batches: &mut Vec<PendingDocBatchOpt>,
    _budget: &mut usize,
) {
}

/// Queue a batch for code files an earlier scan left owing rows and this scan did not process, at
/// most `budget` of them. The rows are rebuilt from the cached chunk sidecar, so a path owes
/// nothing, and leaves the set, when no rows can come of it: it is no longer indexed, the embed
/// policy or the chunk cap now excludes it, or its sidecar is gone or carries no vectors of the
/// current preset. A sidecar that could not be read from disk stays owed. One that does not decode
/// (torn by a power loss) stays owed too, and its file is marked for extraction again
/// ([`Store::extract_again`]): it exists, so every later pass would skip the file as unchanged
/// and its rows would never be repaid.
#[cfg(feature = "code-search")]
fn requeue_pending_code(
    store: &mut Store,
    config: &Config,
    filters: &Filters,
    batches: &mut Vec<PendingCodeBatchOpt>,
    budget: &mut usize,
) {
    use crate::store::StoreError;

    if store.pending_vectors.code().is_empty() {
        return;
    }
    let cfg = &config.code_search;
    let queued: ahash::AHashSet<&str> = batches.iter().map(|batch| batch.rel_path.as_str()).collect();
    let mut requeued = Vec::new();
    let mut settled = Vec::new();
    let mut damaged = Vec::new();
    for rel in store.pending_vectors.code() {
        let rel_path = rel.to_str_lossy();
        if queued.contains(rel_path.as_ref()) {
            continue;
        }
        if *budget == 0 {
            break;
        }
        let wanted = cfg.enabled && cfg.embed && filters.code_embed_allowed(&rel_path);
        let Some(entry) = store.lookup(rel).filter(|_| wanted) else {
            settled.push(rel_path.into_owned());
            continue;
        };
        match store.peek_chunk_state(&entry.hash_hex) {
            Ok(Some(peek))
                if peek.embedding_dim > 0
                    && peek.embedding_model == filters.model_key
                    && peek.embeddings.len() == peek.chunks.len()
                    && !crate::scanner_code::over_chunk_cap(&rel_path, peek.chunks.len(), cfg) =>
            {
                *budget -= 1;
                requeued.push(crate::scanner_code::PendingCodeBatch {
                    rel_path: rel_path.into_owned(),
                    blob_hash: entry.hash_hex.clone(),
                    embedding_dim: peek.embedding_dim,
                    bm25: Vec::new(),
                });
            }
            Err(StoreError::Io { source, .. }) => {
                tracing::warn!(rel = %rel_path, error = %source, "chunk sidecar unreadable; its vector rows stay owed");
            }
            Err(error) => {
                tracing::warn!(rel = %rel_path, %error, "chunk sidecar damaged; the file is extracted again and its rows stay owed");
                damaged.push(rel_path.into_owned());
            }
            // No sidecar (or a torn prefix the blob store refuses): the file map still names a
            // chunk blob that is gone, so settling would leave the file without rows for good.
            Ok(None) => {
                tracing::warn!(rel = %rel_path, "chunk sidecar missing; the file is extracted again and its rows stay owed");
                damaged.push(rel_path.into_owned());
            }
            Ok(Some(_)) => settled.push(rel_path.into_owned()),
        }
    }
    drop(queued);
    store.pending_vectors.settle_code(&settled);
    batches.extend(requeued);
    extract_again(store, &damaged, Store::extract_again);
}

/// Mark each of `damaged` for extraction again through `mark`, and write the file map that says
/// so: the lanes run after the pass's own flush, and a mark left in memory would be lost with a
/// one-shot process. A failed write only logs; the debts stay, and the next pass marks again.
#[cfg(any(feature = "code-search", all(feature = "documents", feature = "intelligence")))]
pub(crate) fn extract_again(store: &mut Store, damaged: &[String], mark: fn(&mut Store, &str)) {
    if damaged.is_empty() {
        return;
    }
    for rel in damaged {
        mark(store, rel);
    }
    if let Err(error) = store.flush() {
        tracing::warn!(%error, "could not record files to extract again; the next pass retries");
    }
}

#[cfg(not(feature = "code-search"))]
fn requeue_pending_code(
    _store: &mut Store,
    _config: &Config,
    _filters: &Filters,
    _batches: &mut Vec<PendingCodeBatchOpt>,
    _budget: &mut usize,
) {
}

/// Bring the document store in line with the view: this scan's documents and any an earlier scan,
/// or a wiped store, left without rows. No-op without the `documents` feature.
#[cfg(feature = "documents")]
fn flush_doc_batches_if_any(
    store: &mut Store,
    config: &Config,
    filters: &Filters,
    batches: Vec<PendingDocBatchOpt>,
    budget: usize,
) {
    let _ = filters
        .retrieval
        .documents
        .flush(store, config, filters, batches, budget);
}

#[cfg(not(feature = "documents"))]
fn flush_doc_batches_if_any(
    _store: &mut Store,
    _config: &Config,
    _filters: &Filters,
    _batches: Vec<PendingDocBatchOpt>,
    _budget: usize,
) {
}

/// Purge `documents` LanceDB rows + `doc_files` entries for docs removed since the last scan. Called
/// after the batch flush so it reuses an already-open LanceStore. Only referenced under the in-core
/// document stack.
#[cfg(all(feature = "documents", feature = "intelligence"))]
pub(crate) fn flush_doc_removals_if_any(
    store: &mut Store,
    config: &Config,
    filters: &Filters,
    scope: &str,
    stale: &[String],
) {
    let _ = scope;
    filters.retrieval.documents.remove(store, config, filters, stale);
}

/// Push the buffered code-chunk batches into LanceDB. No-op without the `code-search` feature.
#[cfg(feature = "code-search")]
fn flush_code_batches_if_any(store: &mut Store, config: &Config, filters: &Filters, batches: Vec<PendingCodeBatchOpt>) {
    if batches.is_empty() {
        return;
    }
    let _ = filters.retrieval.vectors.write_code_rows(store, batches, config);
}

#[cfg(not(feature = "code-search"))]
fn flush_code_batches_if_any(
    _store: &mut Store,
    _config: &Config,
    _filters: &Filters,
    _batches: Vec<PendingCodeBatchOpt>,
) {
}

/// Purge `code_chunks` rows of the contents no view of the group holds any more, after files were
/// removed since the last scan. No-op without `code-search`. Called after the batch flush so it
/// reuses an already-open LanceStore.
#[cfg(feature = "code-search")]
pub(crate) fn flush_code_removals_if_any(store: &mut Store, config: &Config, filters: &Filters, stale: &[String]) {
    crate::scanner_code::delete_stale_code_chunks(store, config, &*filters.retrieval.vectors, stale);
}

#[cfg(not(feature = "code-search"))]
pub(crate) fn flush_code_removals_if_any(_store: &mut Store, _config: &Config, _filters: &Filters, _stale: &[String]) {}

/// Retire unreferenced postings and recompute BM25 stats after per-file commits, so the
/// keyword lane's `N` / `avgdl` reflect this scan. Single-threaded; no-op without `code-search` or
/// when chunking is disabled. No-op on a `None` (read-only) index.
#[cfg(feature = "code-search")]
pub(crate) fn finalize_bm25_stats_if_any(store: &Store, config: &Config, sweep: bool) {
    if !crate::scanner_code::should_chunk(config) {
        return;
    }
    let Some(db) = store.index_db.as_ref() else {
        return;
    };
    let result = if sweep { db.sweep_bm25_postings() } else { Ok(()) };
    if let Err(error) = result.and_then(|()| db.recompute_bm25_stats()) {
        tracing::warn!(?error, "finalize BM25 index failed; keyword search may be stale");
    }
}

#[cfg(not(feature = "code-search"))]
pub(crate) fn finalize_bm25_stats_if_any(_store: &Store, _config: &Config, _sweep: bool) {}

/// A full pass's BM25 tally, opened before the drive (see `index::bm25_pass`).
#[cfg(feature = "code-search")]
pub type Bm25PassOpt = Option<crate::index::bm25_pass::Bm25Pass>;
#[cfg(not(feature = "code-search"))]
pub type Bm25PassOpt = Option<()>;

/// Open the full pass's BM25 tally, so the pass can retire the postings it orphaned and update the
/// stats from what it changed instead of walking both keyspaces at the end. `None` (the lanes then
/// sweep and recompute as before) when chunking is off, the index is read-only, or the open failed.
#[cfg(feature = "code-search")]
pub(crate) fn begin_bm25_pass_if_any(store: &Store, config: &Config, full: bool) -> Bm25PassOpt {
    if !crate::scanner_code::should_chunk(config) {
        return None;
    }
    let db = store.index_db.as_ref()?;
    let kind = if full {
        crate::index::bm25_pass::PassKind::Full
    } else {
        crate::index::bm25_pass::PassKind::Incremental
    };
    db.begin_bm25_pass(kind)
        .inspect_err(|error| tracing::warn!(%error, "open BM25 pass failed; the pass ends with a full sweep"))
        .ok()
}

#[cfg(not(feature = "code-search"))]
pub(crate) fn begin_bm25_pass_if_any(_store: &Store, _config: &Config, _full: bool) -> Bm25PassOpt {
    None
}

/// End a pass's BM25 upkeep: from its tally when it has one, else the recompute (and, for a full
/// pass, the sweep) of [`finalize_bm25_stats_if_any`].
#[cfg(feature = "code-search")]
pub(crate) fn finish_bm25_pass(store: &Store, config: &Config, pass: Bm25PassOpt, full: bool) {
    let Some(pass) = pass else {
        finalize_bm25_stats_if_any(store, config, full);
        return;
    };
    match pass.finish() {
        #[cfg(test)]
        Ok(outcome) => LAST_BM25_OUTCOME.with(|last| last.set(Some(outcome))),
        #[cfg(not(test))]
        Ok(_) => {}
        Err(error) => tracing::warn!(?error, "finalize BM25 index failed; the next full pass sweeps"),
    }
}

#[cfg(all(test, feature = "code-search"))]
thread_local! {
    /// How the last pass finished on this thread, for a test to pin which path a scan took.
    pub(crate) static LAST_BM25_OUTCOME: std::cell::Cell<Option<crate::index::bm25_pass::PassOutcome>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(test, feature = "code-search"))]
#[path = "scanner_bm25_tests.rs"]
mod bm25_tests;

#[cfg(not(feature = "code-search"))]
pub(crate) fn finish_bm25_pass(store: &Store, config: &Config, _pass: Bm25PassOpt, full: bool) {
    finalize_bm25_stats_if_any(store, config, full);
}

/// Compute the LanceDB scope key for this scan. Git sources reuse the existing remote-URL
/// scope derivation; the working-tree path falls back to a workdir-rooted key when there's
/// no git remote (or no git repo at all).
pub(crate) fn derive_scope(root: &Path, source: &crate::scanner::ScanSource) -> String {
    match source {
        crate::scanner::ScanSource::Staged(repo) | crate::scanner::ScanSource::Rev { repo, .. } => {
            crate::git::scope_key(repo)
        }
        crate::scanner::ScanSource::WorkingTree => match crate::git::Repo::discover(root) {
            Ok(repo) => crate::git::scope_key(&repo),
            Err(_) => crate::git::path_scope_key(root),
        },
        crate::scanner::ScanSource::Custom(_) => crate::git::path_scope_key(root),
    }
}
