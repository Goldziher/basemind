//! The LanceDB [`VectorBackend`]: the code-chunk, document and memory stores the engine has always
//! kept on disk, addressed through the backend-neutral trait.
//!
//! The default namespaces map to the directories those stores were built under, so a host that
//! takes the engine's own backend reads and writes exactly the files an earlier build did:
//!
//! | collection | directory |
//! |---|---|
//! | code | `<group>/code-lance/<model>-<dim>-<hash>/` |
//! | documents | `<group>/lance/<model>-<dim>-<hash>/` |
//! | memory | `<group>/memory.lance/<model>-<dim>-<hash>/` |
//!
//! A namespace's `partition` is the repository group and its `model` the store's directory model;
//! a namespace of another group or model is refused rather than served another store's rows. A
//! query never creates a store: an absent directory answers "no rows", so a host without the
//! engine's scan leaves no LanceDB files behind.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ahash::AHashMap;

#[cfg(feature = "code-search")]
use crate::lance::CodeRow;
#[cfg(feature = "documents")]
use crate::lance::docs::{DocPredicate, DocStore, mime_group};
#[cfg(feature = "documents")]
use crate::lance::docs_schema::{DocChunkRow, DocRows};
use crate::lance::{LanceStore, MemoryRow};
use crate::scan_retrieval::RetrievalError;
#[cfg(feature = "documents")]
use crate::vector_backend::VectorRow;
use crate::vector_backend::{
    Collection, Filter, KeySet, ModelId, RowBatch, RowKey, VectorBackend, VectorCapabilities, VectorHit,
    VectorNamespace,
};
use crate::workspace_id::GroupId;

/// The three store directories of one namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LancePaths {
    /// The group's `code-lance/` directory.
    pub code: PathBuf,
    /// The group's `lance/` directory.
    pub docs: PathBuf,
    /// The group's `memory.lance/` directory.
    pub memory: PathBuf,
}

/// The LanceDB backend over a repository group's stores.
pub struct LanceBackend {
    group: GroupId,
    /// The model name the store directories are keyed by (`[documents] embedding_preset`).
    model: String,
    paths: LancePaths,
    /// Stores opened by this backend, per directory: opening one connects a runtime, so a query
    /// path keeps the handle it opened.
    code: Mutex<AHashMap<PathBuf, Arc<LanceStore>>>,
    memory: Mutex<AHashMap<PathBuf, Arc<LanceStore>>>,
}

impl std::fmt::Debug for LanceBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanceBackend")
            .field("group", &self.group)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

impl LanceBackend {
    /// The backend over `group`'s stores for the directory model `model`.
    #[must_use]
    pub fn for_group(group: GroupId, model: impl Into<String>) -> Self {
        let root = crate::data_root::DataRoot::current();
        let index = root.group_index_dir_of(&group);
        Self {
            paths: LancePaths {
                code: index.join(crate::store_layout::GROUP_CODE_LANCE_DIR),
                docs: index.join(crate::store_layout::GROUP_LANCE_DIR),
                memory: root.memory_vectors_dir_of(&group),
            },
            group,
            model: model.into(),
            code: Mutex::default(),
            memory: Mutex::default(),
        }
    }

    /// The directories a namespace reads and writes.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the namespace names another group or model.
    pub fn paths(&self, ns: &VectorNamespace) -> Result<LancePaths, RetrievalError> {
        self.check(ns)?;
        Ok(self.paths.clone())
    }

    /// The code-chunk store directory of `ns`.
    fn code_dir(&self, ns: &VectorNamespace) -> PathBuf {
        crate::lance::store_dir(&self.paths.code, &self.model, ns.dim)
    }

    /// The document store directory of `ns`.
    #[cfg(feature = "documents")]
    fn docs_dir(&self, ns: &VectorNamespace) -> PathBuf {
        crate::lance::store_dir(&self.paths.docs, &self.model, ns.dim)
    }

    /// The memory store directory of `ns`.
    fn memory_dir(&self, ns: &VectorNamespace) -> PathBuf {
        crate::lance::store_dir(&self.paths.memory, &self.model, ns.dim)
    }

    fn check(&self, ns: &VectorNamespace) -> Result<(), RetrievalError> {
        if ns.partition != self.group.as_str() {
            return Err(RetrievalError::Store(
                format!(
                    "this backend serves the group {:?}, not the partition {:?}",
                    self.group.as_str(),
                    ns.partition
                )
                .into(),
            ));
        }
        if ns.model != ModelId(self.model.clone()) {
            return Err(RetrievalError::Store(
                format!("this backend serves the model {:?}, not {:?}", self.model, ns.model.0).into(),
            ));
        }
        Ok(())
    }

    /// The code store of `ns`, opened for writing (`create`) or only when it exists.
    fn code_store(&self, ns: &VectorNamespace, create: bool) -> Result<Option<Arc<LanceStore>>, RetrievalError> {
        let dir = self.code_dir(ns);
        let mut open = self.code.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = open.get(&dir) {
            return Ok(Some(Arc::clone(store)));
        }
        let opened = if create {
            LanceStore::open(&dir, ns.dim, &self.model)?
        } else {
            match LanceStore::open_existing(&dir, ns.dim, &self.model) {
                Ok(store) => store,
                Err(_) if !dir.join("meta.json").exists() => return Ok(None),
                Err(error) => return Err(error),
            }
        };
        let store = Arc::new(opened);
        open.insert(dir, Arc::clone(&store));
        Ok(Some(store))
    }

    /// The memory store of `ns`, opened for writing (`create`) or only when it exists.
    fn memory_store(&self, ns: &VectorNamespace, create: bool) -> Result<Option<Arc<LanceStore>>, RetrievalError> {
        let dir = self.memory_dir(ns);
        let mut open = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(store) = open.get(&dir) {
            return Ok(Some(Arc::clone(store)));
        }
        let opened = if create {
            LanceStore::open(&dir, ns.dim, &self.model)?
        } else {
            match LanceStore::open_existing(&dir, ns.dim, &self.model) {
                Ok(store) => store,
                Err(_) if !dir.join("meta.json").exists() => return Ok(None),
                Err(error) => return Err(error),
            }
        };
        let store = Arc::new(opened);
        open.insert(dir, Arc::clone(&store));
        Ok(Some(store))
    }

    /// The document store of `ns`, opened for writing (`create`) or only when it exists.
    #[cfg(feature = "documents")]
    fn docs_store(&self, ns: &VectorNamespace, create: bool) -> Result<Option<DocStore>, RetrievalError> {
        let dir = self.docs_dir(ns);
        if create {
            DocStore::shared(&dir, ns.dim, &self.model).map(Some)
        } else {
            DocStore::shared_existing(&dir, ns.dim, &self.model)
        }
    }

    /// The key a document row is written and found under: its document key and chunk ordinal.
    #[cfg(feature = "documents")]
    fn doc_hit_key(hit: &crate::lance::docs_schema::DocChunkHit) -> RowKey {
        crate::vector_backend::doc_row_key(&hit.doc_key, hit.chunk_ord)
    }

    /// The `(scope, visibility, owner)` a memory row key names ([`crate::vector_backend::memory_row_key`]),
    /// or the namespace's group tier when the key is not an identity.
    fn memory_namespace<'a>(&'a self, ns: &'a VectorNamespace, key: &'a str) -> (&'a str, &'a str, &'a str) {
        match crate::vector_backend::memory_identity(key) {
            Some((scope, visibility, owner, _)) => (scope, visibility, owner),
            None => (ns.partition.as_str(), "group", ""),
        }
    }

    /// The keys a [`Filter`] allows a document lane to see: its parents and its explicit keys.
    #[cfg(feature = "documents")]
    fn doc_keys(filter: &Filter) -> Option<Vec<String>> {
        let mut keys: Vec<String> = filter
            .parents
            .iter()
            .flatten()
            .chain(filter.keys.iter().flatten())
            .map(|key| key.0.clone())
            .collect();
        if filter.parents.is_none() && filter.keys.is_none() {
            return None;
        }
        keys.sort_unstable();
        keys.dedup();
        Some(keys)
    }

    /// The predicate both document lanes apply.
    #[cfg(feature = "documents")]
    fn doc_predicate(filter: &Filter) -> DocPredicate {
        DocPredicate {
            mime_type: filter.mime_type.clone(),
            mime_group: filter.mime_group.clone(),
            entity: filter.entity_category.clone(),
            keys: Self::doc_keys(filter),
        }
    }

    /// The content hashes a code lane may rank: its parents and its explicit keys.
    #[cfg(feature = "code-search")]
    fn code_contents(filter: &Filter) -> Option<Vec<String>> {
        if filter.parents.is_none() && filter.keys.is_none() {
            return None;
        }
        let mut contents: Vec<String> = filter
            .parents
            .iter()
            .flatten()
            .chain(filter.keys.iter().flatten())
            .map(|key| key.0.clone())
            .collect();
        contents.sort_unstable();
        contents.dedup();
        Some(contents)
    }
}

#[cfg(feature = "documents")]
fn sorted_rows(mut rows: Vec<VectorRow>) -> Vec<VectorRow> {
    rows.sort_by(|a, b| a.ordinal.cmp(&b.ordinal).then_with(|| a.key.cmp(&b.key)));
    rows
}

/// A collection this build cannot store.
#[cfg_attr(
    all(feature = "documents", feature = "code-search"),
    allow(dead_code, reason = "every collection is compiled in this build")
)]
fn collection_missing(collection: Collection, feature: &str) -> RetrievalError {
    RetrievalError::Store(format!("{collection:?} vectors need the `{feature}` feature").into())
}

impl VectorBackend for LanceBackend {
    fn capabilities(&self, ns: &VectorNamespace) -> Result<VectorCapabilities, RetrievalError> {
        self.check(ns)?;
        // Only the document store builds a BM25 index. A caller that asks a collection without one
        // gets an empty ranking, never a silent short answer (the caller names the lane).
        Ok(VectorCapabilities {
            lexical: cfg!(feature = "documents"),
            host_collected: false,
        })
    }

    fn upsert(&self, ns: &VectorNamespace, collection: Collection, batch: RowBatch) -> Result<(), RetrievalError> {
        self.check(ns)?;
        if batch.0.is_empty() {
            return Ok(());
        }
        // Refuse a wrong-length vector before any store is touched: the delete that starts a write
        // would otherwise run before the batch builder rejects the rows and destroys the old ones.
        if let Some(row) = batch
            .0
            .iter()
            .find(|row| row.vector.is_empty() || row.vector.len() != usize::from(ns.dim))
        {
            return Err(RetrievalError::Store(
                format!(
                    "row {:?} has {} dimensions, the namespace holds {}",
                    row.key.0,
                    row.vector.len(),
                    ns.dim
                )
                .into(),
            ));
        }
        match collection {
            Collection::Code => {
                #[cfg(feature = "code-search")]
                {
                    let mut by_content: AHashMap<String, Vec<CodeRow>> = AHashMap::new();
                    for row in batch.0 {
                        let content = row.parent.clone().unwrap_or_else(|| row.key.0.clone());
                        by_content.entry(content.clone()).or_default().push(CodeRow {
                            content_hash: content,
                            chunk_id: row.key.0,
                            symbol: String::new(),
                            kind: String::new(),
                            lang: String::new(),
                            line_start: 0,
                            line_end: 0,
                            byte_start: 0,
                            byte_end: 0,
                            text: row.text,
                            embedding: row.vector,
                        });
                    }
                    let store = self
                        .code_store(ns, true)?
                        .ok_or_else(|| RetrievalError::Store("the code store did not open".into()))?;
                    store.upsert_code_chunks_many(by_content.into_iter().collect())
                }
                #[cfg(not(feature = "code-search"))]
                Err(collection_missing(collection, "code-search"))
            }
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    let mut by_doc: AHashMap<String, Vec<VectorRow>> = AHashMap::new();
                    for row in batch.0 {
                        let doc = row.parent.clone().unwrap_or_else(|| row.key.0.clone());
                        by_doc.entry(doc).or_default().push(row);
                    }
                    let mut docs = Vec::with_capacity(by_doc.len());
                    for (doc, rows) in by_doc {
                        let rows = sorted_rows(rows);
                        let mime = rows
                            .first()
                            .and_then(|row| row.mime_type.clone())
                            .unwrap_or_else(|| "text/plain".to_string());
                        let group = rows
                            .first()
                            .and_then(|row| row.mime_group.clone())
                            .unwrap_or_else(|| mime_group(&mime).to_string());
                        docs.push(DocRows {
                            doc_key: doc,
                            mime_type: mime,
                            mime_group: group,
                            title: None,
                            keywords: Vec::new(),
                            chunks: rows
                                .into_iter()
                                .map(|row| DocChunkRow {
                                    chunk_ord: row.ordinal,
                                    chunk_kind: "text".to_string(),
                                    page_start: None,
                                    page_end: None,
                                    section: None,
                                    line_start: None,
                                    line_end: None,
                                    byte_start: 0,
                                    byte_end: 0,
                                    entity_cats: row.entity_categories,
                                    text: row.text,
                                    embedding: Some(row.vector),
                                })
                                .collect(),
                            package: None,
                            package_version: None,
                        });
                    }
                    let store = self
                        .docs_store(ns, true)?
                        .ok_or_else(|| RetrievalError::Store("the document store did not open".into()))?;
                    store.upsert_rows(&docs)
                }
                #[cfg(not(feature = "documents"))]
                Err(collection_missing(collection, "documents"))
            }
            Collection::Memory => {
                let mut namespaces: AHashMap<(String, String, String), Vec<MemoryRow>> = AHashMap::new();
                for row in batch.0 {
                    let updated_at = row.updated_at.unwrap_or(0);
                    let note = MemoryRow {
                        scope: row.parent.unwrap_or_else(|| ns.partition.clone()),
                        key: crate::vector_backend::memory_note_key(&row.key).to_string(),
                        tags: row.tags,
                        visibility: row.visibility.unwrap_or_else(|| "group".to_string()),
                        agent_id: row.owner.unwrap_or_default(),
                        embedding: row.vector,
                        created_at: updated_at,
                        updated_at,
                    };
                    namespaces
                        .entry((note.scope.clone(), note.visibility.clone(), note.agent_id.clone()))
                        .or_default()
                        .push(note);
                }
                let store = self
                    .memory_store(ns, true)?
                    .ok_or_else(|| RetrievalError::Store("the memory store did not open".into()))?;
                for (_, rows) in namespaces {
                    store.upsert_memory_rows(&rows)?;
                }
                Ok(())
            }
        }
    }

    fn delete(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
        filter: &Filter,
    ) -> Result<(), RetrievalError> {
        self.check(ns)?;
        if keys.is_empty() {
            return Ok(());
        }
        match collection {
            Collection::Code => {
                #[cfg(feature = "code-search")]
                {
                    let contents: Vec<String> = keys.iter().map(|key| key.0.clone()).collect();
                    match self.code_store(ns, false)? {
                        Some(store) => store.delete_code_chunks_for_content(&contents),
                        None => Ok(()),
                    }
                }
                #[cfg(not(feature = "code-search"))]
                Err(collection_missing(collection, "code-search"))
            }
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    let keys: Vec<String> = keys.iter().map(|key| key.0.clone()).collect();
                    match self.docs_store(ns, false)? {
                        Some(store) => store.delete_keys(&keys),
                        None => Ok(()),
                    }
                }
                #[cfg(not(feature = "documents"))]
                Err(collection_missing(collection, "documents"))
            }
            Collection::Memory => {
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(());
                };
                // A memory row lives in the (scope, visibility, owner) its identity names; a delete
                // without a filter (a sweep) must still address that namespace, so the key decides
                // it and the filter is the fallback for a bare key.
                let mut by_namespace: ahash::AHashMap<(String, String, String), Vec<String>> = ahash::AHashMap::new();
                for key in keys {
                    let (scope, visibility, owner) = match crate::vector_backend::memory_identity(&key.0) {
                        Some((scope, visibility, owner, _)) => {
                            (scope.to_string(), visibility.to_string(), owner.to_string())
                        }
                        None => (
                            filter.scope.clone().unwrap_or_else(|| ns.partition.clone()),
                            filter.visibility.clone().unwrap_or_else(|| "group".to_string()),
                            filter.owner.clone().unwrap_or_default(),
                        ),
                    };
                    by_namespace
                        .entry((scope, visibility, owner))
                        .or_default()
                        .push(crate::vector_backend::memory_note_key(key).to_string());
                }
                for ((scope, visibility, owner), notes) in by_namespace {
                    let note_keys: Vec<&str> = notes.iter().map(String::as_str).collect();
                    store.delete_memory_keys(&scope, &visibility, &owner, &note_keys, None)?;
                }
                Ok(())
            }
        }
    }

    fn present(&self, ns: &VectorNamespace, collection: Collection, keys: &[RowKey]) -> Result<KeySet, RetrievalError> {
        self.check(ns)?;
        let wanted: Vec<String> = keys.iter().map(|key| key.0.clone()).collect();
        let present: KeySet = match collection {
            Collection::Code => {
                #[cfg(feature = "code-search")]
                {
                    match self.code_store(ns, false)? {
                        Some(store) => {
                            let held = store.code_content_hashes()?;
                            wanted
                                .into_iter()
                                .filter(|key| held.contains(key))
                                .map(RowKey)
                                .collect()
                        }
                        None => KeySet::default(),
                    }
                }
                #[cfg(not(feature = "code-search"))]
                return Err(collection_missing(collection, "code-search"));
            }
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    match self.docs_store(ns, false)? {
                        Some(store) => store
                            .present(&wanted)?
                            .into_iter()
                            .filter(|(_, present)| *present)
                            .map(|(key, _)| RowKey(key))
                            .collect(),
                        None => KeySet::default(),
                    }
                }
                #[cfg(not(feature = "documents"))]
                return Err(collection_missing(collection, "documents"));
            }
            Collection::Memory => {
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(KeySet::default());
                };
                let mut present = KeySet::default();
                for key in &wanted {
                    let (scope, visibility, owner) = self.memory_namespace(ns, key);
                    let stamps = store.memory_stamps(scope, visibility, owner)?;
                    if stamps
                        .stamps
                        .contains_key(crate::vector_backend::memory_note_key(&RowKey(key.clone())))
                    {
                        present.insert(RowKey(key.clone()));
                    }
                }
                present
            }
        };
        Ok(present)
    }

    fn stamps(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
    ) -> Result<AHashMap<RowKey, i64>, RetrievalError> {
        self.check(ns)?;
        match collection {
            Collection::Memory => {
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(AHashMap::new());
                };
                // The identity key carries the namespace a note lives in; group the page by it so one
                // `memory_stamps` read answers each namespace.
                let mut groups: AHashMap<(String, String, String), Vec<&RowKey>> = AHashMap::new();
                for key in keys {
                    let (scope, visibility, owner) = self.memory_namespace(ns, &key.0);
                    groups
                        .entry((scope.to_string(), visibility.to_string(), owner.to_string()))
                        .or_default()
                        .push(key);
                }
                let mut found = AHashMap::new();
                for ((scope, visibility, owner), group) in groups {
                    let stamps = store.memory_stamps(&scope, &visibility, &owner)?;
                    for key in group {
                        if let Some(updated_at) = stamps.stamps.get(crate::vector_backend::memory_note_key(key)) {
                            found.insert(key.clone(), *updated_at);
                        }
                    }
                }
                Ok(found)
            }
            // Only the memory table records the write a row was embedded from.
            Collection::Code | Collection::Documents => Ok(AHashMap::new()),
        }
    }

    fn clear(&self, ns: &VectorNamespace, collection: Collection, filter: &Filter) -> Result<(), RetrievalError> {
        self.check(ns)?;
        match collection {
            Collection::Memory => {
                // The fields the memory table can express; the rest have no memory meaning, and
                // widening to the scope would delete rows the caller did not name.
                if filter.keys.is_some()
                    || filter.parents.is_some()
                    || filter.mime_type.is_some()
                    || filter.mime_group.is_some()
                    || filter.entity_category.is_some()
                {
                    return Err(RetrievalError::Store(
                        "clearing memory rows by keys, parents, mime or entity is not supported".into(),
                    ));
                }
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(());
                };
                let mut parts: Vec<String> = Vec::new();
                if let Some(scope) = filter.scope.as_deref() {
                    parts.push(format!("scope = '{}'", super::escape_sql_literal(scope)));
                }
                if let Some(visibility) = filter.visibility.as_deref() {
                    parts.push(format!("visibility = '{}'", super::escape_sql_literal(visibility)));
                }
                if let Some(owner) = filter.owner.as_deref() {
                    parts.push(format!("agent_id = '{}'", super::escape_sql_literal(owner)));
                }
                if !filter.tags.is_empty() {
                    let list: Vec<String> = filter
                        .tags
                        .iter()
                        .map(|tag| format!("'{}'", super::escape_sql_literal(tag)))
                        .collect();
                    parts.push(format!("array_has_any(tags, [{}])", list.join(", ")));
                }
                let predicate = if parts.is_empty() {
                    "true".to_string()
                } else {
                    parts.join(" AND ")
                };
                store.clear_memory_where(&predicate).map(|_| ())
            }
            Collection::Code | Collection::Documents => Err(RetrievalError::Store(
                format!("clearing {collection:?} rows is not supported").into(),
            )),
        }
    }

    fn nearest(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        query: &[f32],
        filter: &Filter,
        k: usize,
    ) -> Result<Vec<VectorHit>, RetrievalError> {
        self.check(ns)?;
        if query.len() != usize::from(ns.dim) {
            return Err(RetrievalError::Store(
                format!(
                    "the query has {} dimensions, the namespace holds {}",
                    query.len(),
                    ns.dim
                )
                .into(),
            ));
        }
        if k == 0 {
            return Ok(Vec::new());
        }
        match collection {
            Collection::Code => {
                #[cfg(feature = "code-search")]
                {
                    let Some(store) = self.code_store(ns, false)? else {
                        return Ok(Vec::new());
                    };
                    let contents = Self::code_contents(filter);
                    if contents.as_ref().is_some_and(Vec::is_empty) {
                        return Ok(Vec::new());
                    }
                    let hits = store.search_code_chunks(query.to_vec(), k, contents.as_deref())?;
                    Ok(hits
                        .into_iter()
                        .map(|hit| VectorHit {
                            key: RowKey(hit.chunk_id),
                            // The store ranks by L2 distance (lower is closer); the trait's score is
                            // higher-is-better.
                            score: -hit.distance,
                            updated_at: None,
                        })
                        .collect())
                }
                #[cfg(not(feature = "code-search"))]
                Err(collection_missing(collection, "code-search"))
            }
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    let Some(store) = self.docs_store(ns, false)? else {
                        return Ok(Vec::new());
                    };
                    let predicate = Self::doc_predicate(filter);
                    let hits = store.nearest(query, &predicate, k)?;
                    Ok(hits
                        .iter()
                        .enumerate()
                        .map(|(rank, hit)| VectorHit {
                            key: Self::doc_hit_key(hit),
                            score: 1.0 / (rank as f32 + 1.0),
                            updated_at: None,
                        })
                        .collect())
                }
                #[cfg(not(feature = "documents"))]
                Err(collection_missing(collection, "documents"))
            }
            Collection::Memory => {
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(Vec::new());
                };
                let scope = filter.scope.as_deref().unwrap_or(ns.partition.as_str());
                let visibility = filter.visibility.as_deref().unwrap_or("group");
                let owner = filter.owner.as_deref().unwrap_or("");
                let hits = store.search_memory(scope, visibility, owner, query.to_vec(), k, &filter.tags)?;
                Ok(hits
                    .into_iter()
                    .map(|hit| VectorHit {
                        // The table stores the note key; a hit is named by the row's whole identity,
                        // as every other method here and in the in-memory backend does.
                        key: crate::vector_backend::memory_row_key(scope, visibility, owner, &hit.key),
                        // `distance` is 1 - cosine similarity: higher is a better match.
                        score: 1.0 - hit.distance,
                        updated_at: Some(hit.updated_at),
                    })
                    .collect())
            }
        }
    }

    fn lexical(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        text: &str,
        filter: &Filter,
        k: usize,
        fuzzy: bool,
    ) -> Result<Vec<VectorHit>, RetrievalError> {
        self.check(ns)?;
        if k == 0 {
            return Ok(Vec::new());
        }
        #[cfg(not(feature = "documents"))]
        let _ = (text, filter, fuzzy);
        match collection {
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    let Some(store) = self.docs_store(ns, false)? else {
                        return Ok(Vec::new());
                    };
                    let predicate = Self::doc_predicate(filter);
                    let hits = store.lexical(text, &predicate, k, fuzzy)?;
                    Ok(hits
                        .iter()
                        .enumerate()
                        .map(|(rank, hit)| VectorHit {
                            key: Self::doc_hit_key(hit),
                            score: 1.0 / (rank as f32 + 1.0),
                            updated_at: None,
                        })
                        .collect())
                }
                #[cfg(not(feature = "documents"))]
                Err(collection_missing(collection, "documents"))
            }
            // Only the document store builds a BM25 index; the code and memory tables have no
            // lexical lane.
            Collection::Code | Collection::Memory => Ok(Vec::new()),
        }
    }

    fn maintain(&self, ns: &VectorNamespace) -> Result<(), RetrievalError> {
        self.check(ns)?;
        if let Some(store) = self.code_store(ns, false)? {
            store.maintain(crate::lance::SCAN_RETENTION)?;
        }
        #[cfg(feature = "documents")]
        if let Some(store) = self.docs_store(ns, false)? {
            store.maintain_indexes()?;
        }
        Ok(())
    }
}

/// The store directory of `root`'s repository group, as the backend names it.
#[must_use]
pub fn default_paths(root: &Path) -> LancePaths {
    LanceBackend::for_group(GroupId::from_root(root), "balanced").paths_of()
}

impl LanceBackend {
    /// The directories this backend maps its namespaces to.
    #[must_use]
    pub fn paths_of(&self) -> LancePaths {
        self.paths.clone()
    }
}

#[cfg(all(test, feature = "documents", feature = "code-search"))]
#[path = "backend_tests.rs"]
mod tests;
