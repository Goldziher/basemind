//! The document retrieval store (ADR-0029): `doc_chunks` and `docs`, keyed by `doc_key`, in one
//! LanceDB directory per embedding model and dimension.
//!
//! The directory is the repository group's (ADR-0029 rule 2, ADR-0037 rule 3): every worktree of
//! a repository shares one store, [`group_store_dir`], since rows carry no path, scope or workspace.
//! A view reads only the keys its own document map names, and a row is deleted only when no view
//! of the group names its key.

use std::path::{Path, PathBuf};

use ahash::{AHashMap, AHashSet};
use anyhow::{Context, Result};
use futures::TryStreamExt;
use lancedb::DistanceType;
use lancedb::expr::{col, is_in, lit};
use lancedb::index::Index;
use lancedb::index::scalar::{FtsIndexBuilder, FullTextSearchQuery};
use lancedb::query::{ExecutableQuery, QueryBase, Select};
use lancedb::table::{OptimizeAction, OptimizeOptions, Table};

use super::docs_schema::{
    DOC_CHUNKS_TABLE, DOCS_TABLE, DocChunkHit, DocMeta, DocRows, HIT_COLUMNS, META_COLUMNS, chunks_batch,
    decode_chunk_hits, decode_doc_meta, decode_keys, doc_chunks_schema, docs_schema,
};
use super::{LanceStore, SweepGate, escape_sql_literal, store_dir, sweep_gate};
use crate::scan_retrieval::RetrievalError;

pub use crate::store::doc_key;

/// Keys per `doc_key IN (...)` statement of a write or a lookup.
const KEYS_PER_STATEMENT: usize = 2_000;

/// `(doc_key = 'a' AND chunk_ord IN (0, 2)) OR (doc_key = 'b' AND chunk_ord IN (1))`: the chunk
/// rows one batch replaces, leaving a document's other chunks in place.
fn chunk_pairs_predicate(docs: &[DocRows]) -> String {
    docs.iter()
        .filter(|doc| !doc.chunks.is_empty())
        .map(|doc| {
            let ords: Vec<String> = doc.chunks.iter().map(|chunk| chunk.chunk_ord.to_string()).collect();
            format!(
                "(doc_key = '{}' AND chunk_ord IN ({}))",
                escape_sql_literal(&doc.doc_key),
                ords.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Directory of a repository group's retrieval stores, under the group directory
/// (`cache/groups/<group>/lance/`).
pub const GROUP_STORE_DIR: &str = crate::store_layout::GROUP_LANCE_DIR;

/// The retrieval store of `root`'s repository group for `model` at `dim`:
/// `cache/groups/<group>/lance/<model>-<dim>-<hash>/`. Shared by every worktree of the group.
pub fn group_store_dir(root: &Path, model: &str, dim: u16) -> PathBuf {
    group_store_dir_of(&crate::workspace_id::GroupId::from_root(root), model, dim)
}

/// [`group_store_dir`] of the repository group `group`.
pub fn group_store_dir_of(group: &crate::workspace_id::GroupId, model: &str, dim: u16) -> PathBuf {
    store_dir(
        &crate::data_root::DataRoot::current()
            .group_index_dir_of(group)
            .join(GROUP_STORE_DIR),
        model,
        dim,
    )
}

/// The coarse kind of a MIME type, the `format` filter of `docs_search`, and the values it
/// returns. The mapping is the ungated [`crate::docs_mime`] one so a `slim` core's keyword lane
/// filters on the same families.
pub use crate::docs_mime::{MIME_GROUPS, mime_group};

/// A filter both lanes apply before they rank (ADR-0029 rule 5). `keys` is the allowed `doc_key`
/// set when it is small enough to send to the store; `None` leaves liveness to the caller.
#[derive(Debug, Clone, Default)]
pub struct DocPredicate {
    pub mime_type: Option<String>,
    pub mime_group: Option<String>,
    /// A lower-cased entity category a chunk must name.
    pub entity: Option<String>,
    pub keys: Option<Vec<String>>,
}

impl DocPredicate {
    /// The metadata half as SQL, or `None` when there is none.
    pub fn sql(&self) -> Option<String> {
        let mut clauses = Vec::new();
        if let Some(mime) = &self.mime_type {
            clauses.push(format!("mime_type = '{}'", escape_sql_literal(mime)));
        }
        if let Some(group) = &self.mime_group {
            clauses.push(format!("mime_group = '{}'", escape_sql_literal(group)));
        }
        if let Some(entity) = &self.entity {
            clauses.push(format!(
                "array_has_any(entity_cats, ['{}'])",
                escape_sql_literal(entity)
            ));
        }
        (!clauses.is_empty()).then(|| clauses.join(" AND "))
    }

    fn apply<Q: QueryBase>(&self, mut query: Q) -> Q {
        if let Some(sql) = self.sql() {
            query = query.only_if(sql);
        }
        if let Some(keys) = &self.keys {
            // An `InList` expression, not SQL text: a list of thousands of keys is not re-parsed,
            // and with the BTree on `doc_key` it is the cheaper form (benchmarks/retrieval/PROBES.md).
            let list = keys.iter().map(|key| lit(key.as_str())).collect();
            query = query.only_if_expr(is_in(col("doc_key"), list));
        }
        query
    }

    /// Whether the allowed key set is known to be empty, so no lane needs to run.
    pub fn selects_nothing(&self) -> bool {
        self.keys.as_ref().is_some_and(Vec::is_empty)
    }
}

/// The indexes of the two tables: `(table, name, column)`. Built once rows exist, kept current by
/// [`DocStore::maintain_indexes`].
const INDEXES: &[(&str, &str, &str)] = &[
    (DOC_CHUNKS_TABLE, "doc_key_idx", "doc_key"),
    (DOC_CHUNKS_TABLE, "mime_type_idx", "mime_type"),
    (DOC_CHUNKS_TABLE, "mime_group_idx", "mime_group"),
    (DOC_CHUNKS_TABLE, "entity_cats_idx", "entity_cats"),
    (DOC_CHUNKS_TABLE, "text_idx", "text"),
    (DOCS_TABLE, "docs_doc_key_idx", "doc_key"),
    (DOCS_TABLE, "keywords_idx", "keywords"),
];

fn index_for(column: &str) -> Index {
    match column {
        "doc_key" => Index::BTree(Default::default()),
        "mime_type" | "mime_group" => Index::Bitmap(Default::default()),
        "entity_cats" | "keywords" => Index::LabelList(Default::default()),
        // Lance's defaults are the analyzer ADR-0029 rule 4 names: simple tokenizer, lower case,
        // ASCII folding, English stemming, stop words removed, no positions.
        _ => Index::FTS(FtsIndexBuilder::default()),
    }
}

/// The retrieval store. Cheap to clone.
#[derive(Clone)]
pub struct DocStore {
    lance: LanceStore,
    gate: SweepGate,
    upkeep: super::upkeep::UpkeepThrottle,
    /// Opened by [`Self::open`], which creates missing tables: a writer may reuse the handle. One
    /// [`Self::shared_existing`] opened has only the tables it found.
    created: bool,
}

/// The process's open document stores, by directory.
fn handles() -> &'static std::sync::Mutex<AHashMap<PathBuf, DocStore>> {
    static HANDLES: std::sync::OnceLock<std::sync::Mutex<AHashMap<PathBuf, DocStore>>> = std::sync::OnceLock::new();
    HANDLES.get_or_init(Default::default)
}

/// The store's two tables at `dim`.
fn tables(dim: u16) -> [(&'static str, lancedb::arrow::arrow_schema::SchemaRef); 2] {
    [(DOC_CHUNKS_TABLE, doc_chunks_schema(dim)), (DOCS_TABLE, docs_schema())]
}

impl DocStore {
    /// Open (or create) the store at `dir` for vectors of `model` at `dim`. A store of another
    /// model, dimension or table version is wiped; one of a newer version is refused.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the store cannot be opened or is of a newer version.
    pub fn open(dir: &Path, dim: u16, model: &str) -> Result<Self, RetrievalError> {
        let lance =
            LanceStore::open_tables(dir, dim, model, &tables(dim)).map_err(|error| RetrievalError::store(&error))?;
        Ok(Self {
            lance,
            gate: sweep_gate(dir),
            upkeep: super::upkeep::UpkeepThrottle::default(),
            created: true,
        })
    }

    /// The process's handle on the store at `dir`, opening it on first use. A scan and a search in
    /// one process share it: a handle a search opened ([`Self::shared_existing`]) is adopted, never
    /// opened beside ([`LanceStore::adopt_tables`]). A handle whose directory was removed or rebuilt
    /// since is dropped and the store opened again.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the store cannot be opened.
    pub fn shared(dir: &Path, dim: u16, model: &str) -> Result<Self, RetrievalError> {
        let mut handles = handles().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(store) = handles.get(dir)
            && store.dim() == dim
            && store.lance.embedding_model() == crate::embeddings::model_key(model)
            && dir.join(super::META_FILE).exists()
        {
            if store.created {
                return Ok(store.clone());
            }
            if store
                .lance
                .adopt_tables(&tables(dim))
                .map_err(|error| RetrievalError::store(&error))?
            {
                let adopted = Self {
                    created: true,
                    ..store.clone()
                };
                handles.insert(dir.to_path_buf(), adopted.clone());
                return Ok(adopted);
            }
        }
        let store = Self::open(dir, dim, model)?;
        handles.insert(dir.to_path_buf(), store.clone());
        Ok(store)
    }

    /// Whether a store was ever written at `dir`.
    pub fn exists(dir: &Path) -> bool {
        dir.join(super::META_FILE).exists()
    }

    /// The process's handle on the store at `dir` when one exists; `None` when none was ever written
    /// there. Unlike [`Self::shared`] it never wipes or creates: a store of another model, dimension or
    /// version is refused and left as it is ([`LanceStore::open_existing`]). A search holds no group
    /// lock, so wiping here would destroy the tables a scan of another binary is writing.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] with the reason an existing store is refused.
    pub fn shared_existing(dir: &Path, dim: u16, model: &str) -> Result<Option<Self>, RetrievalError> {
        if !Self::exists(dir) {
            return Ok(None);
        }
        let mut handles = handles().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(store) = handles.get(dir)
            && store.dim() == dim
            && store.lance.embedding_model() == crate::embeddings::model_key(model)
        {
            return Ok(Some(store.clone()));
        }
        let store = Self {
            lance: LanceStore::open_existing(dir, dim, model)?,
            gate: sweep_gate(dir),
            upkeep: super::upkeep::UpkeepThrottle::default(),
            created: false,
        };
        handles.insert(dir.to_path_buf(), store.clone());
        Ok(Some(store))
    }

    pub fn dim(&self) -> u16 {
        self.lance.dim()
    }

    pub fn dir(&self) -> &Path {
        self.lance.dir()
    }

    /// The store's id (see [`super::store_id`]).
    pub fn id(&self) -> Option<String> {
        super::store_id(self.lance.dir())
    }

    fn block_on<T>(&self, work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        self.lance.inner.rt().block_on(work)
    }

    async fn table(&self, name: &str) -> Result<Table> {
        self.lance
            .inner
            .connection
            .open_table(name)
            .execute()
            .await
            .with_context(|| format!("open {name} table"))
    }

    /// Which of `keys` have a complete set of rows, and whether those rows carry vectors.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn present(&self, keys: &[String]) -> Result<AHashMap<String, bool>, RetrievalError> {
        let mut out = AHashMap::with_capacity(keys.len());
        if keys.is_empty() {
            return Ok(out);
        }
        self.block_on(async {
            let table = self.table(DOCS_TABLE).await?;
            for part in keys.chunks(KEYS_PER_STATEMENT) {
                let list = part.iter().map(|key| lit(key.as_str())).collect();
                let mut stream = table
                    .query()
                    .only_if_expr(is_in(col("doc_key"), list))
                    .select(Select::columns(&["doc_key", "title", "n_chunks", "embedded"]))
                    .execute()
                    .await
                    .context("look up present documents")?;
                let mut metas = Vec::new();
                while let Some(batch) = stream.try_next().await.context("read present documents")? {
                    decode_doc_meta(&batch, &mut metas)?;
                }
                out.extend(metas.into_iter().map(|meta| (meta.doc_key, meta.embedded)));
            }
            Ok(out)
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// Every `doc_key` the store holds a document row for.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn keys(&self) -> Result<Vec<String>, RetrievalError> {
        self.block_on(async {
            let table = self.table(DOCS_TABLE).await?;
            let mut stream = table
                .query()
                .select(Select::columns(&["doc_key"]))
                .execute()
                .await
                .context("list documents")?;
            let mut keys = Vec::new();
            while let Some(batch) = stream.try_next().await.context("read documents")? {
                decode_keys(&batch, &mut keys)?;
            }
            Ok(keys)
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// Write the rows of `docs`, replacing any rows of the same keys. The chunk rows commit before
    /// the document rows, so a document row is only ever seen beside its complete chunk rows: a
    /// write cut short between the two leaves the key absent, and the next scan writes it again.
    ///
    /// Waits for a running sweep ([`Self::sweep_exclusive`]). The caller's file map on disk must
    /// already name every key of `docs`, or a sweep may delete them.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be written.
    pub fn write(&self, docs: &[DocRows]) -> Result<(), RetrievalError> {
        if docs.is_empty() {
            return Ok(());
        }
        let _shared = self.gate.read();
        let keys: Vec<String> = docs.iter().map(|doc| doc.doc_key.clone()).collect();
        self.delete_keys(&keys)?;
        let dim = self.lance.dim();
        self.block_on(async {
            if docs.iter().any(|doc| !doc.chunks.is_empty()) {
                let chunks = self.table(DOC_CHUNKS_TABLE).await?;
                chunks
                    .add(chunks_batch(dim, docs)?)
                    .execute()
                    .await
                    .context("insert doc_chunks rows")?;
                self.lance.after_commit(&chunks, DOC_CHUNKS_TABLE).await;
            }
            let table = self.table(DOCS_TABLE).await?;
            table
                .add(super::docs_schema::docs_batch(docs)?)
                .execute()
                .await
                .context("insert docs rows")?;
            self.lance.after_commit(&table, DOCS_TABLE).await;
            Ok(())
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// Write the rows of `docs`. The chunk rows whose `(doc_key, chunk_ord)` pair is in `docs` are
    /// replaced and a document's other chunks are left in place, so an upsert of one chunk is a
    /// row-level update. A batch carries a document's complete chunk set when its chunk count
    /// equals the document's stored `n_chunks` (or the document is new): only then is its metadata
    /// row (title, keywords, chunk count) replaced too. A partial batch keeps the stored metadata.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be written.
    pub fn upsert_rows(&self, docs: &[DocRows]) -> Result<(), RetrievalError> {
        if docs.is_empty() {
            return Ok(());
        }
        let _shared = self.gate.read();
        let keys: Vec<String> = docs.iter().map(|doc| doc.doc_key.clone()).collect();
        // The stored metadata says whether this batch is the whole document: a batch of fewer
        // chunks than the document holds is a row-level update and must not rewrite its title,
        // keywords or chunk count with the ones synthesized from the batch.
        let existing: ahash::AHashMap<String, DocMeta> = self
            .documents(&keys)?
            .into_iter()
            .map(|meta| (meta.doc_key.clone(), meta))
            .collect();
        let whole: Vec<DocRows> = docs
            .iter()
            .filter(|doc| {
                existing
                    .get(&doc.doc_key)
                    .is_none_or(|meta| usize::try_from(meta.n_chunks).ok() == Some(doc.chunks.len()))
            })
            .cloned()
            .collect();
        let whole_keys: Vec<String> = whole.iter().map(|doc| doc.doc_key.clone()).collect();
        let dim = self.lance.dim();
        self.block_on(async {
            // The document rows go first: a key is never present without its chunk rows.
            let meta = self.table(DOCS_TABLE).await?;
            if !whole_keys.is_empty()
                && meta
                    .count_rows(None)
                    .await
                    .with_context(|| format!("count {DOCS_TABLE}"))?
                    > 0
            {
                for part in whole_keys.chunks(KEYS_PER_STATEMENT) {
                    let list: Vec<String> = part
                        .iter()
                        .map(|key| format!("'{}'", escape_sql_literal(key)))
                        .collect();
                    meta.delete(&format!("doc_key IN ({})", list.join(", ")))
                        .await
                        .with_context(|| format!("delete {} doc rows", part.len()))?;
                    self.lance.after_commit(&meta, DOCS_TABLE).await;
                }
            }
            if docs.iter().any(|doc| !doc.chunks.is_empty()) {
                let chunks = self.table(DOC_CHUNKS_TABLE).await?;
                let populated = chunks
                    .count_rows(None)
                    .await
                    .with_context(|| format!("count {DOC_CHUNKS_TABLE}"))?
                    > 0;
                for group in docs.chunks(KEYS_PER_STATEMENT) {
                    let pairs = chunk_pairs_predicate(group);
                    if pairs.is_empty() || !populated {
                        continue;
                    }
                    chunks.delete(&pairs).await.context("delete doc_chunks rows")?;
                    self.lance.after_commit(&chunks, DOC_CHUNKS_TABLE).await;
                }
                chunks
                    .add(chunks_batch(dim, docs)?)
                    .execute()
                    .await
                    .context("insert doc_chunks rows")?;
                self.lance.after_commit(&chunks, DOC_CHUNKS_TABLE).await;
            }
            if !whole.is_empty() {
                meta.add(super::docs_schema::docs_batch(&whole)?)
                    .execute()
                    .await
                    .context("insert docs rows")?;
                self.lance.after_commit(&meta, DOCS_TABLE).await;
            }
            Ok(())
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// Delete every row of `keys`, document rows first, so a key is never present without its
    /// chunk rows. Answers how many rows the two tables reported deleted.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted.
    pub fn delete_keys(&self, keys: &[String]) -> Result<u64, RetrievalError> {
        if keys.is_empty() {
            return Ok(0);
        }
        self.block_on(async {
            let mut deleted = 0;
            for name in [DOCS_TABLE, DOC_CHUNKS_TABLE] {
                let table = self.table(name).await?;
                if table.count_rows(None).await.with_context(|| format!("count {name}"))? == 0 {
                    continue;
                }
                for part in keys.chunks(KEYS_PER_STATEMENT) {
                    let list: Vec<String> = part
                        .iter()
                        .map(|key| format!("'{}'", escape_sql_literal(key)))
                        .collect();
                    let result = table
                        .delete(&format!("doc_key IN ({})", list.join(", ")))
                        .await
                        .with_context(|| format!("delete {} keys from {name}", part.len()))?;
                    deleted += result.num_deleted_rows;
                    self.lance.after_commit(&table, name).await;
                }
            }
            Ok(deleted)
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// How many rows the store holds across its two tables: its chunk rows, then its document rows.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when a table cannot be counted.
    pub fn rows(&self) -> Result<u64, RetrievalError> {
        Ok(self.lance.table_rows(DOC_CHUNKS_TABLE)? + self.lance.table_rows(DOCS_TABLE)?)
    }

    /// Hold off every write to this store until the guard drops. A sweep holds it from the read of
    /// the group's liveness to its last delete (see [`SweepGate`]); never call [`Self::write`]
    /// while holding it.
    pub fn sweep_exclusive(&self) -> parking_lot::RwLockWriteGuard<'_, ()> {
        self.gate.write()
    }

    /// Delete the rows of every key not in `live`. Returns how many documents went. This is the
    /// store's half of the dead-row sweep: the caller says what is live, the store lists nothing
    /// else (ADR-0029 rule 11).
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be listed or deleted.
    pub fn delete_dead(&self, live: &AHashSet<String>) -> Result<usize, RetrievalError> {
        let present: AHashSet<String> = self.keys()?.into_iter().collect();
        let dead: Vec<String> = present.iter().filter(|key| !live.contains(*key)).cloned().collect();
        // Chunk rows whose document row was never written (a cut-short write) are dead as well.
        let orphans = self
            .orphan_chunk_keys(&present, live)
            .map_err(|error| RetrievalError::store(&error))?;
        let mut all = dead.clone();
        all.extend(orphans);
        all.sort_unstable();
        all.dedup();
        self.delete_keys(&all)?;
        Ok(dead.len())
    }

    /// Keys of chunk rows with no document row (`present` lists those) and no live key.
    fn orphan_chunk_keys(&self, present: &AHashSet<String>, live: &AHashSet<String>) -> Result<Vec<String>> {
        self.block_on(async {
            let table = self.table(DOC_CHUNKS_TABLE).await?;
            let mut stream = table
                .query()
                .only_if("chunk_ord = 0")
                .select(Select::columns(&["doc_key"]))
                .execute()
                .await
                .context("list chunk keys")?;
            let mut keys = Vec::new();
            while let Some(batch) = stream.try_next().await.context("read chunk keys")? {
                decode_keys(&batch, &mut keys)?;
            }
            Ok(keys
                .into_iter()
                .filter(|key| !present.contains(key) && !live.contains(key))
                .collect())
        })
    }

    /// Build every missing index and bring the existing ones up to date with appended rows. An
    /// index on an empty table is left for the scan that first writes rows. Run at the end of a
    /// scan (ADR-0029 consequences: "index upkeep is added to the end of a scan").
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when an index cannot be built or the store cannot be maintained.
    pub fn maintain_indexes(&self) -> Result<(), RetrievalError> {
        self.block_on(async {
            for name in [DOC_CHUNKS_TABLE, DOCS_TABLE] {
                let table = self.table(name).await?;
                if table.count_rows(None).await.with_context(|| format!("count {name}"))? == 0 {
                    continue;
                }
                let existing: AHashSet<String> = table
                    .list_indices()
                    .await
                    .with_context(|| format!("list {name} indexes"))?
                    .into_iter()
                    .map(|index| index.name)
                    .collect();
                for (_, index_name, column) in INDEXES.iter().filter(|(table_name, _, _)| *table_name == name) {
                    if existing.contains(*index_name) {
                        continue;
                    }
                    table
                        .create_index(&[*column], index_for(column))
                        .name((*index_name).to_string())
                        .execute()
                        .await
                        .with_context(|| format!("create {index_name} on {name}.{column}"))?;
                }
                table
                    .optimize(OptimizeAction::Index(OptimizeOptions::default()))
                    .await
                    .with_context(|| format!("update {name} indexes"))?;
            }
            Ok(())
        })
        .map_err(|error| RetrievalError::store(&error))?;
        self.lance.maintain(super::SCAN_RETENTION)
    }

    /// [`maintain_indexes`](Self::maintain_indexes), paced: a scan that is not `full` skips it while
    /// the last upkeep's cost has not earned the wait ([`super::upkeep::UpkeepThrottle`]), so a long
    /// run of small batches does not pay the whole store's upkeep for each. A `full` pass always runs
    /// it. Returns whether it ran.
    ///
    /// # Errors
    ///
    /// As [`maintain_indexes`](Self::maintain_indexes).
    pub fn maintain_indexes_paced(&self, full: bool) -> Result<bool, RetrievalError> {
        if !full && !self.upkeep.due(std::time::Instant::now()) {
            return Ok(false);
        }
        let started = std::time::Instant::now();
        self.maintain_indexes()?;
        self.upkeep.record(std::time::Instant::now(), started.elapsed());
        Ok(true)
    }

    /// What a search can use: whether the full-text index exists (the lexical lane fails without
    /// one) and how many chunk rows carry a vector.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn capabilities(&self) -> Result<StoreCapabilities, RetrievalError> {
        self.block_on(async {
            let table = self.table(DOC_CHUNKS_TABLE).await?;
            let lexical = table
                .list_indices()
                .await
                .context("list doc_chunks indexes")?
                .iter()
                .any(|index| index.columns.iter().any(|column| column == "text"));
            let rows = table.count_rows(None).await.context("count doc_chunks")?;
            let vectors = table
                .count_rows(Some("embedding IS NOT NULL".to_string()))
                .await
                .context("count embedded doc_chunks")?;
            Ok(StoreCapabilities { lexical, rows, vectors })
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// The vector lane: the `k` nearest chunks under `predicate`, exactly (ADR-0029 rule 6: no
    /// vector index below 50,000 pre-filtered rows, and none is built today). Chunks without a
    /// vector are never returned.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn nearest(
        &self,
        query: &[f32],
        predicate: &DocPredicate,
        k: usize,
    ) -> Result<Vec<DocChunkHit>, RetrievalError> {
        if predicate.selects_nothing() {
            return Ok(Vec::new());
        }
        self.block_on(async {
            let table = self.table(DOC_CHUNKS_TABLE).await?;
            let search = table
                .vector_search(query)
                .context("build vector search")?
                .column("embedding")
                .distance_type(DistanceType::L2)
                .bypass_vector_index()
                .limit(k)
                .select(Select::columns(HIT_COLUMNS));
            collect(predicate.apply(search)).await
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// The lexical lane: BM25 over chunk text under `predicate`, `fuzzy` allowing one edit per
    /// term. Fails when the full-text index does not exist yet; see [`Self::capabilities`].
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn lexical(
        &self,
        text: &str,
        predicate: &DocPredicate,
        k: usize,
        fuzzy: bool,
    ) -> Result<Vec<DocChunkHit>, RetrievalError> {
        if predicate.selects_nothing() {
            return Ok(Vec::new());
        }
        let query = if fuzzy {
            FullTextSearchQuery::new_fuzzy(text.to_string(), Some(1))
        } else {
            FullTextSearchQuery::new(text.to_string())
        };
        self.block_on(async {
            let table = self.table(DOC_CHUNKS_TABLE).await?;
            let search = table
                .query()
                .full_text_search(query)
                .limit(k)
                .select(Select::columns(HIT_COLUMNS));
            collect(predicate.apply(search)).await
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// The chunks `ords` of each document in `wanted`: the neighbours a page expands into.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn chunks(&self, wanted: &[(String, Vec<u32>)]) -> Result<Vec<DocChunkHit>, RetrievalError> {
        let clauses: Vec<String> = wanted
            .iter()
            .filter(|(_, ords)| !ords.is_empty())
            .map(|(key, ords)| {
                let ords: Vec<String> = ords.iter().map(u32::to_string).collect();
                format!(
                    "(doc_key = '{}' AND chunk_ord IN ({}))",
                    escape_sql_literal(key),
                    ords.join(", ")
                )
            })
            .collect();
        if clauses.is_empty() {
            return Ok(Vec::new());
        }
        self.block_on(async {
            let table = self.table(DOC_CHUNKS_TABLE).await?;
            let query = table
                .query()
                .only_if(clauses.join(" OR "))
                .select(Select::columns(HIT_COLUMNS));
            collect(query).await
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// The document rows of `keys`.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn documents(&self, keys: &[String]) -> Result<Vec<DocMeta>, RetrievalError> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        self.block_on(async {
            let table = self.table(DOCS_TABLE).await?;
            let mut out = Vec::new();
            for part in keys.chunks(KEYS_PER_STATEMENT) {
                let list = part.iter().map(|key| lit(key.as_str())).collect();
                let mut stream = table
                    .query()
                    .only_if_expr(is_in(col("doc_key"), list))
                    .select(Select::columns(META_COLUMNS))
                    .execute()
                    .await
                    .context("read documents")?;
                while let Some(batch) = stream.try_next().await.context("read documents")? {
                    decode_doc_meta(&batch, &mut out)?;
                }
            }
            Ok(out)
        })
        .map_err(|error| RetrievalError::store(&error))
    }

    /// The keys of the documents carrying any of `keywords` (lower-cased whole keywords).
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn keys_with_keywords(&self, keywords: &[String]) -> Result<Vec<String>, RetrievalError> {
        if keywords.is_empty() {
            return Ok(Vec::new());
        }
        let list: Vec<String> = keywords
            .iter()
            .map(|keyword| format!("'{}'", escape_sql_literal(keyword)))
            .collect();
        self.block_on(async {
            let table = self.table(DOCS_TABLE).await?;
            let mut stream = table
                .query()
                .only_if(format!("array_has_any(keywords, [{}])", list.join(", ")))
                .select(Select::columns(&["doc_key"]))
                .execute()
                .await
                .context("select documents by keyword")?;
            let mut keys = Vec::new();
            while let Some(batch) = stream.try_next().await.context("read documents by keyword")? {
                decode_keys(&batch, &mut keys)?;
            }
            Ok(keys)
        })
        .map_err(|error| RetrievalError::store(&error))
    }
}

/// What [`DocStore::capabilities`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreCapabilities {
    /// The full-text index exists, so the lexical lane can run.
    pub lexical: bool,
    pub rows: usize,
    /// Chunk rows with a vector; the vector lane has nothing to rank without them.
    pub vectors: usize,
}

async fn collect(query: impl ExecutableQuery) -> Result<Vec<DocChunkHit>> {
    let mut stream = query.execute().await.context("run document query")?;
    let mut hits = Vec::new();
    while let Some(batch) = stream.try_next().await.context("read document query")? {
        decode_chunk_hits(&batch, &mut hits)?;
    }
    Ok(hits)
}

#[cfg(test)]
#[path = "docs_tests.rs"]
mod tests;
