//! The backend-neutral vector store (ADR-0028, ADR-0029): one trait over the three vector
//! collections (code chunks, document chunks, memory) in which no signature names a `Store`, a
//! `Config`, a path or SQL text. A backend is addressed by a [`VectorNamespace`] the host supplies,
//! rows are keyed by content ([`RowKey`]), and filters are the typed [`Filter`], which each backend
//! translates into its own query language.
//!
//! The Lance implementation and the engine's queries through this trait follow; the in-memory
//! backend in [`crate::vector_backend_memory`] is the reference the others are compared with.

use std::collections::HashSet;

use ahash::AHashMap;

use crate::scan_retrieval::RetrievalError;

/// The identity of an embedding model that stored vectors carry ([`crate::scan_retrieval::Embedder::model_id`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModelId(pub String);

/// The rows one caller sees: a host-chosen `partition`, the `model` that embedded them and the
/// vector length `dim`. Two namespaces of one backend never see each other's rows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VectorNamespace {
    /// The unit a host partitions by: the repository group by default, or an owner or project.
    pub partition: String,
    /// The embedding model of every vector in the namespace.
    pub model: ModelId,
    /// Vector length of the namespace's model.
    pub dim: u16,
}

/// One of the three vector collections of a namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Collection {
    /// Code chunks, written and swept by content (`cck`): a [`VectorRow::parent`] is the content
    /// hash, and a row's own key is its chunk id, which is what [`VectorBackend::nearest`] names.
    Code,
    /// Document chunks, keyed by document (`doc_key`) and chunk: a row's key is its
    /// [`doc_row_key`](crate::vector_backend::doc_row_key), its parent the document key. The first
    /// write of a document carries its complete chunk set (it is what sets the metadata row);
    /// later batches may replace individual chunks, which leave that metadata alone.
    Documents,
    /// Memory notes.
    Memory,
}

/// The key of a row within its parent ([`VectorRow::parent`]): writes are idempotent by key, so two
/// hosts that embed the same content converge.
///
/// A memory row's key is its note's whole identity — scope, visibility, owner and note key, joined
/// by [`memory_row_key`] — because a note key alone is unique only inside that identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct RowKey(pub String);

/// The key of a memory row: its note's whole identity `(scope, visibility, owner, key)`, joined
/// with the unit separator. The note key comes last and may itself contain the separator.
#[must_use]
pub fn memory_row_key(scope: &str, visibility: &str, owner: &str, key: &str) -> RowKey {
    RowKey(format!("{scope}\u{1}{visibility}\u{1}{owner}\u{1}{key}"))
}

/// The note key a memory row key names: everything after the third separator, or the whole key when
/// it is not an identity ([`memory_row_key`] was not used).
#[must_use]
pub fn memory_note_key(key: &RowKey) -> &str {
    memory_identity(&key.0).map_or(&key.0, |(_, _, _, note)| note)
}

/// The `(scope, visibility, owner, note key)` a memory row key names, when it is an identity.
#[must_use]
pub fn memory_identity(key: &str) -> Option<(&str, &str, &str, &str)> {
    let mut parts = key.splitn(4, '\u{1}');
    Some((parts.next()?, parts.next()?, parts.next()?, parts.next()?))
}

/// The key of a document chunk row: its document key and chunk ordinal, joined with the unit
/// separator. [`doc_row_key_parts`] reverses it; every writer and reader of [`Collection::Documents`]
/// uses this shape, so a host must too.
#[must_use]
pub fn doc_row_key(doc_key: &str, ordinal: u32) -> RowKey {
    RowKey(format!("{doc_key}\u{1}{ordinal}"))
}

/// The `(document key, chunk ordinal)` a [`doc_row_key`] names.
#[must_use]
pub fn doc_row_key_parts(key: &RowKey) -> Option<(&str, u32)> {
    let (doc, ordinal) = key.0.rsplit_once('\u{1}')?;
    Some((doc, ordinal.parse().ok()?))
}

/// A set of row keys.
pub type KeySet = HashSet<RowKey>;

/// One stored row: its vector, the text a lexical lane searches, and the attributes a [`Filter`]
/// tests.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VectorRow {
    /// The row's key within its parent: a code chunk's id, a document chunk's key and ordinal, or a
    /// memory note's whole identity ([`memory_row_key`], distinct from the note key alone).
    pub key: RowKey,
    /// The key of the thing the row belongs to, when that is not the row itself: a code chunk's
    /// content hash, a document chunk's document key, a memory row's scope. `Filter::parents`
    /// selects on it.
    pub parent: Option<String>,
    /// The row's position inside its parent (a document chunk's ordinal); `0` when it has none.
    pub ordinal: u32,
    /// The embedding, of the namespace's `dim`.
    pub vector: Vec<f32>,
    /// The text the lexical lane matches; empty for a row with none.
    pub text: String,
    /// Microseconds since the epoch of the write a memory row was embedded from.
    pub updated_at: Option<i64>,
    /// The document's MIME type.
    pub mime_type: Option<String>,
    /// The MIME group of the document ("pdf", "office", ...).
    pub mime_group: Option<String>,
    /// The categories of the entities the row names.
    pub entity_categories: Vec<String>,
    /// A memory note's visibility.
    pub visibility: Option<String>,
    /// A memory note's owner.
    pub owner: Option<String>,
    /// A memory note's tags.
    pub tags: Vec<String>,
}

impl VectorRow {
    /// A row with `key` and `vector` and no text or attributes.
    #[must_use]
    pub fn new(key: impl Into<String>, vector: Vec<f32>) -> Self {
        Self {
            key: RowKey(key.into()),
            vector,
            ..Self::default()
        }
    }
}

/// The rows of one write.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RowBatch(pub Vec<VectorRow>);

/// A typed predicate over rows: every field set must hold. Backends translate it; no SQL text
/// crosses the trait.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Filter {
    /// Only these rows (the live-content pre-filter); `None` leaves the rows unrestricted.
    pub keys: Option<KeySet>,
    /// Only the rows whose [`VectorRow::parent`] is in this set; `None` leaves them unrestricted.
    pub parents: Option<KeySet>,
    /// A memory note's scope, which is the row's [`VectorRow::parent`].
    pub scope: Option<String>,
    /// The document's MIME type.
    pub mime_type: Option<String>,
    /// The document's MIME group.
    pub mime_group: Option<String>,
    /// A category the row's entities include.
    pub entity_category: Option<String>,
    /// A memory note's visibility.
    pub visibility: Option<String>,
    /// A memory note's owner.
    pub owner: Option<String>,
    /// Tags of which the row holds at least one; empty leaves the rows unrestricted.
    pub tags: Vec<String>,
}

impl Filter {
    /// Whether `row` passes every field that is set.
    #[must_use]
    pub fn matches(&self, row: &VectorRow) -> bool {
        self.keys.as_ref().is_none_or(|keys| keys.contains(&row.key))
            && self.parents.as_ref().is_none_or(|parents| {
                row.parent
                    .as_ref()
                    .is_some_and(|parent| parents.contains(&RowKey(parent.clone())))
            })
            && (self.scope.is_none() || self.scope == row.parent)
            && (self.mime_type.is_none() || self.mime_type == row.mime_type)
            && (self.mime_group.is_none() || self.mime_group == row.mime_group)
            && self
                .entity_category
                .as_ref()
                .is_none_or(|category| row.entity_categories.contains(category))
            && (self.visibility.is_none() || self.visibility == row.visibility)
            && (self.owner.is_none() || self.owner == row.owner)
            && (self.tags.is_empty() || self.tags.iter().any(|tag| row.tags.contains(tag)))
    }
}

/// A row a query found.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorHit {
    /// The row's locator: a code chunk's id, a document chunk's key and ordinal, or a memory row's
    /// key ([`memory_row_key`], which [`memory_note_key`] turns back into the note key).
    pub key: RowKey,
    /// How well it matched; higher is better in both lanes.
    pub score: f32,
    /// The write a memory row was embedded from, when the row carries one.
    pub updated_at: Option<i64>,
}

/// What a backend offers for a namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VectorCapabilities {
    /// Whether [`VectorBackend::lexical`] exists. A backend without it makes `docs_search` serve its
    /// lexical lane from the index postings, or report the lane as unavailable.
    pub lexical: bool,
    /// Whether the host collects dead rows itself: the engine's sweeps stay off.
    pub host_collected: bool,
}

/// The vector store behind the engine's searches and a scan's writes.
pub trait VectorBackend: Send + Sync {
    /// What this backend offers for `ns`.
    fn capabilities(&self, ns: &VectorNamespace) -> Result<VectorCapabilities, RetrievalError>;

    /// Write `rows`, replacing the rows of the same keys.
    fn upsert(&self, ns: &VectorNamespace, collection: Collection, rows: RowBatch) -> Result<(), RetrievalError>;

    /// Remove the rows of `keys`; a key with no row is not an error. `filter` names the attributes a
    /// collection needs beyond the key to locate a row: a memory note's scope, visibility and owner,
    /// which the namespace alone does not carry.
    fn delete(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
        filter: &Filter,
    ) -> Result<(), RetrievalError>;

    /// The subset of `keys` that has a row.
    fn present(&self, ns: &VectorNamespace, collection: Collection, keys: &[RowKey]) -> Result<KeySet, RetrievalError>;

    /// The `updated_at` each of `keys` that has a row was embedded from; a key with no row is
    /// absent from the map. The memory store uses it to find notes whose row is missing or behind
    /// their write; code and document backends may answer with an empty map.
    fn stamps(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        keys: &[RowKey],
    ) -> Result<AHashMap<RowKey, i64>, RetrievalError>;

    /// Remove every row of `collection` passing `filter`. The memory clear uses it: a host owns its
    /// rows, so there is no directory to purge. A backend that cannot clear a collection fails
    /// rather than answering success.
    fn clear(&self, ns: &VectorNamespace, collection: Collection, filter: &Filter) -> Result<(), RetrievalError>;

    /// The `k` rows passing `filter` whose vectors are nearest `query`, best first.
    fn nearest(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        query: &[f32],
        filter: &Filter,
        k: usize,
    ) -> Result<Vec<VectorHit>, RetrievalError>;

    /// The `k` rows passing `filter` that best match `text`, best first; `fuzzy` also matches a
    /// term inside a longer word. Optional: [`VectorBackend::capabilities`] says whether it exists.
    fn lexical(
        &self,
        ns: &VectorNamespace,
        collection: Collection,
        text: &str,
        filter: &Filter,
        k: usize,
        fuzzy: bool,
    ) -> Result<Vec<VectorHit>, RetrievalError>;

    /// Compact and prune the namespace after a scan's writes.
    fn maintain(&self, ns: &VectorNamespace) -> Result<(), RetrievalError>;
}

/// Delete `dead`, the keys the engine itself saw die, unless the backend leaves collection to the
/// host (`host_collected`). A store shared by several hosts has a live set that is not the whole
/// truth, so a sweep never deletes keys it did not see die. Returns how many keys it deleted.
pub fn sweep_dead(
    backend: &dyn VectorBackend,
    ns: &VectorNamespace,
    collection: Collection,
    dead: &[RowKey],
) -> Result<usize, RetrievalError> {
    if dead.is_empty() || backend.capabilities(ns)?.host_collected {
        return Ok(0);
    }
    backend.delete(ns, collection, dead, &Filter::default())?;
    Ok(dead.len())
}
