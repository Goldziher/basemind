//! The scan's side of the document retrieval store (ADR-0029 rules 2 and 11, ADR-0037 rule 3):
//! bring the repository group's store in line with the view's document map.
//!
//! Each document of the map has a `doc_key`, computed from the content hash and extraction digest
//! its entry records. The scan asks the store which keys are absent, reads blobs only for those,
//! and writes their rows; a document another worktree already wrote is not written again. Rows of
//! keys no view of the group names are deleted ([`Store::group_live_doc_keys`]); while that set is
//! unknown nothing is. A wiped or deleted store is rebuilt by the next scan from the cached blobs,
//! with no embedding.

use ahash::{AHashMap, AHashSet};

use crate::config::Config;
use crate::extract::doc::{DocBlobs, FileMapDoc};
use crate::lance::docs::{DocStore, doc_key, group_store_dir_of, mime_group};
use crate::lance::docs_schema::{DocChunkRow, DocRows, SECTION_SEPARATOR};
#[cfg(feature = "code-search")]
use crate::scan_retrieval::{DocumentSink, Embedder, EmbedderSpec, PendingDocBatch};
#[cfg(feature = "code-search")]
use crate::scanner::{EmbedMode, FileResult, FileStatus};
use crate::scanner_filter::Filters;
#[cfg(feature = "code-search")]
use crate::scanner_docs_lane::DocumentLane;
use crate::store::Store;
#[cfg(feature = "code-search")]
use crate::vector_backend::{
    Collection, RowBatch, RowKey, VectorBackend, VectorNamespace, VectorRow, sweep_dead,
};
#[cfg(feature = "code-search")]
use std::path::Path;
#[cfg(feature = "code-search")]
use std::sync::Arc;

/// Documents per store write; a write holds their rows in memory.
const WRITE_DOCS: usize = crate::lance::BATCH_MAX_DOCS;
/// Chunk rows per store write.
const WRITE_ROWS: usize = crate::lance::BATCH_MAX_ROWS;

/// The group's retrieval store for the configured preset. With `create` false, `None` when no store
/// was ever written for it: removing rows must not create one.
///
/// Every open (all of them are a scan's) also removes the view's own stores an earlier build kept
/// under `views/<view>/retrieval/`, whether or not the view still holds documents: the group store
/// replaces them, and is filled from the cached blobs without embedding again.
pub(crate) fn open_doc_store(store: &Store, config: &Config, create: bool) -> Result<Option<DocStore>, String> {
    let legacy = store.view_dir.join(crate::store_layout::RETRIEVAL_DIR);
    if legacy.is_dir()
        && let Err(error) = std::fs::remove_dir_all(&legacy)
    {
        tracing::debug!(%error, dir = %legacy.display(), "removing the view's old document store failed");
    }
    let preset = &config.documents.embedding_preset;
    let dim = super::preset_dim(preset).map_err(|error| error.to_string())?;
    let dir = group_store_dir_of(&store.identity.group, preset, dim);
    let opened = if create {
        DocStore::shared(&dir, dim, preset).map(Some)
    } else {
        DocStore::shared_existing(&dir, dim, preset)
    };
    let opened = opened.map_err(|error| format!("{error:#}"))?;
    if opened.is_some() {
        prune_idle_model_stores(&dir, std::time::SystemTime::now());
    }
    Ok(opened)
}

/// Whether the group's retrieval store for the configured preset is on disk. Unknown (an unknown
/// preset) counts as present: the open reports it.
fn doc_store_exists(store: &Store, config: &Config) -> bool {
    let preset = &config.documents.embedding_preset;
    super::preset_dim(preset).map_or(true, |dim| {
        DocStore::exists(&group_store_dir_of(&store.identity.group, preset, dim))
    })
}

/// How long a group retrieval store of another embedding model may go unused by any scan before a
/// scan of the group removes it. A worktree that still uses that model rebuilds its store from the
/// cached blobs, with no embedding, on its next scan.
const IDLE_MODEL_STORE: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 60 * 60);

/// File in a retrieval store directory whose mtime is the last time a scan opened the store.
const LAST_USED_FILE: &str = ".last-used";

/// Stamp `dir`, the store this scan opened, as used, and remove each sibling store (another model
/// or dimension of the same group) no scan has opened for [`IDLE_MODEL_STORE`]. Without this a
/// store of every preset a group ever tried stays until the whole group is reaped. A store from
/// before the stamp is judged by its directory's mtime.
///
/// A scan holds the group lock, so no other writer has a sibling open. Best effort: a store that
/// cannot be stamped or removed is left for the next scan.
fn prune_idle_model_stores(dir: &std::path::Path, now: std::time::SystemTime) {
    let stamp = dir.join(LAST_USED_FILE);
    let touched = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&stamp)
        .and_then(|file| file.set_modified(now));
    if let Err(error) = touched {
        tracing::debug!(%error, path = %stamp.display(), "could not stamp the retrieval store as used");
    }
    let Some(parent) = dir.parent() else {
        return;
    };
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let sibling = entry.path();
        if sibling == dir || !sibling.is_dir() {
            continue;
        }
        let last_used = std::fs::metadata(sibling.join(LAST_USED_FILE))
            .or_else(|_| std::fs::metadata(&sibling))
            .and_then(|meta| meta.modified());
        let idle = last_used.is_ok_and(|at| now.duration_since(at).is_ok_and(|idle| idle >= IDLE_MODEL_STORE));
        if !idle {
            continue;
        }
        match std::fs::remove_dir_all(&sibling) {
            Ok(()) => tracing::info!(store = %sibling.display(), "removed a retrieval store no scan has used lately"),
            Err(error) => {
                tracing::debug!(%error, store = %sibling.display(), "could not remove an idle retrieval store")
            }
        }
    }
}

/// One live document: the blob its rows are built from, its paths, and whether any of them wants
/// vectors.
struct LiveDoc {
    blob: String,
    /// The extraction digest of the entries naming this key: the settings the rows must be built
    /// under.
    digest: String,
    paths: Vec<String>,
    want_vectors: bool,
    /// The entry says the blob holds vectors of the preset its scan asked for.
    embedded: bool,
}

fn live_docs(store: &Store, config: &Config, filters: &Filters) -> AHashMap<String, LiveDoc> {
    let cfg = &config.documents;
    let mut live: AHashMap<String, LiveDoc> = AHashMap::new();
    for (path, entry) in &store.index.doc_files {
        let path = path.to_str_lossy().into_owned();
        let want = cfg.embed && filters.doc_embed_allowed(&path);
        let doc = live
            .entry(doc_key(&entry.hash_hex, &entry.config_digest))
            .or_insert_with(|| LiveDoc {
                blob: entry.hash_hex.clone(),
                digest: entry.config_digest.clone(),
                paths: Vec::new(),
                want_vectors: false,
                embedded: false,
            });
        doc.want_vectors |= want;
        doc.embedded |= entry.embedded && entry.embedding_preset == cfg.embedding_preset;
        doc.paths.push(path);
    }
    live
}

/// The rows of one document, split into `scanner_docs_rows.rs` to keep this module within the line
/// cap.
#[path = "scanner_docs_rows.rs"]
mod rows;
pub(crate) use rows::build_doc_rows;

/// Bring the store in line with the view's document map: write the rows of every live document
/// the store lacks (or holds without the vectors it now has), settle their paths in the owed set,
/// delete the rows no live document names, and bring the indexes up to date. Returns the number
/// of documents written. Failures are logged; what was not written stays owed.
///
/// Runs after the pass wrote its file map, which then names every key written here: a sibling's
/// sweep may delete a row whose key no file map on disk names ([`DocStore::write`]).
///
/// The documents at `scanned` (this scan's) are always written when absent; at most `budget` other
/// absent documents are, so an incremental or cancelled pass does not read every blob a wiped
/// store lacks. The rest are recorded as owed for a later pass.
///
/// A full pass ([`crate::scanner_flush::REQUEUE_ALL`]) sweeps every dead row; any other pass checks
/// only the keys it dropped ([`Store::dropped_doc_keys`]), and reads the other views' file maps
/// only when one of them is not in this view's own.
pub(crate) fn sync_document_rows(
    store: &mut Store,
    config: &Config,
    filters: &Filters,
    scanned: &AHashSet<String>,
    budget: usize,
) -> usize {
    let dropped = std::mem::take(&mut store.dropped_doc_keys);
    let full = budget == crate::scanner_flush::REQUEUE_ALL;
    // An incremental pass (a watcher batch) that extracted no document, dropped none and owes none
    // has nothing to bring in line: listing every key and running index upkeep per save would cost
    // more than the pass. A store that is gone while the view names documents is rebuilt.
    if !full
        && scanned.is_empty()
        && dropped.is_empty()
        && store.pending_vectors.docs().is_empty()
        && (store.index.doc_files.is_empty() || doc_store_exists(store, config))
    {
        return 0;
    }
    let live = live_docs(store, config, filters);
    let doc_store = match open_doc_store(store, config, !live.is_empty()) {
        Ok(Some(doc_store)) => doc_store,
        Ok(None) => return 0,
        Err(error) => {
            tracing::warn!(%error, "document store did not open; document rows stay owed");
            return 0;
        }
    };
    let keys: Vec<String> = live.keys().cloned().collect();
    let present = match doc_store.present(&keys) {
        Ok(present) => present,
        Err(error) => {
            tracing::warn!(?error, "listing the documents the store holds failed; rows stay owed");
            return 0;
        }
    };
    let absent: Vec<&String> = keys
        .iter()
        .filter(|key| match present.get(*key) {
            None => true,
            Some(&has_vectors) => !has_vectors && live[*key].want_vectors && live[*key].embedded,
        })
        .collect();
    let (mut todo, others): (Vec<&String>, Vec<&String>) = absent
        .into_iter()
        .partition(|key| live[*key].paths.iter().any(|path| scanned.contains(path)));
    let (within, beyond) = others.split_at(others.len().min(budget));
    todo.extend_from_slice(within);
    for key in beyond {
        for path in &live[*key].paths {
            store.pending_vectors.owe_doc(path);
        }
    }
    let preset = config.documents.embedding_preset.clone();
    let mut written = 0usize;
    // Paths whose rows are in the store and need no rewrite owe nothing; the rest settle once written.
    let queued: AHashSet<&String> = todo.iter().copied().chain(beyond.iter().copied()).collect();
    let mut settled: Vec<String> = keys
        .iter()
        .filter(|key| present.contains_key(*key) && !queued.contains(key))
        .flat_map(|key| live[key].paths.iter().cloned())
        .collect();
    drop(queued);
    let mut damaged: Vec<String> = Vec::new();
    let mut pending: Vec<DocRows> = Vec::new();
    let mut pending_paths: Vec<String> = Vec::new();
    let mut rows = 0usize;
    let mut flush = |pending: &mut Vec<DocRows>, pending_paths: &mut Vec<String>, rows: &mut usize| {
        if pending.is_empty() {
            return;
        }
        match doc_store.write(pending) {
            Ok(()) => {
                written += pending.len();
                settled.append(pending_paths);
            }
            Err(error) => {
                tracing::warn!(
                    docs = pending.len(),
                    ?error,
                    "writing document rows failed; they stay owed"
                );
                pending_paths.clear();
            }
        }
        pending.clear();
        *rows = 0;
    };
    for key in todo {
        let doc = &live[key];
        match store.read_doc_by_hex(&doc.blob) {
            // The blob is global and keyed by content alone: a workspace with other document
            // settings or another model rewrote it. Rows built from it would carry that
            // workspace's chunks, or lose their vectors for good, so the file is extracted again.
            Ok(Some(blob)) if displaced(&blob, doc, &preset) => {
                tracing::info!(
                    key,
                    "document blob rewritten under other settings; the file is extracted again"
                );
                damaged.extend(doc.paths.iter().cloned());
            }
            Ok(Some(blob)) => {
                let with_vectors = doc.want_vectors && super::doc_has_vectors_of(&blob, &preset);
                let mut built = build_doc_rows(blob, key.clone(), with_vectors);
                // The rows are keyed by content: a dependency's virtual path names its package. ~keep
                if let Some(dep) = doc.paths.iter().find_map(|path| crate::deps_docs::parse_virtual(path)) {
                    built.package = Some(dep.name.to_string());
                    built.package_version = Some(dep.version.to_string());
                }
                rows += built.chunks.len();
                pending.push(built);
                pending_paths.extend(doc.paths.iter().cloned());
                if pending.len() >= WRITE_DOCS || rows >= WRITE_ROWS {
                    flush(&mut pending, &mut pending_paths, &mut rows);
                }
            }
            // No blob for a live entry: the blob store refuses a torn prefix (an interrupted put)
            // and reports it as absent, and a collected one leaves the same hole. The entry is
            // dropped so the next pass extracts the file again instead of trusting a blob that is
            // not there.
            Ok(None) => {
                tracing::debug!(key, "no blob for a live document; the file is extracted again");
                damaged.extend(doc.paths.iter().cloned());
            }
            Err(crate::store::StoreError::Io { source, .. }) => {
                tracing::warn!(key, error = %source, "reading a document blob failed; its rows stay owed");
            }
            // A blob that does not decode (torn by a power loss) would be skipped as unchanged for
            // good: its entry is dropped so the next pass extracts the file again.
            Err(error) => {
                tracing::warn!(key, %error, "document blob damaged; the file is extracted again");
                damaged.extend(doc.paths.iter().cloned());
            }
        }
    }
    flush(&mut pending, &mut pending_paths, &mut rows);
    drop(flush);
    // An owed path the view no longer tracks has no rows to come.
    let tracked: AHashSet<&str> = live
        .values()
        .flat_map(|doc| doc.paths.iter().map(String::as_str))
        .collect();
    settled.extend(
        store
            .pending_vectors
            .docs()
            .iter()
            .map(|rel| rel.to_str_lossy().into_owned())
            .filter(|rel| !tracked.contains(rel.as_str())),
    );
    drop(tracked);
    store.pending_vectors.settle_docs(&settled);
    for path in &damaged {
        store.pending_vectors.owe_doc(path);
    }
    crate::scanner_flush::extract_again(store, &damaged, |store, rel| store.remove_doc(rel));
    let deleted = if full {
        drop(live);
        sweep_dead_rows(store, &doc_store)
    } else {
        let deleted = sweep_dropped_rows(store, &doc_store, dropped, |key| live.contains_key(key));
        drop(live);
        deleted
    };
    // Upkeep with nothing new to index is pure overhead; a full pass still runs it, so an index
    // missing from an earlier failed upkeep is built.
    if (full || written > 0 || deleted)
        && let Err(error) = doc_store.maintain_indexes()
    {
        tracing::warn!(?error, "document index upkeep failed; searches scan the unindexed rows");
    }
    written
}

/// Whether `blob` was rewritten by a scan of other settings than the entries of `doc` record: another
/// extraction digest, or vectors of another model where the entries say the blob holds this preset's
/// and a path wants them. A blob from before digests (empty) is this workspace's.
fn displaced(blob: &FileMapDoc, doc: &LiveDoc, preset: &str) -> bool {
    let other_settings = !blob.config_digest.is_empty() && blob.config_digest != doc.digest;
    let lost_vectors = doc.embedded && doc.want_vectors && !super::doc_has_vectors_of(blob, preset);
    other_settings || lost_vectors
}

/// Delete the rows of the group's store whose key no view of the group names. A key one view
/// dropped stays while another names it. When a view's document map cannot be read the liveness is
/// unknown and nothing is deleted; dead rows are filtered out at query time meanwhile. `true` when a
/// delete ran.
fn sweep_dead_rows(store: &Store, doc_store: &DocStore) -> bool {
    sweep_dead_rows_as_of(doc_store, || store.group_live_doc_keys())
}

/// [`sweep_dead_rows`] with the live keys read by `live`, under the store's sweep gate: a sibling
/// that names a document after `live` read its file map writes the rows after the delete.
fn sweep_dead_rows_as_of(
    doc_store: &DocStore,
    live: impl FnOnce() -> Result<AHashSet<String>, crate::store::LivenessUnknown>,
) -> bool {
    let _exclusive = doc_store.sweep_exclusive();
    let live_keys = match live() {
        Ok(keys) => keys,
        Err(error) => {
            tracing::warn!(%error, "the group's live documents are unknown; no document rows are deleted");
            return false;
        }
    };
    match doc_store.delete_dead(&live_keys) {
        Ok(dead) => dead > 0,
        Err(error) => {
            tracing::warn!(
                ?error,
                "deleting dead document rows failed; they are filtered out at query time"
            );
            false
        }
    }
}

/// Delete the rows of the keys `dropped` names that no view of the group names any more. The other
/// views' file maps are read only when this view's own map names none of them. A dead row of a key
/// not dropped here waits for the next full pass ([`sweep_dead_rows`]). `true` when a delete ran.
fn sweep_dropped_rows(
    store: &Store,
    doc_store: &DocStore,
    mut dropped: Vec<String>,
    own_names: impl Fn(&String) -> bool,
) -> bool {
    dropped.retain(|key| !own_names(key));
    if dropped.is_empty() {
        return false;
    }
    dropped.sort_unstable();
    dropped.dedup();
    let _exclusive = doc_store.sweep_exclusive();
    let live = match store.group_live_doc_keys() {
        Ok(keys) => keys,
        Err(error) => {
            tracing::warn!(%error, "the group's live documents are unknown; no document rows are deleted");
            return false;
        }
    };
    dropped.retain(|key| !live.contains(key));
    if dropped.is_empty() {
        return false;
    }
    match doc_store.delete_keys(&dropped) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                ?error,
                "deleting dropped document rows failed; they are filtered out at query time"
            );
            false
        }
    }
}

/// Delete the rows of the documents this pass dropped that no view of the group names any more.
/// No store is created for it.
pub(crate) fn remove_dead_document_rows(store: &mut Store, config: &Config) {
    let dropped = std::mem::take(&mut store.dropped_doc_keys);
    if dropped.is_empty() {
        return;
    }
    let own: AHashSet<String> = store
        .index
        .doc_files
        .values()
        .map(|entry| doc_key(&entry.hash_hex, &entry.config_digest))
        .collect();
    match open_doc_store(store, config, false) {
        Ok(Some(doc_store)) => {
            sweep_dropped_rows(store, &doc_store, dropped, |key| own.contains(key));
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "document store did not open; removed documents' rows stay"),
    }
}

/// Rewrite without vectors the rows of documents no path of which may be embedded any more. They
/// stay searchable by the lexical lane. A document another view of the group names keeps its
/// vectors: that view's policy may want them, and the rows are shared (ADR-0037 rule 3). `false`
/// when rows that carry vectors could not be rewritten, or the other views' documents are unknown.
pub(crate) fn strip_unwanted_vectors(store: &Store, config: &Config, filters: &Filters) -> bool {
    let live = live_docs(store, config, filters);
    let mut unwanted: Vec<String> = live
        .iter()
        .filter(|(_, doc)| !doc.want_vectors)
        .map(|(key, _)| key.clone())
        .collect();
    if unwanted.is_empty() {
        return true;
    }
    match store.sibling_doc_keys() {
        Ok(siblings) => unwanted.retain(|key| !siblings.contains(key)),
        Err(error) => {
            tracing::warn!(%error, "the group's other documents are unknown; excluded documents keep their vectors");
            return false;
        }
    }
    if unwanted.is_empty() {
        return true;
    }
    let doc_store = match open_doc_store(store, config, false) {
        Ok(Some(doc_store)) => doc_store,
        Ok(None) => return true,
        Err(error) => {
            tracing::warn!(%error, "document store did not open; excluded documents keep their vectors");
            return false;
        }
    };
    let present = match doc_store.present(&unwanted) {
        Ok(present) => present,
        Err(error) => {
            tracing::warn!(?error, "listing documents with vectors failed");
            return false;
        }
    };
    let mut rewrite = Vec::new();
    for key in unwanted.iter().filter(|key| present.get(*key) == Some(&true)) {
        if let Ok(Some(blob)) = store.read_doc_by_hex(&live[key].blob) {
            rewrite.push(build_doc_rows(blob, key.clone(), false));
        }
    }
    let mut applied = true;
    for part in rewrite.chunks(WRITE_DOCS) {
        if let Err(error) = doc_store.write(part) {
            tracing::warn!(?error, "rewriting rows without vectors failed");
            applied = false;
        }
    }
    applied
}

/// The document tier as a host [`VectorBackend`] sees it: the same extraction and persistence as
/// [`DocumentLane`], but extraction never asks the local model, the returned entry says the host
/// will vector the document, and the rows go to the host's backend under the query namespace.
#[cfg(feature = "code-search")]
pub(crate) struct BackendDocuments {
    inner: DocumentLane,
    backend: Arc<dyn VectorBackend>,
    /// The embedder and partition, shared with the retrieval so a builder call after the backend
    /// still reaches this lane.
    wiring: Arc<std::sync::Mutex<crate::scan_retrieval::HostWiring>>,
}

#[cfg(feature = "code-search")]
impl BackendDocuments {
    /// The document lane of `backend`, embedding through `embedder` under `partition` (or the
    /// repository group).
    #[cfg(test)]
    pub(crate) fn new(backend: Arc<dyn VectorBackend>, embedder: Arc<dyn Embedder>, partition: Option<String>) -> Self {
        Self::with_wiring(
            backend,
            Arc::new(std::sync::Mutex::new(crate::scan_retrieval::HostWiring {
                embedder,
                partition,
            })),
        )
    }

    /// The document lane of `backend`, sharing the retrieval's live wiring.
    pub(crate) fn with_wiring(
        backend: Arc<dyn VectorBackend>,
        wiring: Arc<std::sync::Mutex<crate::scan_retrieval::HostWiring>>,
    ) -> Self {
        Self {
            inner: DocumentLane,
            backend,
            wiring,
        }
    }

    /// The host embedder this lane writes and probes with.
    fn host_embedder(&self) -> Arc<dyn Embedder> {
        self.wiring
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .embedder
            .clone()
    }

    /// The namespace the host's document rows live in, resolved by the one rule the code lane and
    /// every query share.
    fn namespace(&self, store: &Store, config: &Config) -> Option<VectorNamespace> {
        let (embedder, partition) = {
            let wiring = self.wiring.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (Arc::clone(&wiring.embedder), wiring.partition.clone())
        };
        crate::scan_retrieval::backend_vectors::host_namespace(
            store,
            config,
            embedder.as_ref(),
            partition.as_deref(),
        )
        .ok()
    }

    /// Sweep `dead` through the backend, honouring `host_collected`; `false` when rows that exist
    /// could not be deleted (or the namespace is unknown).
    fn sweep(&self, store: &Store, config: &Config, dead: Vec<RowKey>) -> bool {
        if dead.is_empty() {
            return true;
        }
        let Some(ns) = self.namespace(store, config) else {
            return false;
        };
        match sweep_dead(self.backend.as_ref(), &ns, Collection::Documents, &dead) {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(?error, "document vector sweep failed; the host keeps its rows");
                false
            }
        }
    }

    /// Sweep the rows of the documents that left this view's doc map, except those the view still
    /// names and those another view of the group holds.
    fn sweep_dropped(
        &self,
        store: &Store,
        config: &Config,
        dropped: Vec<String>,
        own_names: impl Fn(&str) -> bool,
    ) {
        let mut keys: Vec<RowKey> = dropped
            .into_iter()
            .filter(|key| !own_names(key))
            .map(RowKey)
            .collect();
        if keys.is_empty() {
            return;
        }
        let live = match store.group_live_doc_keys() {
            Ok(live) => live,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the group's live documents are unknown; no document rows are deleted"
                );
                return;
            }
        };
        keys.retain(|key| !live.contains(&key.0));
        keys.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        keys.dedup();
        let _ = self.sweep(store, config, keys);
    }

    /// The rows of one document, embedded with the host embedder.
    fn rows_of(&self, config: &Config, key: &str, rows: DocRows) -> Option<RowBatch> {
        let spec = EmbedderSpec::from_config(config);
        let texts: Vec<&str> = rows.chunks.iter().map(|chunk| chunk.text.as_str()).collect();
        let embeddings = self.host_embedder().embed_batch(&spec, &texts).ok()?;
        if embeddings.len() != rows.chunks.len() {
            return None;
        }
        let mime_type = Some(rows.mime_type);
        let mime_group = Some(rows.mime_group);
        let rows: Vec<VectorRow> = rows
            .chunks
            .into_iter()
            .zip(embeddings)
            .map(|(chunk, vector)| VectorRow {
                key: crate::vector_backend::doc_row_key(key, chunk.chunk_ord),
                parent: Some(key.to_string()),
                ordinal: chunk.chunk_ord,
                vector,
                text: chunk.text,
                mime_type: mime_type.clone(),
                mime_group: mime_group.clone(),
                entity_categories: chunk.entity_cats,
                ..VectorRow::default()
            })
            .collect();
        Some(RowBatch(rows))
    }

    /// Whether `blob` was rewritten under other extraction settings than the entries of `doc`
    /// record. The host lane's blobs carry no local vectors by design, so only the digest is
    /// compared (the local lane's `displaced` also checks lost vectors, which would re-owe every
    /// host blob forever).
    fn displaced(blob: &FileMapDoc, doc: &LiveDoc) -> bool {
        !blob.config_digest.is_empty() && blob.config_digest != doc.digest
    }

    /// Record on the view's entries that `paths` now hold host vector rows. A document whose
    /// first pass could not embed (the host embedder's dimension failed) settles here instead of
    /// being re-extracted: the host lane embeds the blob's chunk text, then the entry says so.
    fn settle_embedding(&self, store: &mut Store, paths: &[String], config: &Config) {
        for path in paths {
            let Some(entry) = store.lookup_doc(path.as_str()).cloned() else {
                continue;
            };
            if entry.embedded && entry.embed_attempted && entry.embedding_preset == config.documents.embedding_preset {
                continue;
            }
            let mut settled = entry;
            settled.embedded = true;
            settled.embed_attempted = true;
            settled
                .embedding_preset
                .clone_from(&config.documents.embedding_preset);
            store.upsert_doc(path.as_str(), settled);
        }
    }
}

#[cfg(feature = "code-search")]
impl DocumentSink for BackendDocuments {
    fn warn_unavailable_settings(&self, cfg: &crate::config::DocumentsConfig) {
        self.inner.warn_unavailable_settings(cfg);
    }

    /// Extract the document without the local model, then say the host will vector it when it is
    /// eligible. The returned entry is what makes the unchanged fast path settle the next pass:
    /// without it a `Deferred` entry stays unembedded and every pass re-extracts the document.
    fn process(
        &self,
        root: &Path,
        rel: &str,
        filters: &Filters,
        store: &Store,
        config: &Config,
        scope: &str,
        _embed: EmbedMode,
    ) -> FileResult {
        let mut result = self
            .inner
            .process(root, rel, filters, store, config, scope, EmbedMode::Deferred);
        let host_vectors = config.documents.embed && filters.doc_embed_allowed(rel);
        if !host_vectors {
            return result;
        }
        let Some(batch) = result.doc_batch.as_mut() else {
            return result;
        };
        if batch.chunk_count == 0 || batch.over_chunk_cap {
            return result;
        }
        let spec = EmbedderSpec::from_config(config);
        let Ok(dim) = self.host_embedder().dim(&spec) else {
            // A host embedder that cannot name its dimension cannot vector this document. Mark the
            // attempt so the unchanged fast path does not re-extract it on every later pass.
            if let Some(entry) = result.doc_upsert.as_mut() {
                entry.embed_attempted = true;
            }
            return result;
        };
        if dim == 0 {
            if let Some(entry) = result.doc_upsert.as_mut() {
                entry.embed_attempted = true;
            }
            return result;
        }
        batch.emit_rows = true;
        batch.embedding_dim = dim;
        batch.embedded = true;
        batch.embed_attempted = true;
        if let FileStatus::DocIndexed { embedding_dim, .. } = &mut result.status {
            *embedding_dim = dim;
        }
        if let Some(entry) = result.doc_upsert.as_mut() {
            entry.embedded = true;
            entry.embed_attempted = true;
            entry.embedding_preset.clone_from(&config.documents.embedding_preset);
        }
        result
    }

    fn abandoned_extractions(&self) -> usize {
        self.inner.abandoned_extractions()
    }

    fn embedder_ready(&self, config: &Config) -> bool {
        // Probe the host embedder, not the local xberg model: the host lane embeds chunk text
        // itself at flush, so only this backend's model can say whether a document can pay its
        // vectors now.
        self.host_embedder()
            .dim(&EmbedderSpec::from_config(config))
            .is_ok_and(|dim| dim > 0)
    }

    fn requeue(
        &self,
        store: &mut Store,
        config: &Config,
        filters: &Filters,
        scope: &str,
        batches: &mut Vec<PendingDocBatch>,
        budget: &mut usize,
    ) {
        self.inner.requeue(store, config, filters, scope, batches, budget);
    }

    /// Bring the host backend in line with the view's document map, with the local lane's
    /// bookkeeping: write this scan's eligible documents and at most `budget` other absent ones,
    /// settle what needs no rewrite or has no rows to come, owe the rest, and re-owe a displaced
    /// or damaged blob so the next pass extracts it again.
    fn flush(
        &self,
        store: &mut Store,
        config: &Config,
        filters: &Filters,
        batches: Vec<PendingDocBatch>,
        budget: usize,
    ) -> usize {
        let scanned: AHashSet<String> = batches.into_iter().map(|batch| batch.rel_path).collect();
        let dropped = std::mem::take(&mut store.dropped_doc_keys);
        let full = budget == crate::scanner_flush::REQUEUE_ALL;
        if !full && scanned.is_empty() && dropped.is_empty() && store.pending_vectors.docs().is_empty() {
            return 0;
        }
        let Some(ns) = self.namespace(store, config) else {
            tracing::warn!("document rows: the host embedder's namespace is unknown; rows stay owed");
            return 0;
        };
        let live = live_docs(store, config, filters);
        // A document that left the doc tier has no rows to keep unless another view of the group
        // still names it; the local lane sweeps the same set. A host backend cannot be listed, so
        // a full pass sweeps only the keys it saw drop.
        self.sweep_dropped(store, config, dropped, |key| live.contains_key(key));
        let keys: Vec<String> = live.keys().cloned().collect();
        if ns.dim == 0 {
            // No host vectors: no document row can be written. Settle every tracked path and the
            // debts of paths the view no longer tracks, so nothing is retried forever.
            let mut settled: Vec<String> = live.values().flat_map(|doc| doc.paths.iter().cloned()).collect();
            let tracked: AHashSet<&str> = live
                .values()
                .flat_map(|doc| doc.paths.iter().map(String::as_str))
                .collect();
            settled.extend(
                store
                    .pending_vectors
                    .docs()
                    .iter()
                    .map(|rel| rel.to_str_lossy().into_owned())
                    .filter(|rel| !tracked.contains(rel.as_str())),
            );
            store.pending_vectors.settle_docs(&settled);
            return 0;
        }
        let wanted: Vec<RowKey> = keys.iter().cloned().map(RowKey).collect();
        let present = match self.backend.present(&ns, Collection::Documents, &wanted) {
            Ok(present) => present,
            Err(error) => {
                tracing::warn!(%error, "document rows: listing the host's keys failed; rows stay owed");
                return 0;
            }
        };
        let eligible: AHashSet<&String> = live
            .iter()
            .filter(|(_, doc)| doc.want_vectors)
            .map(|(key, _)| key)
            .collect();
        let absent: Vec<&String> = keys
            .iter()
            .filter(|key| eligible.contains(*key) && !present.contains(&RowKey((*key).clone())))
            .collect();
        let (mut todo, others): (Vec<&String>, Vec<&String>) = absent
            .into_iter()
            .partition(|key| live[*key].paths.iter().any(|path| scanned.contains(path)));
        let (within, beyond) = others.split_at(others.len().min(budget));
        todo.extend_from_slice(within);
        for key in beyond {
            for path in &live[*key].paths {
                store.pending_vectors.owe_doc(path);
            }
        }
        let queued: AHashSet<&String> = todo.iter().copied().chain(beyond.iter().copied()).collect();
        let mut settled: Vec<String> = Vec::new();
        for key in &keys {
            let doc = &live[key.as_str()];
            let held = present.contains(&RowKey(key.clone()));
            if !held && queued.contains(key) {
                continue;
            }
            // A document whose rows the host already holds settles its entries here: its first
            // pass may have failed to embed without leaving the entry a settled shape.
            if held && doc.want_vectors {
                self.settle_embedding(store, &doc.paths, config);
            }
            settled.extend(doc.paths.iter().cloned());
        }
        let mut damaged: Vec<String> = Vec::new();
        let mut written = 0usize;
        for key in todo {
            let doc = &live[key];
            match store.read_doc_by_hex(&doc.blob) {
                Ok(Some(blob)) if Self::displaced(&blob, doc) => {
                    tracing::info!(
                        key,
                        "document blob rewritten under other settings; the file is extracted again"
                    );
                    damaged.extend(doc.paths.iter().cloned());
                }
                Ok(Some(blob)) => {
                    if blob.chunks.len() > config.documents.max_chunks_per_document {
                        // Over the cap: the local lane writes vectorless rows; a host backend has
                        // no vectorless row, so the document is settled without rows.
                        settled.extend(doc.paths.iter().cloned());
                        continue;
                    }
                    let rows = build_doc_rows(blob, key.clone(), false);
                    if rows.chunks.is_empty() {
                        settled.extend(doc.paths.iter().cloned());
                        continue;
                    }
                    let Some(batch) = self.rows_of(config, key, rows) else {
                        // The host embedder failed: the paths stay owed for the next pass.
                        continue;
                    };
                    match self.backend.upsert(&ns, Collection::Documents, batch) {
                        Ok(()) => {
                            written += 1;
                            self.settle_embedding(store, &doc.paths, config);
                            settled.extend(doc.paths.iter().cloned());
                        }
                        Err(error) => tracing::warn!(key, %error, "the host backend did not store the document rows"),
                    }
                }
                // No blob for a live entry (a torn prefix the blob store refuses, or a collected
                // blob): the entry is dropped so the next pass extracts the file again.
                Ok(None) => {
                    tracing::debug!(key, "no blob for a live document; the file is extracted again");
                    damaged.extend(doc.paths.iter().cloned());
                }
                Err(crate::store::StoreError::Io { source, .. }) => {
                    tracing::warn!(key, error = %source, "reading a document blob failed; its rows stay owed");
                }
                // A blob that does not decode would be skipped as unchanged for good: its entry is
                // dropped so the next pass extracts the file again.
                Err(error) => {
                    tracing::warn!(key, %error, "document blob damaged; the file is extracted again");
                    damaged.extend(doc.paths.iter().cloned());
                }
            }
        }
        let tracked: AHashSet<&str> = live
            .values()
            .flat_map(|doc| doc.paths.iter().map(String::as_str))
            .collect();
        settled.extend(
            store
                .pending_vectors
                .docs()
                .iter()
                .map(|rel| rel.to_str_lossy().into_owned())
                .filter(|rel| !tracked.contains(rel.as_str())),
        );
        store.pending_vectors.settle_docs(&settled);
        for path in &damaged {
            store.pending_vectors.owe_doc(path);
        }
        crate::scanner_flush::extract_again(store, &damaged, |store, rel| store.remove_doc(rel));
        written
    }

    fn remove(&self, store: &mut Store, config: &Config, _filters: &Filters, stale: &[String]) {
        let keys: Vec<RowKey> = stale
            .iter()
            .filter_map(|path| {
                store
                    .lookup_doc(path)
                    .map(|entry| RowKey(doc_key(&entry.hash_hex, &entry.config_digest)))
            })
            .collect();
        // The local bookkeeping (the view's doc map and tombstones) is the same either way.
        super::delete_stale_documents(store, config, stale);
        let _ = self.sweep(store, config, keys);
    }

    fn purge_unembedded(&self, store: &mut Store, config: &Config, filters: &Filters, _scope: &str) -> bool {
        let live = live_docs(store, config, filters);
        let mut dead: Vec<RowKey> = live
            .iter()
            .filter(|(_, doc)| !doc.want_vectors)
            .map(|(key, _)| RowKey(key.clone()))
            .collect();
        if dead.is_empty() {
            return true;
        }
        // The rows are shared by the group (ADR-0037 rule 3): a document another view names keeps
        // them, exactly as the local `strip_unwanted_vectors` retains what `sibling_doc_keys` names.
        match store.sibling_doc_keys() {
            Ok(siblings) => dead.retain(|key| !siblings.contains(&key.0)),
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the group's other documents are unknown; excluded documents keep their vectors"
                );
                return false;
            }
        }
        self.sweep(store, config, dead)
    }
}

#[cfg(test)]
#[path = "scanner_docs_store_tests.rs"]
mod tests;
