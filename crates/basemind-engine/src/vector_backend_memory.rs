//! An in-memory [`VectorBackend`] for parity tests and hosts that keep no vectors on disk. Nearest
//! is exact cosine similarity, lexical counts matching terms, and ties break by key, so a result is
//! deterministic.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use crate::scan_retrieval::RetrievalError;
use crate::vector_backend::{
    Collection, Filter, KeySet, RowBatch, RowKey, VectorBackend, VectorCapabilities, VectorHit, VectorNamespace,
    VectorRow,
};

type Rows = BTreeMap<RowKey, VectorRow>;

/// The most `(collection, key)` entries `deleted`/`upserted` retain: the histories are for a host
/// that echoes its writes and for the parity tests, not an unbounded audit log.
const HISTORY_CAP: usize = 4_096;

/// Append to a history, dropping the oldest entries past [`HISTORY_CAP`].
fn record(history: &Mutex<Vec<(Collection, RowKey)>>, entries: impl IntoIterator<Item = (Collection, RowKey)>) {
    let mut held = history.lock().unwrap_or_else(PoisonError::into_inner);
    held.extend(entries);
    if held.len() > HISTORY_CAP {
        let excess = held.len() - HISTORY_CAP;
        held.drain(..excess);
    }
}

/// Rows held in memory, one table per namespace and collection.
#[derive(Debug, Default)]
pub struct MemoryBackend {
    tables: Mutex<HashMap<(VectorNamespace, Collection), Rows>>,
    capabilities: VectorCapabilities,
    deleted: Mutex<Vec<(Collection, RowKey)>>,
    upserted: Mutex<Vec<(Collection, RowKey)>>,
}

impl MemoryBackend {
    /// An empty backend with a lexical lane and engine-run sweeps.
    #[must_use]
    pub fn new() -> Self {
        Self {
            capabilities: VectorCapabilities {
                lexical: true,
                host_collected: false,
            },
            ..Self::default()
        }
    }

    /// The same backend reporting `capabilities`.
    #[must_use]
    pub fn with_capabilities(mut self, capabilities: VectorCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Every `(collection, key)` passed to [`VectorBackend::delete`], in call order.
    #[must_use]
    pub fn deleted(&self) -> Vec<(Collection, RowKey)> {
        self.deleted.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Every `(collection, key)` written by [`VectorBackend::upsert`], in call order. A host that
    /// echoes its own writes reads this; the scan's parity tests count a pass's writes with it.
    #[must_use]
    pub fn upserted(&self) -> Vec<(Collection, RowKey)> {
        self.upserted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The rows of one table; the parity tests compare what a scan wrote with its sidecar.
    #[cfg(test)]
    #[cfg_attr(
        not(feature = "code-search"),
        allow(dead_code, reason = "read by the parity tests, which need the code-search lane")
    )]
    pub(crate) fn rows(&self, ns: &VectorNamespace, collection: Collection) -> Vec<VectorRow> {
        self.with_rows(ns, collection, |table| table.values().cloned().collect())
    }

    fn with_rows<T>(&self, ns: &VectorNamespace, collection: Collection, work: impl FnOnce(&mut Rows) -> T) -> T {
        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        work(tables.entry((ns.clone(), collection)).or_default())
    }
}

fn ranked(mut scored: Vec<VectorHit>, k: usize) -> Vec<VectorHit> {
    scored.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    scored.truncate(k);
    scored
}

/// Cosine similarity, accumulated in `f64` so a large component cannot overflow the squared norm.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f64 = a.iter().zip(b).map(|(x, y)| f64::from(*x) * f64::from(*y)).sum();
    let norm = |v: &[f32]| v.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
    let denominator = norm(a) * norm(b);
    if denominator == 0.0 {
        0.0
    } else {
        (dot / denominator) as f32
    }
}

/// The lowercase alphanumeric words of `text`: the boundaries rows and queries are both split on.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

fn term_matches(row_text: &str, term: &str, fuzzy: bool) -> usize {
    words(row_text)
        .filter(|word| if fuzzy { word.contains(term) } else { word == term })
        .count()
}

impl VectorBackend for MemoryBackend {
    fn capabilities(&self, _ns: &VectorNamespace) -> Result<VectorCapabilities, RetrievalError> {
        Ok(self.capabilities)
    }

    fn upsert(&self, ns: &VectorNamespace, collection: Collection, rows: RowBatch) -> Result<(), RetrievalError> {
        if let Some(row) = rows.0.iter().find(|row| row.vector.len() != usize::from(ns.dim)) {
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
        let keys: Vec<RowKey> = rows.0.iter().map(|row| row.key.clone()).collect();
        self.with_rows(ns, collection, |table| {
            for row in rows.0 {
                table.insert(row.key.clone(), row);
            }
        });
        record(&self.upserted, keys.into_iter().map(|key| (collection, key)));
        Ok(())
    }

    fn delete(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
        filter: &Filter,
    ) -> Result<(), RetrievalError> {
        self.with_rows(ns, collection, |table| match collection {
            // A document's key names its chunks' parent, not their row keys: dropping the document
            // drops every chunk row that names it (the Lance document store deletes the same way).
            Collection::Documents => {
                let dying: ahash::AHashSet<&str> = keys.iter().map(|key| key.0.as_str()).collect();
                table.retain(|key, row| {
                    !dying.contains(key.0.as_str())
                        && !row
                            .parent
                            .as_deref()
                            .is_some_and(|parent| dying.contains(parent))
                });
            }
            // A memory row is located by its whole identity and by the filter's scope,
            // visibility and owner: a call that names another tier must not remove this row.
            Collection::Memory => {
                for key in keys {
                    if table.get(key).is_some_and(|row| filter.matches(row)) {
                        table.remove(key);
                    }
                }
            }
            // A code sweep names content hashes, which are the rows' parent, not their chunk ids.
            Collection::Code => {
                let dying: ahash::AHashSet<&str> = keys.iter().map(|key| key.0.as_str()).collect();
                table.retain(|key, row| {
                    !dying.contains(key.0.as_str())
                        && !row.parent.as_deref().is_some_and(|parent| dying.contains(parent))
                });
            }
        });
        record(&self.deleted, keys.iter().map(|key| (collection, key.clone())));
        Ok(())
    }

    fn present(&self, ns: &VectorNamespace, collection: Collection, keys: &[RowKey]) -> Result<KeySet, RetrievalError> {
        Ok(self.with_rows(ns, collection, |table| match collection {
            // A document is held under its doc key, which is its chunks' parent, not their row key
            // (the Lance document store answers the same question this way). One pass over the rows,
            // so asking about every live document stays linear in the scan.
            Collection::Documents => {
                let parents: ahash::AHashSet<&str> = table
                    .values()
                    .filter_map(|row| row.parent.as_deref())
                    .collect();
                keys.iter()
                    .filter(|key| parents.contains(key.0.as_str()))
                    .cloned()
                    .collect()
            }
            Collection::Code | Collection::Memory => keys
                .iter()
                .filter(|key| table.contains_key(*key))
                .cloned()
                .collect(),
        }))
    }

    fn stamps(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
    ) -> Result<ahash::AHashMap<RowKey, i64>, RetrievalError> {
        Ok(self.with_rows(ns, collection, |table| {
            keys.iter()
                .filter_map(|key| {
                    table
                        .get(key)
                        .and_then(|row| row.updated_at)
                        .map(|updated_at| (key.clone(), updated_at))
                })
                .collect()
        }))
    }

    fn clear(&self, ns: &VectorNamespace, collection: Collection, filter: &Filter) -> Result<(), RetrievalError> {
        self.with_rows(ns, collection, |table| table.retain(|_, row| !filter.matches(row)));
        Ok(())
    }

    fn nearest(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        query: &[f32],
        filter: &Filter,
        k: usize,
    ) -> Result<Vec<VectorHit>, RetrievalError> {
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
        Ok(self.with_rows(ns, collection, |table| {
            let scored = table
                .values()
                .filter(|row| filter.matches(row))
                .map(|row| VectorHit {
                    key: row.key.clone(),
                    score: cosine(query, &row.vector),
                    updated_at: row.updated_at,
                })
                .collect();
            ranked(scored, k)
        }))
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
        if !self.capabilities.lexical {
            return Err(RetrievalError::Store("this backend has no lexical lane".into()));
        }
        let terms: Vec<String> = words(text).collect();
        Ok(self.with_rows(ns, collection, |table| {
            let scored = table
                .values()
                .filter(|row| filter.matches(row))
                .filter_map(|row| {
                    let matched: usize = terms.iter().map(|term| term_matches(&row.text, term, fuzzy)).sum();
                    (matched > 0).then(|| VectorHit {
                        key: row.key.clone(),
                        score: f32::from(u16::try_from(matched).unwrap_or(u16::MAX)),
                        updated_at: row.updated_at,
                    })
                })
                .collect();
            ranked(scored, k)
        }))
    }

    fn maintain(&self, _ns: &VectorNamespace) -> Result<(), RetrievalError> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "vector_backend_memory_tests.rs"]
mod tests;
