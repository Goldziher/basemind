//! The vector-store operations a `semantic` helper answers (protocol 8, ADR-0065).
//!
//! Eight operations carry the engine's whole `VectorBackend` trait, because the core selects the
//! helper as its backend and every method is load-bearing: [`VectorUpsert`] replaces rows,
//! [`VectorSearch`] ranks them, [`VectorDelete`] removes them by key, [`VectorStats`] reports the
//! dataset, [`VectorPresent`] answers which keys already have a row (the documents scan's
//! re-embed decision), [`VectorStamps`] answers the write each memory row was embedded from (the
//! memory store's missing-or-behind check), [`VectorClear`] purges the memory group, and
//! [`VectorLexical`] ranks the document store's lexical (BM25) lane. The trait's `maintain` needs
//! no operation — a helper compacts on its own writes.
//!
//! The helper owns the Lance datasets and the core never holds a Lance type: an operation names the
//! dataset by the directory the core computes today ([`VectorStoreRef::dir`]), so an existing index
//! opens unchanged and nothing re-embeds. The row envelopes mirror the engine's own
//! row and hit shapes field for field, so the core maps an answer without loss and the helper keeps
//! no vocabulary of its own.
//!
//! Vectors travel in the frame body rather than the header. A header is a MessagePack map, which
//! costs a name and a float per coordinate; a batch of vectors is the bulk of the call, and the body
//! is where the existing transport already puts a file's bytes. Each row's header fields say what
//! it is, and its `dim` little-endian `f32`s sit at the row's position in the body, so the body is
//! exactly `rows × dim × 4` bytes. [`VectorUpsert::body_len`] and [`VectorSearch::body_len`] state
//! the length the header declares and refuse a batch at or over the frame cap;
//! [`VectorUpsert::vectors`] and [`VectorSearch::query`] refuse a body that is short, overrunning,
//! or accompanied by a zero dimension. A refused body is never a partial write: the helper
//! validates before it touches the dataset.

use serde::{Deserialize, Serialize};

use crate::sidecar::MAX_PAYLOAD;

/// Which dataset an operation addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VectorStore {
    /// The code-chunk dataset (`code_chunks`): rows keyed by content hash, chunks by id.
    Code,
    /// The memory-note dataset (`memory`): rows keyed by note identity.
    Memory,
    /// The document-chunk dataset (`doc_chunks`, with its `docs` metadata rows).
    Documents,
}

/// The dataset one operation addresses, opened in place by the helper.
///
/// The directory is the one the core already uses, so a dataset written by an earlier release opens
/// without a migration: `lance::code_store_dir_of` for [`VectorStore::Code`] /
/// [`VectorStore::Memory`] and `lance::docs::group_store_dir_of` for [`VectorStore::Documents`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorStoreRef {
    /// The dataset the operation addresses.
    pub store: VectorStore,
    /// The dataset's absolute directory on this machine. The helper runs on the same host as the
    /// daemon, so the path needs no translation, and a relative path is refused.
    pub dir: String,
    /// The embedding model every vector in the dataset belongs to, as `model_key` names it. A
    /// helper that opens a dataset recorded for another model refuses instead of mixing spaces.
    pub model: String,
    /// The length of every vector in the dataset. A row or query vector of another length is
    /// refused, never truncated or padded.
    pub dim: u16,
}

/// One row of a [`VectorUpsert`].
///
/// The fields mirror the engine's row types (`lance::CodeRow`, `lance::DocChunkRow` and
/// `lance::MemoryRow`) so a helper writes what the core would have written: every field is
/// present, and the ones a store does not use are `None` or empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorRow {
    /// The row's key as the engine names it: a code chunk id, a document row key
    /// (`doc_key` and ordinal joined with U+0001), or a memory row key (`scope`, visibility,
    /// owner and note key joined with U+0001).
    pub id: String,
    /// The thing the row belongs to: a code chunk's content hash, a document chunk's `doc_key`
    /// (which is also part of [`id`](Self::id)), or a memory row's scope. `None` for a row that is
    /// its own parent; stores that sweep by parent default it to `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The repository-relative path the row's content came from, when the caller has one: a code
    /// chunk names its file. None for a memory row, and for a document chunk, whose store keys rows
    /// by content rather than path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The row's span in its source file.
    #[serde(default)]
    pub span: VectorSpan,
    /// The text the lexical lane searches: the chunk's text, empty for a memory row (whose note
    /// text stays in the note itself).
    #[serde(default)]
    pub text: String,
    /// The row's remaining columns, which differ per store.
    #[serde(default)]
    pub metadata: VectorMetadata,
}

/// The span a row or hit covers in its source file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorSpan {
    /// First byte the row covers, 0 when it has none.
    #[serde(default)]
    pub byte_start: u32,
    /// End byte (exclusive), 0 when it has none.
    #[serde(default)]
    pub byte_end: u32,
    /// First source line, 1-based; `None` for a store that records no lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    /// Last source line, 1-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
}

/// The store-specific columns of a row or hit.
///
/// One struct rather than one per store: the three datasets share most of their columns, the
/// operation's [`VectorStore`] says which apply, and a non-Rust implementer reads one shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorMetadata {
    /// A code chunk's symbol name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// A code chunk's symbol kind, as the index recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// A code chunk's language id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// A document chunk's ordinal inside its document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u32>,
    /// A document's MIME type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// A document's coarse MIME group (`pdf`, `markdown`, `office`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_group: Option<String>,
    /// A document chunk's kind (`heading`, `table_like`, `code_block`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_kind: Option<String>,
    /// First page a document chunk covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    /// Last page a document chunk covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
    /// A document chunk's heading trail, outermost first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// The entity categories a document chunk names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entity_categories: Vec<String>,
    /// A document's title, written to the store's metadata row with the document's first chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A document's keywords, lower-cased whole words, written with its first chunk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// The dependency a document documents, written with its first chunk (ADR-0049).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// That dependency's version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_version: Option<String>,
    /// A memory note's tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// A memory note's visibility: `group` or `individual`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// A memory note's owner (agent id), empty for the group tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// When a memory note was created, microseconds since the unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// The write of the note this row was embedded from, microseconds since the unix epoch. A row
    /// whose stamp differs from the note's own was left behind by a newer write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

/// A typed predicate over the rows a [`VectorSearch`] may rank or a [`VectorDelete`] may address.
///
/// The fields mirror the engine's `vector_backend::Filter`: every one that is set must hold, and
/// the ones a store does not test are left `None`. `parents` is the core's current-view filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorFilter {
    /// Only the rows whose parent is in this set: the content hashes a code view holds or the
    /// document keys it can see. `None` leaves parents unrestricted, and `Some([])` names nothing,
    /// which ranks nothing rather than falling back to every row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parents: Option<Vec<String>>,
    /// A memory note's scope, which is also the row's parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// A document's MIME type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// A document's coarse MIME group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_group: Option<String>,
    /// A category a document chunk's entities include.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_category: Option<String>,
    /// A memory note's visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// A memory note's owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Tags of which a memory row holds at least one; empty leaves the rows unrestricted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Write a batch of vector rows, replacing the rows of the same keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorUpsert {
    /// The dataset the rows belong to.
    pub store: VectorStoreRef,
    /// The rows, in body order: row `i`'s vector follows the `dim` vectors before it.
    pub rows: Vec<VectorRow>,
}

/// The rows one [`VectorUpsert`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorUpsertResult {
    /// How many rows the store holds from this batch, after replacing the rows of the same keys.
    pub rows: u32,
}

/// Rank the rows of a dataset by their distance from one query vector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorSearch {
    /// The dataset to rank.
    pub store: VectorStoreRef,
    /// The most hits to answer. `0` is a well-formed search with no hits.
    pub limit: u32,
    /// Which rows may be ranked; the core's current-view filter is [`VectorFilter::parents`].
    #[serde(default)]
    pub filter: VectorFilter,
}

/// The hits of one [`VectorSearch`], best-first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorSearchResult {
    /// The nearest rows, closest first.
    pub hits: Vec<VectorHit>,
}

/// Rank the rows of a dataset by their lexical (BM25) match to one text.
///
/// The whole question is in the header, so the body is empty and a non-empty one is refused. Only
/// the document store has a lexical lane; the code and memory stores answer an empty list, exactly
/// as the engine's own `VectorBackend::lexical` does, so a helper backend produces the same ranking
/// the core's does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorLexical {
    /// The dataset to rank.
    pub store: VectorStoreRef,
    /// The text to match.
    pub text: String,
    /// The most hits to answer. `0` is a well-formed request with no hits.
    pub limit: u32,
    /// Whether the document store's full-text query allows one edit per term (a fuzzy match); the
    /// code and memory lanes ignore it.
    #[serde(default)]
    pub fuzzy: bool,
    /// Which rows may be ranked; the core's current-view filter is [`VectorFilter::parents`].
    #[serde(default)]
    pub filter: VectorFilter,
}

/// The hits of one [`VectorLexical`], best first.
///
/// Order *is* the ranking: the store's score is a rank reciprocal (`1 / (rank + 1)`), which the core
/// reconstructs from the position, so the wire hits carry no [`distance`](VectorHit::distance).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorLexed {
    /// The matching rows, best match first.
    pub hits: Vec<VectorHit>,
}

/// One row a [`VectorSearch`] found: a pointer, not a body, except where the store records text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorHit {
    /// The row's key: the same identity [`VectorRow::id`] names.
    pub id: String,
    /// The row's parent: a code chunk's content hash, a document chunk's `doc_key`, or a memory
    /// row's scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The path the row came from, when the store records one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The span the row covers.
    #[serde(default)]
    pub span: VectorSpan,
    /// The chunk's text when the store records it (documents do, code chunks do not: a hit is a
    /// pointer, and the core hydrates it from the code map), `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The row's remaining columns.
    #[serde(default)]
    pub metadata: VectorMetadata,
    /// The metric's distance from the query (L2, lower is closer), matching the engine's
    /// `CodeChunkHit::distance` and `MemoryHit::distance`. `None` for a store that answers a
    /// ranking without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
}

/// Remove rows by the keys their store deletes by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorDelete {
    /// The dataset to remove from.
    pub store: VectorStoreRef,
    /// The keys, whose meaning the store decides: a code chunk's content hash (every chunk row of
    /// that content), a document's `doc_key`, or a memory row's key (`scope`, visibility, owner and
    /// note key joined with U+0001). A key with no row is not an error.
    pub keys: Vec<String>,
    /// The attributes a store needs beyond the key to locate a row: a memory note's scope,
    /// visibility and owner. The other stores ignore it.
    #[serde(default)]
    pub filter: VectorFilter,
}

/// What one [`VectorDelete`] removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorDeleteResult {
    /// How many rows the delete removed.
    pub deleted: u64,
}

/// Report a dataset's recorded state without ranking or writing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorStats {
    /// The dataset to describe.
    pub store: VectorStoreRef,
}

/// The state one [`VectorStats`] found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorStatsResult {
    /// The vector length the dataset records.
    pub dim: u16,
    /// The embedding model the dataset records.
    pub model: String,
    /// How many rows the dataset holds across its tables.
    pub rows: u64,
    /// The dataset's recorded store version: its `meta.json` `schema_ver`, which the engine calls
    /// `VECTOR_STORE_VER`. A helper that reads an older format answers it and says so; one asked for
    /// a newer format refuses, naming the version.
    pub store_version: u32,
}

/// Ask which of `keys` the dataset holds a row for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorPresent {
    /// The dataset to ask.
    pub store: VectorStoreRef,
    /// The keys to look for, meaning what [`VectorDelete::keys`] names: a code chunk's content
    /// hash (the code store records that as the row's parent), a document's `doc_key`, or a memory
    /// row's key. A key with no row is not an error.
    pub keys: Vec<String>,
}

/// The keys of one [`VectorPresent`] that have a row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorPresented {
    /// The subset of the request's keys that has a row, in request order, each key once: the
    /// request's order is what a caller zips the answer against. A dataset that was never written
    /// answers an empty list rather than failing — nothing is stored is a truthful answer.
    pub present: Vec<String>,
}

/// Ask the write each of `keys` that has a row was embedded from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorStamps {
    /// The dataset to ask.
    pub store: VectorStoreRef,
    /// The keys to look for, as [`VectorPresent::keys`] names them.
    pub keys: Vec<String>,
}

/// One key of a [`VectorStamps`] that has a row, with the write it was embedded from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorStamp {
    /// The row's key, as [`VectorRow::id`] names it.
    pub id: String,
    /// Microseconds since the unix epoch of the write the row was embedded from.
    pub updated_at: i64,
}

/// The stamps of the keys that have a row.
///
/// A list rather than a map, so a non-Rust implementer reads one shape: an array of pairs is the
/// same document in every language, where a map keyed by a string containing U+0001 is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorStamped {
    /// One entry per key with a row, in request order, each key once. A key with no row is absent
    /// rather than stamped 0: zero would read as a write at the unix epoch, which is the wrong
    /// answer to "is this row behind its note".
    pub stamps: Vec<VectorStamp>,
}

/// Remove every row of a dataset passing `filter`.
///
/// This is the memory group purge: the rows go, the dataset stays. A code or document store
/// refuses it, as the engine's own `VectorBackend::clear` does, rather than widening the request
/// to something it can delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorClear {
    /// The dataset to remove from.
    pub store: VectorStoreRef,
    /// Which rows go; every field that is set must hold. An unset filter clears the whole
    /// collection, which is the group purge.
    #[serde(default)]
    pub filter: VectorFilter,
}

/// What one [`VectorClear`] removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VectorCleared {
    /// How many rows the store reported deleting. The store's own delete result is the count; a
    /// helper that cannot read one must fail rather than answer a guessed number.
    pub deleted: u64,
}

/// A vector body that does not match what its header declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VectorBodyError {
    /// The store declares no dimensions, so no row can have a vector.
    #[error("the store declares 0 dimensions")]
    ZeroDimension,
    /// The declared length does not fit the address space.
    #[error("the batch's declared vector bytes overflow")]
    Overflow,
    /// The body is at or over the frame cap, which the header's length prefix cannot carry.
    #[error("vector body is {bytes} bytes, at or over the {cap}-byte frame cap")]
    TooLarge {
        /// The declared body length.
        bytes: usize,
        /// The cap ([`MAX_PAYLOAD`]).
        cap: usize,
    },
    /// The body is shorter than the header declares.
    #[error("vector body is {actual} bytes, the header declares {declared}")]
    Short {
        /// The length the header declares.
        declared: usize,
        /// The length the call carried.
        actual: usize,
    },
    /// The body is longer than the header declares.
    #[error("vector body is {actual} bytes, over the {declared} the header declares")]
    Long {
        /// The length the header declares.
        declared: usize,
        /// The length the call carried.
        actual: usize,
    },
}

/// The length a body of `count` vectors of `dim` `f32`s declares, refusing a zero dimension, an
/// overflow, and a body that cannot fit one frame.
fn declared_len(count: usize, dim: u16) -> Result<usize, VectorBodyError> {
    if dim == 0 {
        return Err(VectorBodyError::ZeroDimension);
    }
    let bytes = count
        .checked_mul(usize::from(dim))
        .and_then(|bytes| bytes.checked_mul(std::mem::size_of::<f32>()))
        .ok_or(VectorBodyError::Overflow)?;
    // At or over the cap, not over: `pack_call` prefixes the header's length and the header itself
    // to the body, so a body filling the cap can never travel.
    if bytes >= MAX_PAYLOAD {
        return Err(VectorBodyError::TooLarge {
            bytes,
            cap: MAX_PAYLOAD,
        });
    }
    Ok(bytes)
}

/// Split `body` into `count` vectors of `dim` little-endian `f32`s, refusing anything but exactly
/// the declared length.
fn split_vectors(body: &[u8], count: usize, dim: u16) -> Result<Vec<Vec<f32>>, VectorBodyError> {
    let declared = declared_len(count, dim)?;
    match body.len().cmp(&declared) {
        std::cmp::Ordering::Less => {
            return Err(VectorBodyError::Short {
                declared,
                actual: body.len(),
            });
        }
        std::cmp::Ordering::Greater => {
            return Err(VectorBodyError::Long {
                declared,
                actual: body.len(),
            });
        }
        std::cmp::Ordering::Equal => {}
    }
    let mut vectors = Vec::with_capacity(count);
    for chunk in body.chunks_exact(usize::from(dim) * std::mem::size_of::<f32>()) {
        // The outer chunk is exactly `dim` coordinates, so `as_chunks` leaves no remainder.
        let (coordinates, _) = chunk.as_chunks::<4>();
        vectors.push(coordinates.iter().map(|bytes| f32::from_le_bytes(*bytes)).collect());
    }
    Ok(vectors)
}

impl VectorUpsert {
    /// The exact body length this batch declares: one `dim`-byte vector per row, refusing a batch at
    /// or over the frame cap before any caller builds the bytes.
    ///
    /// # Errors
    ///
    /// [`VectorBodyError`] for a zero dimension, an overflow, or a batch at or over [`MAX_PAYLOAD`].
    pub fn body_len(&self) -> Result<usize, VectorBodyError> {
        declared_len(self.rows.len(), self.store.dim)
    }

    /// The batch's vectors, one per row in request order.
    ///
    /// # Errors
    ///
    /// [`VectorBodyError::Short`] or [`VectorBodyError::Long`] when `body` is not exactly
    /// [`body_len`](Self::body_len) bytes; the other [`VectorBodyError`] variants from
    /// [`body_len`](Self::body_len).
    pub fn vectors(&self, body: &[u8]) -> Result<Vec<Vec<f32>>, VectorBodyError> {
        split_vectors(body, self.rows.len(), self.store.dim)
    }
}

impl VectorSearch {
    /// The exact body length this search declares: one vector of `dim` `f32`s.
    ///
    /// # Errors
    ///
    /// [`VectorBodyError::ZeroDimension`] for a store that declares no dimensions.
    pub fn body_len(&self) -> Result<usize, VectorBodyError> {
        declared_len(1, self.store.dim)
    }

    /// The query vector `body` carries.
    ///
    /// # Errors
    ///
    /// [`VectorBodyError::Short`] or [`VectorBodyError::Long`] when `body` is not exactly
    /// [`body_len`](Self::body_len) bytes.
    pub fn query(&self, body: &[u8]) -> Result<Vec<f32>, VectorBodyError> {
        let mut vectors = split_vectors(body, 1, self.store.dim)?;
        Ok(vectors.pop().unwrap_or_default())
    }
}

/// The body bytes of `vectors`: every coordinate as a little-endian `f32`, concatenated.
///
/// The inverse of [`VectorUpsert::vectors`] and [`VectorSearch::query`], so both ends agree on the
/// encoding in one place.
pub fn encode_vectors(vectors: &[Vec<f32>]) -> Vec<u8> {
    let mut body = Vec::with_capacity(vectors.iter().map(Vec::len).sum::<usize>() * std::mem::size_of::<f32>());
    for vector in vectors {
        for value in vector {
            body.extend_from_slice(&value.to_le_bytes());
        }
    }
    body
}
