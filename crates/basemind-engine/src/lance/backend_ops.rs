//! The operations a caller needs beyond the [`VectorBackend`](crate::vector_backend::VectorBackend)
//! trait: a delete that answers how many rows went, a dataset's recorded state, and a ranking that
//! keeps the store's own distance.
//!
//! They live beside the backend rather than in it so the trait's three stores stay one readable
//! file; each one runs the same store calls the trait's methods do, over the same handles.

use ahash::AHashMap;

#[cfg(feature = "code-search")]
use crate::lance::schema::CODE_CHUNKS_TABLE;
use crate::lance::schema::MEMORY_TABLE;
use crate::lance::stats::{StoreStats, recorded_store};
use crate::scan_retrieval::RetrievalError;
use crate::vector_backend::{Collection, Filter, RowKey, VectorNamespace};

use super::LanceBackend;

/// One row a ranking found, with the store's own metric kept.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedHit {
    /// The row's locator, as [`VectorHit::key`](crate::vector_backend::VectorHit::key) names it.
    pub key: RowKey,
    /// The store's distance from the query, lower is closer: L2 for the code store and
    /// `1 - cosine similarity` for the memory one. `None` for a store that ranks without measuring
    /// one — the document store answers its hits without a `_distance` column.
    pub distance: Option<f32>,
    /// The write a memory row was embedded from, when the row carries one.
    pub updated_at: Option<i64>,
}

impl LanceBackend {
    /// Remove the rows `keys` address in `collection`, answering how many rows the stores reported
    /// deleted; a key with no row is not an error and adds nothing.
    ///
    /// [`VectorBackend::delete`] drops the count because its contract is a set operation. The
    /// component protocol answers it (`VectorDeleteResult::deleted`, ADR-0065), and the store's own
    /// delete result is the only truthful source: one content key of the code store is several
    /// chunk rows, and one document key is its chunk rows plus its document row.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the namespace is refused or a store cannot be deleted from.
    pub fn delete_counted(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
        filter: &Filter,
    ) -> Result<u64, RetrievalError> {
        self.check(ns)?;
        if keys.is_empty() {
            return Ok(0);
        }
        match collection {
            Collection::Code => {
                #[cfg(feature = "code-search")]
                {
                    let contents: Vec<String> = keys.iter().map(|key| key.0.clone()).collect();
                    match self.code_store(ns, false)? {
                        Some(store) => store.delete_code_chunks_for_content(&contents),
                        None => Ok(0),
                    }
                }
                #[cfg(not(feature = "code-search"))]
                Err(super::collection_missing(collection, "code-search"))
            }
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    let keys: Vec<String> = keys.iter().map(|key| key.0.clone()).collect();
                    match self.docs_store(ns, false)? {
                        Some(store) => store.delete_keys(&keys),
                        None => Ok(0),
                    }
                }
                #[cfg(not(feature = "documents"))]
                Err(super::collection_missing(collection, "documents"))
            }
            Collection::Memory => {
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(0);
                };
                // A memory row lives in the (scope, visibility, owner) its identity names; a delete
                // without a filter (a sweep) must still address that namespace, so the key decides
                // it and the filter is the fallback for a bare key.
                let mut by_namespace: AHashMap<(String, String, String), Vec<String>> = AHashMap::new();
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
                let mut deleted = 0;
                for ((scope, visibility, owner), notes) in by_namespace {
                    let note_keys: Vec<&str> = notes.iter().map(String::as_str).collect();
                    deleted += store.delete_memory_keys(&scope, &visibility, &owner, &note_keys, None)?;
                }
                Ok(deleted)
            }
        }
    }

    /// Remove every row of `collection` passing `filter`, answering how many rows the store
    /// reported deleting.
    ///
    /// [`VectorBackend::clear`] drops the count because its contract is a set operation. The
    /// component protocol answers it (`VectorCleared::deleted`, ADR-0065), and the memory table's
    /// own delete result is the only truthful source: a helper that counted the rows it meant to
    /// remove would report rows the store never held.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the namespace is refused, the filter names a field the
    /// memory table cannot express, or a store cannot be deleted from.
    pub fn clear_counted(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        filter: &Filter,
    ) -> Result<u64, RetrievalError> {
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
                    return Ok(0);
                };
                let mut parts: Vec<String> = Vec::new();
                if let Some(scope) = filter.scope.as_deref() {
                    parts.push(format!("scope = '{}'", crate::lance::escape_sql_literal(scope)));
                }
                if let Some(visibility) = filter.visibility.as_deref() {
                    parts.push(format!(
                        "visibility = '{}'",
                        crate::lance::escape_sql_literal(visibility)
                    ));
                }
                if let Some(owner) = filter.owner.as_deref() {
                    parts.push(format!("agent_id = '{}'", crate::lance::escape_sql_literal(owner)));
                }
                if !filter.tags.is_empty() {
                    let list: Vec<String> = filter
                        .tags
                        .iter()
                        .map(|tag| format!("'{}'", crate::lance::escape_sql_literal(tag)))
                        .collect();
                    parts.push(format!("array_has_any(tags, [{}])", list.join(", ")));
                }
                let predicate = if parts.is_empty() {
                    "true".to_string()
                } else {
                    parts.join(" AND ")
                };
                store.clear_memory_where(&predicate)
            }
            Collection::Code | Collection::Documents => Err(RetrievalError::Store(
                format!("clearing {collection:?} rows is not supported").into(),
            )),
        }
    }

    /// What the store behind `collection` records and holds, or `None` when nothing was written
    /// there yet.
    ///
    /// The dimension, model and store version are read from the dataset's own `meta.json`
    /// ([`recorded_store`]) rather than from the namespace, so an answer states what is on disk; the
    /// row count is the collection's tables: a code chunk per row, a memory note per row, and for
    /// the document store its chunk rows and its document rows.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the namespace is refused, a table cannot be counted, or the
    /// metadata is unreadable.
    pub fn stats(&self, ns: &VectorNamespace, collection: Collection) -> Result<Option<StoreStats>, RetrievalError> {
        self.check(ns)?;
        let (dir, rows) = match collection {
            Collection::Code => {
                #[cfg(feature = "code-search")]
                {
                    let Some(store) = self.code_store(ns, false)? else {
                        return Ok(None);
                    };
                    (self.code_dir(ns), store.table_rows(CODE_CHUNKS_TABLE)?)
                }
                #[cfg(not(feature = "code-search"))]
                return Err(super::collection_missing(collection, "code-search"));
            }
            Collection::Documents => {
                #[cfg(feature = "documents")]
                {
                    let Some(store) = self.docs_store(ns, false)? else {
                        return Ok(None);
                    };
                    (self.docs_dir(ns), store.rows()?)
                }
                #[cfg(not(feature = "documents"))]
                return Err(super::collection_missing(collection, "documents"));
            }
            Collection::Memory => {
                let Some(store) = self.memory_store(ns, false)? else {
                    return Ok(None);
                };
                (self.memory_dir(ns), store.table_rows(MEMORY_TABLE)?)
            }
        };
        let recorded = recorded_store(&dir)?.ok_or_else(|| {
            RetrievalError::Store(format!("no vector store has been built at {} yet", dir.display()).into())
        })?;
        Ok(Some(StoreStats {
            dim: recorded.dim,
            model: recorded.model,
            rows,
            store_version: recorded.store_version,
        }))
    }

    /// The `k` rows nearest `query` under `filter`, best first, each with the store's own distance.
    ///
    /// [`VectorBackend::nearest`] reports a score, because the trait has one number and both lanes
    /// share it, and that number cannot be turned back into a distance: the memory store's score is
    /// `1 - distance`, and `1 - (1 - d)` is not `d` in `f32`, while the document store's score is a
    /// reciprocal rank that measures nothing. The component protocol carries the distance itself
    /// (`VectorHit::distance`, ADR-0065), so a helper answers from here.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the namespace is refused, the query has another dimension, or
    /// a store cannot be read.
    pub fn rank(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        query: &[f32],
        filter: &Filter,
        k: usize,
    ) -> Result<Vec<RankedHit>, RetrievalError> {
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
                        .map(|hit| RankedHit {
                            key: RowKey(hit.chunk_id),
                            distance: Some(hit.distance),
                            updated_at: None,
                        })
                        .collect())
                }
                #[cfg(not(feature = "code-search"))]
                Err(super::collection_missing(collection, "code-search"))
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
                        .into_iter()
                        .map(|hit| RankedHit {
                            key: Self::doc_hit_key(&hit),
                            // The document store answers its hits without a distance column.
                            distance: None,
                            updated_at: None,
                        })
                        .collect())
                }
                #[cfg(not(feature = "documents"))]
                Err(super::collection_missing(collection, "documents"))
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
                    .map(|hit| RankedHit {
                        // The table stores the note key; a hit is named by the row's whole identity,
                        // as every other method here and in the in-memory backend does.
                        key: crate::vector_backend::memory_row_key(scope, visibility, owner, &hit.key),
                        distance: Some(hit.distance),
                        updated_at: Some(hit.updated_at),
                    })
                    .collect())
            }
        }
    }
}
