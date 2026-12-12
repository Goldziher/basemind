//! The `semantic` helper as the engine's [`VectorBackend`] (ADR-0065).
//!
//! Every operation is one protocol frame against the dataset directory the engine computes for the
//! workspace's group, model and dimension, so the helper opens the store the core would have opened
//! and nothing re-embeds. The mapping is mechanical: an engine row becomes a wire row (the columns
//! the trait's row carries; the store-only ones are written by the helper's own backend write), a
//! filter becomes the wire filter, and an answer becomes the trait's value.
//!
//! Scores: the wire carries the store's distance where a store measures one. The trait's score is
//! higher-is-better, and it is reconstructed exactly as [`LanceBackend`] builds it: `-distance` for
//! code, `1 - distance` for memory, and the rank reciprocal `1/(rank+1)` for documents (which
//! records no distance) and for the lexical lane.

use std::path::PathBuf;
use std::sync::Arc;

use basemind_component_protocol::{
    Request, Response, VectorClear, VectorDelete, VectorFilter, VectorHit as WireHit, VectorLexical, VectorPresent,
    VectorRow as WireRow, VectorSearch, VectorStore, VectorStoreRef, VectorUpsert, encode_vectors,
};
use basemind_engine::lance::backend::LanceBackend;
use basemind_engine::scan_retrieval::RetrievalError;
use basemind_engine::vector_backend::{
    Collection, Filter, KeySet, RowBatch, RowKey, VectorBackend, VectorCapabilities, VectorHit, VectorNamespace,
    VectorRow as EngineRow,
};
use basemind_engine::workspace_id::GroupId;

use super::host::{HostError, Supervisor};

/// A `semantic` helper serving a workspace's datasets over the component protocol.
pub struct ComponentVectorBackend {
    supervisor: Arc<Supervisor>,
    component: String,
    model: String,
    dim: u16,
    code: PathBuf,
    docs: PathBuf,
    memory: PathBuf,
}

impl ComponentVectorBackend {
    /// The backend over `group`'s stores for `namespace`, served by `component`.
    ///
    /// The directories are the engine's own, derived by its backend from the same group, model and
    /// dimension, so the helper opens exactly the dataset the core would have.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the engine cannot name the directories.
    pub fn new(
        supervisor: Arc<Supervisor>,
        component: impl Into<String>,
        group: &GroupId,
        namespace: &VectorNamespace,
    ) -> Result<Self, RetrievalError> {
        let model = namespace.model.0.clone();
        let parents = LanceBackend::for_group(group.clone(), model.clone()).paths(namespace)?;
        Ok(Self {
            supervisor,
            component: component.into(),
            code: basemind_engine::lance::store_dir(&parents.code, &model, namespace.dim),
            docs: basemind_engine::lance::store_dir(&parents.docs, &model, namespace.dim),
            memory: basemind_engine::lance::store_dir(&parents.memory, &model, namespace.dim),
            model,
            dim: namespace.dim,
        })
    }

    /// The dataset an operation addresses.
    fn store_of(&self, collection: Collection) -> VectorStoreRef {
        let (store, dir) = match collection {
            Collection::Code => (VectorStore::Code, &self.code),
            Collection::Documents => (VectorStore::Documents, &self.docs),
            Collection::Memory => (VectorStore::Memory, &self.memory),
        };
        VectorStoreRef {
            store,
            dir: dir.display().to_string(),
            model: self.model.clone(),
            dim: self.dim,
        }
    }

    /// Send `request` to the helper and return the response it names.
    fn call(&self, request: &Request, body: Vec<u8>) -> Result<Response, RetrievalError> {
        self.supervisor
            .vector(&self.component, request, body)
            .map_err(store_error)
    }
}

impl VectorBackend for ComponentVectorBackend {
    fn capabilities(&self, _ns: &VectorNamespace) -> Result<VectorCapabilities, RetrievalError> {
        Ok(VectorCapabilities {
            // The helper answers the document store's BM25 lane (protocol 8).
            lexical: true,
            // The engine's dead-key sweeps still run: the helper deletes by key.
            host_collected: false,
        })
    }

    fn upsert(&self, _ns: &VectorNamespace, collection: Collection, batch: RowBatch) -> Result<(), RetrievalError> {
        let vectors: Vec<Vec<f32>> = batch.0.iter().map(|row| row.vector.clone()).collect();
        let body = encode_vectors(&vectors);
        let rows: Vec<WireRow> = batch.0.iter().map(wire_row).collect();
        let request = Request::VectorUpsert(VectorUpsert {
            store: self.store_of(collection),
            rows,
        });
        match self.call(&request, body)? {
            Response::VectorUpserted(answer) if answer.rows as usize == batch.0.len() => Ok(()),
            Response::VectorUpserted(answer) => Err(store_error_str(format!(
                "the helper wrote {} rows for a batch of {}",
                answer.rows,
                batch.0.len()
            ))),
            other => Err(unexpected("an upsert", &other)),
        }
    }

    fn delete(
        &self,
        _ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
        filter: &Filter,
    ) -> Result<(), RetrievalError> {
        let request = Request::VectorDelete(VectorDelete {
            store: self.store_of(collection),
            keys: keys.iter().map(|key| key.0.clone()).collect(),
            filter: wire_filter(filter),
        });
        match self.call(&request, Vec::new())? {
            Response::VectorDeleted(_) => Ok(()),
            other => Err(unexpected("a delete", &other)),
        }
    }

    fn present(
        &self,
        _ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
    ) -> Result<KeySet, RetrievalError> {
        let request = Request::VectorPresent(VectorPresent {
            store: self.store_of(collection),
            keys: keys.iter().map(|key| key.0.clone()).collect(),
        });
        match self.call(&request, Vec::new())? {
            Response::VectorPresented(answer) => Ok(answer.present.into_iter().map(RowKey).collect()),
            other => Err(unexpected("a presence check", &other)),
        }
    }

    fn stamps(
        &self,
        _ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
    ) -> Result<ahash::AHashMap<RowKey, i64>, RetrievalError> {
        let request = Request::VectorStamps(basemind_component_protocol::VectorStamps {
            store: self.store_of(collection),
            keys: keys.iter().map(|key| key.0.clone()).collect(),
        });
        match self.call(&request, Vec::new())? {
            Response::VectorStamped(answer) => Ok(answer
                .stamps
                .into_iter()
                .map(|stamp| (RowKey(stamp.id), stamp.updated_at))
                .collect()),
            other => Err(unexpected("a stamp read", &other)),
        }
    }

    fn clear(&self, _ns: &VectorNamespace, collection: Collection, filter: &Filter) -> Result<(), RetrievalError> {
        let request = Request::VectorClear(VectorClear {
            store: self.store_of(collection),
            filter: wire_filter(filter),
        });
        match self.call(&request, Vec::new())? {
            Response::VectorCleared(_) => Ok(()),
            other => Err(unexpected("a clear", &other)),
        }
    }

    fn nearest(
        &self,
        _ns: &VectorNamespace,
        collection: Collection,
        query: &[f32],
        filter: &Filter,
        k: usize,
    ) -> Result<Vec<VectorHit>, RetrievalError> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let request = Request::VectorSearch(VectorSearch {
            store: self.store_of(collection),
            limit: u32::try_from(k).unwrap_or(u32::MAX),
            filter: wire_filter(filter),
        });
        match self.call(&request, encode_vectors(&[query.to_vec()]))? {
            Response::VectorSearched(answer) => answer
                .hits
                .into_iter()
                .enumerate()
                .map(|(rank, hit)| scored(collection, hit, rank))
                .collect(),
            other => Err(unexpected("a search", &other)),
        }
    }

    fn lexical(
        &self,
        _ns: &VectorNamespace,
        collection: Collection,
        text: &str,
        filter: &Filter,
        k: usize,
        fuzzy: bool,
    ) -> Result<Vec<VectorHit>, RetrievalError> {
        if k == 0 {
            return Ok(Vec::new());
        }
        let request = Request::VectorLexical(VectorLexical {
            store: self.store_of(collection),
            text: text.to_string(),
            limit: u32::try_from(k).unwrap_or(u32::MAX),
            fuzzy,
            filter: wire_filter(filter),
        });
        match self.call(&request, Vec::new())? {
            Response::VectorLexed(answer) => answer
                .hits
                .into_iter()
                .enumerate()
                .map(|(rank, hit)| scored(collection, hit, rank))
                .collect(),
            other => Err(unexpected("a lexical ranking", &other)),
        }
    }

    fn maintain(&self, _ns: &VectorNamespace) -> Result<(), RetrievalError> {
        // The helper compacts the dataset as it writes; the engine's scan-retention sweep is the
        // local store's own.
        Ok(())
    }
}

/// One engine row as the wire's row: every column the trait's row has.
fn wire_row(row: &EngineRow) -> WireRow {
    WireRow {
        id: row.key.0.clone(),
        parent: row.parent.clone(),
        path: None,
        span: Default::default(),
        text: row.text.clone(),
        metadata: basemind_component_protocol::VectorMetadata {
            ordinal: Some(row.ordinal),
            mime_type: row.mime_type.clone(),
            mime_group: row.mime_group.clone(),
            entity_categories: row.entity_categories.clone(),
            visibility: row.visibility.clone(),
            owner: row.owner.clone(),
            tags: row.tags.clone(),
            updated_at: row.updated_at,
            ..Default::default()
        },
    }
}

/// An engine filter as the wire's filter. `Filter::keys` has no wire field because the engine's own
/// LanceDB backend ignores it too (a liveness prefilter is a parents set on the wire).
fn wire_filter(filter: &Filter) -> VectorFilter {
    VectorFilter {
        parents: filter
            .parents
            .as_ref()
            .map(|parents| parents.iter().map(|key| key.0.clone()).collect()),
        scope: filter.scope.clone(),
        mime_type: filter.mime_type.clone(),
        mime_group: filter.mime_group.clone(),
        entity_category: filter.entity_category.clone(),
        visibility: filter.visibility.clone(),
        owner: filter.owner.clone(),
        tags: filter.tags.clone(),
    }
}

/// One wire hit as the trait's hit, with the store's own score convention per collection.
fn scored(collection: Collection, hit: WireHit, rank: usize) -> Result<VectorHit, RetrievalError> {
    let score = match collection {
        // The store ranks by L2 distance (lower is closer); the trait's score is higher-is-better.
        Collection::Code => -hit
            .distance
            .ok_or_else(|| store_error_str("the helper answered no code distance"))?,
        // `distance` is 1 - cosine similarity.
        Collection::Memory => {
            1.0 - hit
                .distance
                .ok_or_else(|| store_error_str("the helper answered no memory distance"))?
        }
        // Documents record no distance; the engine answers the rank reciprocal.
        Collection::Documents => 1.0 / (rank as f32 + 1.0),
    };
    Ok(VectorHit {
        key: RowKey(hit.id),
        score,
        updated_at: hit.metadata.updated_at,
    })
}

fn store_error(error: HostError) -> RetrievalError {
    RetrievalError::Store(format!("the semantic helper: {error}").into())
}

fn store_error_str(message: impl Into<String>) -> RetrievalError {
    RetrievalError::Store(message.into().into())
}

fn unexpected(doing: &str, response: &Response) -> RetrievalError {
    store_error_str(format!("the semantic helper answered {response:?} to {doing}"))
}

#[cfg(test)]
#[path = "vector_tests.rs"]
mod tests;
