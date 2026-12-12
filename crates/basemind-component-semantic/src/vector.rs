//! The vector-store operations, answered by the helper over the engine's own store code (ADR-0065).
//!
//! The dataset is not a cache: the Lance version, the table layout, the model and dimension a store
//! records and the wipe-on-mismatch an open performs are ADR-0025's promises to a user who upgrades,
//! and a helper that opened a dataset itself would be a second implementation of them. So an
//! operation here is a translation and nothing else: [`LanceBackend`] keeps the row mapping, the
//! delete predicates and the recorded version, and this module maps the wire onto it and back.
//! [`basemind_engine::lance::backend::LanceBackend::at`] is what makes that possible — it is the
//! engine's backend over the directory the wire names, rather than one derived from a repository
//! group the helper was never told.
//!
//! # Residency
//!
//! A dataset is opened once per directory and kept for the life of the process, which is what
//! ADR-0065 rule 1 asks for: the daemon spawns one `semantic` child, and a second writer for the
//! same dataset is what the rule forbids. For this slice the core still writes the datasets — the
//! helper answers reads, and writes over the same directory only in tests — so the residency rule is
//! held by construction rather than by a lock. No lock is added here that the engine does not
//! already take: an open serialises itself with `lance::lock_open`, and a second lock would refuse a
//! writer the engine's own rules allow.
//!
//! # What a row keeps
//!
//! The wire carries every column of the engine's row types, and the engine's backend-neutral
//! [`VectorRow`] is the shape its upsert takes. The columns that row does not have — a code chunk's
//! symbol, kind, language and span, a document chunk's kind, pages and section, a document's title,
//! keywords and package, a note's created stamp — are written exactly as the engine's own backend
//! path writes them, so a batch written through the helper and the same batch written through
//! [`LanceBackend`] leave the same rows. A caller that needs those columns stored must write through
//! the store's own row types (`lance::CodeRow`, `lance::docs::DocRows`, `lance::MemoryRow`), which
//! is the engine's scan path today and the next slice's problem.
//!
//! A search answers a pointer, as the engine's own
//! [`VectorHit`](basemind_engine::vector_backend::VectorHit) does: the row's key, its distance when
//! the store measured one, and a memory row's stamp. The parent, span, text and remaining columns
//! are the core's to hydrate from its own map, which is how `code_search`, `docs_search` and
//! `memory_search` read a Lance hit today.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use basemind_component_protocol::{
    VectorClear, VectorCleared, VectorDelete, VectorDeleteResult, VectorFilter, VectorHit, VectorLexed, VectorLexical,
    VectorMetadata, VectorPresent, VectorPresented, VectorRow as WireRow, VectorSearch, VectorSearchResult, VectorSpan,
    VectorStamp, VectorStamped, VectorStamps, VectorStats, VectorStatsResult, VectorStore, VectorStoreRef,
    VectorUpsert, VectorUpsertResult,
};
use basemind_engine::lance::VECTOR_STORE_VER;
use basemind_engine::lance::backend::{LanceBackend, LancePaths, RankedHit};
use basemind_engine::lance::stats::recorded_store;
use basemind_engine::vector_backend::{
    Collection, Filter, ModelId, RowBatch, RowKey, VectorBackend, VectorHit as EngineHit, VectorNamespace, VectorRow,
};

/// The datasets this helper has opened, by directory.
#[derive(Default)]
pub struct Stores {
    open: Mutex<HashMap<PathBuf, Arc<LanceBackend>>>,
}

/// Write a batch of rows, replacing the rows of the same keys.
///
/// # Errors
///
/// A body that is not what its header declares (refused before the dataset is touched), a store
/// that records another model or dimension, or a store that cannot be written.
pub fn upsert(stores: &Stores, batch: &VectorUpsert, body: &[u8]) -> Result<VectorUpsertResult, String> {
    // Decode first, through the protocol's own splitter: a short or long body is refused before an
    // open (which may create or wipe a dataset) is reached, so it is never a partial write.
    let vectors = batch
        .vectors(body)
        .map_err(|error| format!("the body of this upsert is refused: {error}"))?;
    let collection = collection(batch.store.store);
    let dataset = Dataset::open(stores, &batch.store, collection, false)?;
    let rows: Vec<VectorRow> = batch
        .rows
        .iter()
        .zip(vectors)
        .map(|(row, vector)| row_of(row, vector))
        .collect();
    let rows_written = u32::try_from(rows.len()).map_err(|_| {
        format!(
            "a batch of {} rows is more than an answer can count; split it",
            rows.len()
        )
    })?;
    dataset
        .backend
        .upsert(&dataset.namespace, collection, RowBatch(rows))
        .map_err(|error| dataset.error("writing to", error))?;
    Ok(VectorUpsertResult { rows: rows_written })
}

/// Rank a dataset's rows by their distance from one query vector.
///
/// # Errors
///
/// A body that is not what its header declares (refused before the dataset is touched), a dataset
/// that has not been written yet, a store that records another model or dimension, or a store that
/// cannot be read.
pub fn search(stores: &Stores, search: &VectorSearch, body: &[u8]) -> Result<VectorSearchResult, String> {
    let query = search
        .query(body)
        .map_err(|error| format!("the body of this search is refused: {error}"))?;
    let collection = collection(search.store.store);
    let dataset = Dataset::open(stores, &search.store, collection, true)?;
    let limit = usize::try_from(search.limit)
        .map_err(|_| format!("a limit of {} hits is more than this host can rank", search.limit))?;
    let filter = filter(&search.filter);
    let hits = dataset
        .backend
        .rank(&dataset.namespace, collection, &query, &filter, limit)
        .map_err(|error| dataset.error("ranking", error))?;
    Ok(VectorSearchResult {
        hits: hits.into_iter().map(hit).collect(),
    })
}

/// Rank a dataset's rows by their lexical (BM25) match to one text, best first.
///
/// This is [`LanceBackend::lexical`] over the wire, not a second implementation: the document store
/// answers its BM25 lane, and the code and memory stores answer an empty list — exactly the engine's
/// own behaviour, so a core that selects this helper ranks as it does in process. An absent dataset
/// also answers empty rather than refusing, because the engine's query path never creates a store.
/// The hits carry no distance: the store scores a document by its rank reciprocal (`1 / (rank + 1)`)
/// and the wire's order is that ranking, so the core turns the position back into the score.
///
/// # Errors
///
/// A store that records another model or dimension, or a store that cannot be read.
pub fn lexical(stores: &Stores, lexical: &VectorLexical) -> Result<VectorLexed, String> {
    let collection = collection(lexical.store.store);
    let dataset = Dataset::open(stores, &lexical.store, collection, false)?;
    let limit = usize::try_from(lexical.limit)
        .map_err(|_| format!("a limit of {} hits is more than this host can rank", lexical.limit))?;
    let hits = dataset
        .backend
        .lexical(
            &dataset.namespace,
            collection,
            &lexical.text,
            &filter(&lexical.filter),
            limit,
            lexical.fuzzy,
        )
        .map_err(|error| dataset.error("lexically ranking", error))?;
    Ok(VectorLexed {
        hits: hits.into_iter().map(lexical_hit).collect(),
    })
}

/// Remove the rows the keys and filter address, answering how many went.
///
/// A store that was never written has nothing to remove, so it answers 0 rather than refusing: a
/// delete is idempotent and a key with no row is not an error.
///
/// # Errors
///
/// A store that records another model or dimension, or a store that cannot be deleted from.
pub fn delete(stores: &Stores, delete: &VectorDelete) -> Result<VectorDeleteResult, String> {
    let collection = collection(delete.store.store);
    let dataset = Dataset::open(stores, &delete.store, collection, false)?;
    let keys: Vec<RowKey> = delete.keys.iter().cloned().map(RowKey).collect();
    let deleted = dataset
        .backend
        .delete_counted(&dataset.namespace, collection, &keys, &filter(&delete.filter))
        .map_err(|error| dataset.error("deleting from", error))?;
    Ok(VectorDeleteResult { deleted })
}

/// Report a dataset's recorded state without ranking or writing.
///
/// # Errors
///
/// A dataset that has not been written yet (an absent store is refused, never answered as zeros), a
/// store that records another model or dimension, or a store whose metadata cannot be read.
pub fn stats(stores: &Stores, stats: &VectorStats) -> Result<VectorStatsResult, String> {
    let collection = collection(stats.store.store);
    let dataset = Dataset::open(stores, &stats.store, collection, true)?;
    let state = dataset
        .backend
        .stats(&dataset.namespace, collection)
        .map_err(|error| dataset.error("reading the state of", error))?
        .ok_or_else(|| dataset.absent())?;
    Ok(VectorStatsResult {
        dim: state.dim,
        model: state.model,
        rows: state.rows,
        store_version: state.store_version,
    })
}

/// Which of a dataset's keys already have a row.
///
/// `present` is a set intersection: a key with no row is not an error, and a dataset that was
/// never written answers an empty list. Refusing an absent dataset here would leave a caller
/// unable to tell "not built yet" from "the helper is broken", and the documents scan asks this
/// precisely to decide what it still owes a vector for.
///
/// # Errors
///
/// A store that records another model or dimension, or one that cannot be read.
pub fn present(stores: &Stores, present: &VectorPresent) -> Result<VectorPresented, String> {
    let collection = collection(present.store.store);
    let dataset = Dataset::open(stores, &present.store, collection, false)?;
    let keys: Vec<RowKey> = present.keys.iter().cloned().map(RowKey).collect();
    let held = dataset
        .backend
        .present(&dataset.namespace, collection, &keys)
        .map_err(|error| dataset.error("reading what is present in", error))?;
    let held: HashSet<&str> = held.iter().map(|key| key.0.as_str()).collect();
    Ok(VectorPresented {
        present: request_order(&present.keys, |key| held.contains(key)),
    })
}

/// The write each of a dataset's rows was embedded from, omitting the keys with no row.
///
/// Only the memory store records a stamp, so the code and document stores answer an empty list —
/// the engine's own [`VectorBackend::stamps`] contract. A key with no row is absent rather than
/// stamped 0: zero is a write at the unix epoch, which is the wrong answer to "is this row behind
/// its note".
///
/// # Errors
///
/// A store that records another model or dimension, or one that cannot be read.
pub fn stamps(stores: &Stores, stamps: &VectorStamps) -> Result<VectorStamped, String> {
    let collection = collection(stamps.store.store);
    let dataset = Dataset::open(stores, &stamps.store, collection, false)?;
    let keys: Vec<RowKey> = stamps.keys.iter().cloned().map(RowKey).collect();
    let found = dataset
        .backend
        .stamps(&dataset.namespace, collection, &keys)
        .map_err(|error| dataset.error("reading the write stamps of", error))?;
    let mut out: Vec<VectorStamp> = Vec::with_capacity(found.len());
    for key in &keys {
        let Some(updated_at) = found.get(key) else {
            continue;
        };
        if out.iter().any(|stamp| stamp.id == key.0) {
            continue;
        }
        out.push(VectorStamp {
            id: key.0.clone(),
            updated_at: *updated_at,
        });
    }
    Ok(VectorStamped { stamps: out })
}

/// Remove every row of a dataset passing `filter`, answering how many the store reported.
///
/// The memory group purge, and only the memory collection: a code or document store refuses it,
/// exactly as the engine's own [`VectorBackend::clear`] does. The count is the store's own delete
/// result (`LanceBackend::clear_counted`), never the number of rows the helper meant to remove.
///
/// # Errors
///
/// A store that records another model or dimension, a filter that names a field the store cannot
/// express, a collection that cannot be cleared, or a store that cannot be deleted from.
pub fn clear(stores: &Stores, clear: &VectorClear) -> Result<VectorCleared, String> {
    let collection = collection(clear.store.store);
    let dataset = Dataset::open(stores, &clear.store, collection, false)?;
    let deleted = dataset
        .backend
        .clear_counted(&dataset.namespace, collection, &filter(&clear.filter))
        .map_err(|error| dataset.error("clearing", error))?;
    Ok(VectorCleared { deleted })
}

/// The keys of `requested` that `held` names, in request order, each key once.
///
/// The engine answers a set and the wire answers a list: request order is what a caller zips its
/// answer against, so the helper restores it rather than putting a hash order on the wire.
fn request_order(requested: &[String], held: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(requested.len());
    for key in requested {
        if held(key) && !out.iter().any(|seen| seen == key) {
            out.push(key.clone());
        }
    }
    out
}

/// One dataset an operation addresses: the engine's backend over its directory, and the namespace
/// the wire's model and dimension name.
struct Dataset {
    backend: Arc<LanceBackend>,
    collection: Collection,
    namespace: VectorNamespace,
    dir: PathBuf,
}

impl Dataset {
    /// The dataset `store` names, opening it the first time this helper is asked for it.
    ///
    /// `must_exist` is what a read refuses on: a dataset that was never written has nothing to rank
    /// and no state to report, and answering zeros would hide a configuration mistake behind an
    /// empty result. A write may create it, which is exactly what the engine's own write does.
    fn open(stores: &Stores, store: &VectorStoreRef, collection: Collection, must_exist: bool) -> Result<Self, String> {
        let dir = store_directory(store, must_exist)?;
        let backend = {
            let mut open = stores.open.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(open.entry(dir.clone()).or_insert_with(|| {
                Arc::new(LanceBackend::at(
                    LancePaths::one(dir.clone()),
                    store.model.clone(),
                    store.dim,
                ))
            }))
        };
        Ok(Self {
            backend,
            collection,
            namespace: VectorNamespace {
                // The wire names no group, and a helper derives no repository identity from a
                // directory. Only the memory store reads the partition, as the default scope of an
                // operation that names none, and the core always names the scope in the row's parent
                // and the filter; the directory is the one truthful identity available here.
                partition: store.dir.clone(),
                model: ModelId(store.model.clone()),
                dim: store.dim,
            },
            dir,
        })
    }

    /// The failure naming what could not be done to this dataset.
    fn error(&self, doing: &str, error: impl std::fmt::Display) -> String {
        format!(
            "{doing} the {:?} dataset at {}: {error}",
            self.collection,
            self.dir.display()
        )
    }

    /// The failure of a read of a dataset that has no store.
    fn absent(&self) -> String {
        format!(
            "no {:?} vector dataset has been written at {} yet; there is nothing to answer from",
            self.collection,
            self.dir.display()
        )
    }
}

/// The directory `store` names, after the checks that can be made without opening it.
///
/// The recorded [`meta.json`](recorded_store) is the dataset's own word on what it holds, so it is
/// read before anything opens: an open for another model or dimension would wipe a dataset this
/// helper was never asked to rebuild, and a newer format must be refused with the version named
/// rather than misread (ADR-0065 rule 2). An older one is refused by a read — the engine's open
/// refuses it too — and rebuilt by the next write, which is the engine's own rule for a store that
/// is a cache of its source.
///
/// A write therefore creates an absent dataset exactly as the engine's own write does, and stops
/// short of one place the engine's open would go: a dataset that exists under another model or
/// dimension is refused, naming both, rather than wiped. The engine may wipe there because its
/// caller derived the directory from the same model and dimension; a wire call names a directory
/// and a model separately, so a host mistake would destroy rows this operation was never asked to
/// rebuild.
fn store_directory(store: &VectorStoreRef, must_exist: bool) -> Result<PathBuf, String> {
    let dir = Path::new(&store.dir);
    if !dir.is_absolute() {
        return Err(format!(
            "`{}` is not an absolute path; the dataset is named by its directory on this machine",
            store.dir
        ));
    }
    let absent = || {
        format!(
            "no {:?} vector dataset has been written at {} yet; there is nothing to answer from",
            store.store, store.dir
        )
    };
    let Some(recorded) =
        recorded_store(dir).map_err(|error| format!("reading the dataset at {}: {error}", store.dir))?
    else {
        return if must_exist {
            Err(absent())
        } else {
            Ok(dir.to_path_buf())
        };
    };
    if recorded.store_version > VECTOR_STORE_VER {
        return Err(format!(
            "the dataset at {} records store version {}, and this helper reads {}: upgrade basemind's \
             semantic component",
            store.dir, recorded.store_version, VECTOR_STORE_VER
        ));
    }
    if must_exist && recorded.store_version < VECTOR_STORE_VER {
        return Err(format!(
            "the dataset at {} records store version {}, and this helper reads {}: the next write \
             rebuilds it (`basemind scan`)",
            store.dir, recorded.store_version, VECTOR_STORE_VER
        ));
    }
    if recorded.dim != store.dim {
        return Err(format!(
            "the dataset at {} holds {}-dimension vectors, and this call names {}: open the dataset \
             with the dimension it records",
            store.dir, recorded.dim, store.dim
        ));
    }
    if recorded.model != store.model {
        return Err(format!(
            "the dataset at {} was written with the model {:?}, and this call names {:?}: open the \
             dataset with the model it records",
            store.dir, recorded.model, store.model
        ));
    }
    Ok(dir.to_path_buf())
}

/// The collection a wire store names.
fn collection(store: VectorStore) -> Collection {
    match store {
        VectorStore::Code => Collection::Code,
        VectorStore::Memory => Collection::Memory,
        VectorStore::Documents => Collection::Documents,
    }
}

/// The engine filter a wire filter names.
///
/// `parents` becomes the set the store's pre-filter takes, and an empty one stays empty: it names
/// nothing, so the store ranks nothing rather than falling back to every row.
fn filter(wire: &VectorFilter) -> Filter {
    Filter {
        // The wire has no key set of its own: a caller that wants particular rows names them as
        // parents (document keys, content hashes) or deletes them by key.
        keys: None,
        parents: wire
            .parents
            .as_ref()
            .map(|parents| parents.iter().cloned().map(RowKey).collect()),
        scope: wire.scope.clone(),
        mime_type: wire.mime_type.clone(),
        mime_group: wire.mime_group.clone(),
        entity_category: wire.entity_category.clone(),
        visibility: wire.visibility.clone(),
        owner: wire.owner.clone(),
        tags: wire.tags.clone(),
    }
}

/// One wire row as the engine's backend takes it.
///
/// Every column [`VectorRow`] has is carried over; the rest of the wire's metadata is not a column
/// of that row and is written as the engine's own backend path writes it (see the module docs).
fn row_of(row: &WireRow, vector: Vec<f32>) -> VectorRow {
    VectorRow {
        key: RowKey(row.id.clone()),
        parent: row.parent.clone(),
        ordinal: row.metadata.ordinal.unwrap_or_default(),
        vector,
        text: row.text.clone(),
        updated_at: row.metadata.updated_at,
        mime_type: row.metadata.mime_type.clone(),
        mime_group: row.metadata.mime_group.clone(),
        entity_categories: row.metadata.entity_categories.clone(),
        visibility: row.metadata.visibility.clone(),
        owner: row.metadata.owner.clone(),
        tags: row.metadata.tags.clone(),
    }
}

/// One lexically ranked row as the wire answers it: a pointer and no distance, because the store's
/// score is the rank reciprocal the core reconstructs from the hits' order.
fn lexical_hit(hit: EngineHit) -> VectorHit {
    VectorHit {
        id: hit.key.0,
        parent: None,
        path: None,
        span: VectorSpan::default(),
        text: None,
        metadata: VectorMetadata {
            updated_at: hit.updated_at,
            ..VectorMetadata::default()
        },
        distance: None,
    }
}

/// One ranked row as the wire answers it: a pointer, with the store's own distance.
fn hit(ranked: RankedHit) -> VectorHit {
    VectorHit {
        id: ranked.key.0,
        // Resolved by the core from its own map: a chunk id is its file's, a document row key names
        // its document and a memory row key its scope, and the store's hit does not carry them.
        parent: None,
        path: None,
        span: VectorSpan::default(),
        text: None,
        metadata: VectorMetadata {
            updated_at: ranked.updated_at,
            ..VectorMetadata::default()
        },
        distance: ranked.distance,
    }
}
