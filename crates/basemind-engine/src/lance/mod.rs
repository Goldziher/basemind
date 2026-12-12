//! LanceDB-backed vector storage for the document tier and shared agent memory.
//!
//! One store per `.basemind/lance/` directory. The dim of the embedding vector
//! is fixed at table-creation time and persisted in a small `meta.json`; reopen
//! with a different dim triggers a wipe-and-rebuild of the whole lance dir
//! (mirroring the existing `INDEX_SCHEMA_VER`-mismatch flow in
//! [`crate::store::Store::open`]).
//!
//! The LanceDB client is async. Each store blocks on a current-thread runtime of its own
//! ([`runtime::store`]), shut down when the store is dropped, so the scanner (rayon, sync) and the
//! MCP server (multi-thread tokio) can share the same sync API surface without each callsite
//! worrying about runtime context.

#[cfg(any(feature = "documents", feature = "code-search", feature = "memory"))]
pub mod backend;
mod batch;
#[cfg(feature = "documents")]
pub mod docs;
#[cfg(feature = "documents")]
pub mod docs_page;
#[cfg(feature = "documents")]
pub mod docs_rank;
#[cfg(feature = "documents")]
pub mod docs_schema;
#[cfg(feature = "documents")]
pub mod docs_types;
mod memory;
pub mod runtime;
pub mod schema;
pub mod session;
pub mod stats;

pub use batch::{BATCH_MAX_DOCS, BATCH_MAX_ROWS, PendingBatch, SCAN_RETENTION};
pub use memory::MemoryStamps;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
#[cfg(feature = "code-search")]
use futures::TryStreamExt;
use lancedb::Connection;
#[cfg(feature = "code-search")]
use lancedb::arrow::arrow_array::builder::{FixedSizeListBuilder, Float32Builder, StringBuilder, UInt32Builder};
#[cfg(feature = "code-search")]
use lancedb::arrow::arrow_array::{Array, RecordBatch, StringArray};
#[cfg(feature = "code-search")]
use lancedb::query::{ExecutableQuery, QueryBase};
use serde::{Deserialize, Serialize};
use tokio::runtime::Runtime;

use crate::scan_retrieval::RetrievalError;
use schema::{MEMORY_TABLE, memory_schema};

/// On-disk metadata for the lance store. Tracks the vector dim, the
/// embedding-model identifier, and the Arrow table schema version; a mismatch on
/// any field wipes the store.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct LanceMeta {
    dim: u16,
    embedding_model: String,
    /// Arrow schema version of the `memory` / `code_chunks` tables (see
    /// [`VECTOR_STORE_VER`]). `#[serde(default)]` makes a pre-0.5 `meta.json` (which
    /// lacks this field) deserialize as `0`, forcing a wipe on upgrade rather than a
    /// parse error — the table column set changed, and a stale-arity table would fault
    /// at batch-build time, not at open.
    #[serde(default)]
    schema_ver: u32,
}

const META_FILE: &str = "meta.json";

/// File beside `meta.json` naming this store: written when the store is created, gone with it when
/// it is wiped or removed. A scan records the id of the store it wrote a view's rows to, so a
/// store that was wiped or deleted since is told from the one that holds those rows.
const STORE_ID_FILE: &str = "store-id";

/// Lock file inside the store directory, held while an open decides whether to wipe the store and
/// creates what is missing. Without it one process can remove, as "tables beside no meta.json",
/// the tables another process created a moment after writing its own.
const OPEN_LOCK_FILE: &str = ".open.lock";

/// The id of the store at `dir`, or `None` when there is no store there or it carries none.
pub fn store_id(dir: &Path) -> Option<String> {
    let id = std::fs::read_to_string(dir.join(STORE_ID_FILE)).ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// Give the store at `dir` an id when it has none: a new store, or one an earlier build created.
fn ensure_store_id(dir: &Path) -> Result<()> {
    if store_id(dir).is_some() {
        return Ok(());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let path = dir.join(STORE_ID_FILE);
    std::fs::write(&path, format!("{nanos:x}-{:x}", std::process::id()))
        .with_context(|| format!("write {}", path.display()))
}

/// How long an open waits for another open of the same store to finish. An open holds the lock
/// only while it creates the store's files, so a holder past this is stuck, not busy.
const OPEN_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Hold the open lock of the store at `dir`, waiting at most `wait` for it. `Ok(None)` when the lock
/// file cannot be created: the open goes on unserialised, as it would on a directory it cannot
/// write. An error when another open holds the lock past `wait`: that open may be wiping the
/// store, and opening beside it would race the wipe, so this open fails and the next search or
/// scan tries again.
fn lock_open(dir: &Path, wait: std::time::Duration) -> Result<Option<crate::store_lock::LockGuard>> {
    const RETRY: std::time::Duration = std::time::Duration::from_millis(20);
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(OPEN_LOCK_FILE))
    else {
        return Ok(None);
    };
    let deadline = std::time::Instant::now().checked_add(wait);
    loop {
        if fs2::FileExt::try_lock_exclusive(&file).is_ok() {
            return Ok(Some(crate::store_lock::LockGuard::held(file)));
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            return Err(anyhow!(
                "another open of the vector store at {} held its lock for over {} s; not opening beside it",
                dir.display(),
                wait.as_secs_f32()
            ));
        }
        std::thread::sleep(RETRY);
    }
}

/// Table-layout version of every LanceDB store (the memory vectors, the code-chunk store and the
/// document retrieval store), recorded in `meta.json` beside the model and dimension.
///
/// Independent of the release minor (ADR-0037): a minor that changes no table leaves the stores,
/// and the memory vectors in them, in place. Stale rows are kept out by the keys, not by a wipe: a
/// store directory is named by its model and dimension, a document's `doc_key` hashes the blob
/// schema, and a memory row is checked against its note's `updated_at`. Bump it when a table's
/// columns change; an older store is then wiped and rebuilt, a newer one refused. It starts at
/// 1000 so every store a minor-numbered binary wrote (`schema_ver` = the minor) reads as older.
/// 1001: `docs` gained the nullable `package` and `package_version` columns (ADR-0049).
pub const VECTOR_STORE_VER: u32 = 1001;

/// The LanceDB release this build links, for a helper's capability row (ADR-0063): alef's lock pins
/// the build, and this says which engine a `vector` capability answers with. Keep it in step with
/// the `lancedb` pin in `crates/basemind-engine/Cargo.toml`; a bump that changes what is serialized
/// moves [`VECTOR_STORE_VER`] in this same file, so the two are reviewed together.
pub const LANCEDB_VERSION: &str = "0.42.1";

/// The most files a view may hold for its code search to name their contents to the store as a
/// prefilter: a longer `IN` list is parsed on every query, so a larger view leaves the restriction
/// to the hit resolution.
#[cfg(feature = "code-search")]
pub const CODE_LIVE_PREFILTER: usize = 2_000;

/// The directory of the retrieval store for `model` at `dim`, under `parent`. The name ends in a
/// hash of the model's own name, so two models whose readable slug collides never share, and wipe,
/// one directory.
pub fn store_dir(parent: &Path, model: &str, dim: u16) -> PathBuf {
    let model = crate::embeddings::model_key(model);
    let slug: String = model
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let hash = crate::hashing::hex(&crate::hashing::hash_bytes(model.as_bytes()));
    parent.join(format!("{slug}-{dim}-{}", &hash[..8]))
}

/// The directory holding the code-chunk vector stores of `root`'s repository group, one per
/// embedding model: `cache/groups/<group>/code-lance/`.
pub fn code_stores_dir(root: &Path) -> PathBuf {
    code_stores_dir_of(&crate::workspace_id::GroupId::from_root(root))
}

/// [`code_stores_dir`] of the repository group `group`.
pub fn code_stores_dir_of(group: &crate::workspace_id::GroupId) -> PathBuf {
    crate::data_root::DataRoot::current()
        .group_index_dir_of(group)
        .join(crate::store_layout::GROUP_CODE_LANCE_DIR)
}

/// The code-chunk vector store of `root`'s repository group for `model` at `dim`. Shared by every
/// worktree of the group: rows are keyed by content ([`CodeRow::content_hash`]), so worktrees
/// holding the same bytes write one set of rows.
pub fn code_store_dir(root: &Path, model: &str, dim: u16) -> PathBuf {
    code_store_dir_of(&crate::workspace_id::GroupId::from_root(root), model, dim)
}

/// [`code_store_dir`] of the repository group `group`.
pub fn code_store_dir_of(group: &crate::workspace_id::GroupId, model: &str, dim: u16) -> PathBuf {
    store_dir(&code_stores_dir_of(group), model, dim)
}

/// Orders the dead-row sweep against row writes of one store directory, across every view of the
/// group in this process. A scan names a content in its file map on disk before it writes the
/// content's rows; a write holds the gate shared, and a sweep holds it exclusively from the read of
/// the group's liveness to its last delete. So a row is either written before the sweep reads the
/// file map that names it, or after the sweep is done. Other processes cannot write the store: a
/// writer holds the group lock (ADR-0028) for as long as it holds the group's index.
#[cfg(any(feature = "documents", feature = "code-search"))]
pub type SweepGate = Arc<parking_lot::RwLock<()>>;

/// The gate of the store at `dir`: one per directory for the life of the process, so a handle
/// opened again after the directory was removed orders against the old one.
#[cfg(any(feature = "documents", feature = "code-search"))]
pub(crate) fn sweep_gate(dir: &Path) -> SweepGate {
    static GATES: std::sync::OnceLock<std::sync::Mutex<ahash::AHashMap<PathBuf, SweepGate>>> =
        std::sync::OnceLock::new();
    let gates = GATES.get_or_init(Default::default);
    let mut gates = gates.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(gates.entry(dir.to_path_buf()).or_default())
}

/// One row in the `memory` table. It carries the note's vector and tags, never its text: a row
/// can outlive its note, and the text of a deleted note must not.
#[derive(Debug, Clone)]
pub struct MemoryRow {
    pub scope: String,
    pub key: String,
    pub tags: Vec<String>,
    /// Memory tier: `"group"` (shared) or `"individual"` (per-agent).
    pub visibility: String,
    /// Owner of an individual-tier row; empty string for the group tier.
    pub agent_id: String,
    pub embedding: Vec<f32>,
    /// Microseconds since unix epoch.
    pub created_at: i64,
    pub updated_at: i64,
}

/// A search hit from the `memory` table: which note, and which write of it. The note's text and
/// tags are read from the note itself.
#[derive(Debug, Clone)]
pub struct MemoryHit {
    pub key: String,
    /// The `updated_at` of the note this row was embedded from. A row whose stamp differs from the
    /// note's own was left behind by a newer write and must not be served.
    pub updated_at: i64,
    pub distance: f32,
}

/// One row in the `code_chunks` table.
#[cfg(feature = "code-search")]
#[derive(Debug, Clone)]
pub struct CodeRow {
    /// Hex hash of the source bytes the chunk was cut from: the key the row is replaced, selected
    /// and swept by.
    pub content_hash: String,
    pub chunk_id: String,
    pub symbol: String,
    pub kind: String,
    pub lang: String,
    pub line_start: u32,
    pub line_end: u32,
    pub byte_start: u32,
    pub byte_end: u32,
    pub text: String,
    pub embedding: Vec<f32>,
}

/// A search hit from the `code_chunks` table — a pointer, not a body.
#[cfg(feature = "code-search")]
#[derive(Debug, Clone)]
pub struct CodeChunkHit {
    pub chunk_id: String,
    pub symbol: String,
    pub kind: String,
    pub lang: String,
    pub line_start: u32,
    pub line_end: u32,
    pub byte_start: u32,
    pub byte_end: u32,
    /// L2 distance from the query vector (lower = closer).
    pub distance: f32,
}

/// Embedded LanceDB store. Cheap to clone (internal Arc).
#[derive(Clone)]
pub struct LanceStore {
    inner: Arc<LanceStoreInner>,
}

struct LanceStoreInner {
    /// `Some` for the whole lifetime; taken in `Drop` to shut it down.
    runtime: Option<Runtime>,
    connection: Connection,
    dim: u16,
    embedding_model: String,
    dir: PathBuf,
    /// Commits per table since the last maintenance pass; drives bounded version retention.
    commits: std::sync::Mutex<std::collections::HashMap<String, u64>>,
}

impl LanceStoreInner {
    /// The store's own runtime. Present until `Drop` takes it.
    fn rt(&self) -> &Runtime {
        self.runtime.as_ref().expect("LanceStore runtime is present until drop")
    }
}

impl Drop for LanceStoreInner {
    /// Stop the tasks lance spawned for this store before its connection goes: they hold its
    /// datasets and file handles, and the store's directory may be removed right after the drop
    /// (a budget eviction, `basemind cache clear`).
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime::shut_down_store(runtime);
        }
    }
}

impl LanceStore {
    /// Open (or initialise) the lance store rooted at `dir`. If a pre-existing
    /// meta.json reports a different `(dim, embedding_model, schema_ver)` triple, the
    /// entire dir is wiped and rebuilt before the connection opens — unless its `schema_ver`
    /// is newer than this binary's, which fails the open and leaves the dir untouched. A dir
    /// with tables and no meta.json is emptied too.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the store cannot be opened, rebuilt or is of a newer basemind.
    pub fn open(dir: &Path, dim: u16, embedding_model: &str) -> Result<Self, RetrievalError> {
        Self::open_waiting(dir, dim, embedding_model, OPEN_LOCK_WAIT).map_err(|error| RetrievalError::store(&error))
    }

    /// [`Self::open`] waiting at most `wait` for another open of the store.
    fn open_waiting(dir: &Path, dim: u16, embedding_model: &str, wait: std::time::Duration) -> Result<Self> {
        let tables = [
            (MEMORY_TABLE, memory_schema(dim)),
            #[cfg(feature = "code-search")]
            (schema::CODE_CHUNKS_TABLE, schema::code_chunks_schema(dim)),
        ];
        Self::open_with(dir, dim, embedding_model, wait, &tables, session::shared())
    }

    /// Open the store at `dir` holding exactly `tables`, under the same version, wipe and lock
    /// rules as [`Self::open`].
    #[cfg(feature = "documents")]
    pub(crate) fn open_tables(
        dir: &Path,
        dim: u16,
        embedding_model: &str,
        tables: &[(&str, lancedb::arrow::arrow_schema::SchemaRef)],
    ) -> Result<Self> {
        Self::open_with(dir, dim, embedding_model, OPEN_LOCK_WAIT, tables, session::shared())
    }

    fn open_with(
        dir: &Path,
        dim: u16,
        embedding_model: &str,
        wait: std::time::Duration,
        tables: &[(&str, lancedb::arrow::arrow_schema::SchemaRef)],
        session: Arc<lancedb::Session>,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let meta_path = dir.join(META_FILE);
        let expected = LanceMeta {
            dim,
            embedding_model: crate::embeddings::model_key(embedding_model).into_owned(),
            schema_ver: VECTOR_STORE_VER,
        };
        // Released when this function returns, tables created.
        let _opening = lock_open(dir, wait)?;
        wipe_on_mismatch(dir, &meta_path, &expected)?;
        // meta.json goes in before any table. Tables beside no meta.json have no known model: they
        // are what an open that died before its meta write left, and are removed, not adopted.
        if !meta_path.exists() {
            remove_entries(dir, &meta_path, &remove_entry)?;
            write_meta(&meta_path, &expected)?;
        }
        ensure_store_id(dir)?;
        Self::connect(dir, dim, &expected.embedding_model, tables, session)
    }

    /// Open the store at `dir` for reading only, for a caller that does not hold the workspace
    /// lock: it never wipes, creates or writes. A store that is absent, of another dimension, model
    /// or schema, or of a newer basemind is refused with the reason, and left as it is: wiping it
    /// here destroyed the writer's tables, and a writer and a reader of different presets then wiped
    /// each other on every search.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] with the reason the store is refused.
    pub fn open_existing(dir: &Path, dim: u16, embedding_model: &str) -> Result<Self, RetrievalError> {
        Self::read_existing(dir, dim, embedding_model).map_err(|error| RetrievalError::store(&error))
    }

    fn read_existing(dir: &Path, dim: u16, embedding_model: &str) -> Result<Self> {
        let meta_path = dir.join(META_FILE);
        if !meta_path.exists() {
            return Err(anyhow!(
                "no vector store has been built at {} yet; run `basemind scan`",
                dir.display()
            ));
        }
        // Held while the check runs and the connection opens: a writer's wipe waits on it. ~keep
        let _opening = lock_open(dir, OPEN_LOCK_WAIT)?;
        let bytes = std::fs::read(&meta_path).with_context(|| format!("read {}", meta_path.display()))?;
        if let Ok(MetaVersion { schema_ver }) = serde_json::from_slice(&bytes)
            && schema_ver > VECTOR_STORE_VER
        {
            return Err(anyhow!(
                "the vector store at {} was written by a newer basemind (schema {schema_ver}); this binary \
                 understands {VECTOR_STORE_VER}: upgrade basemind",
                dir.display()
            ));
        }
        let actual: LanceMeta = serde_json::from_slice(&bytes)
            .with_context(|| format!("unreadable {}; `basemind scan` rebuilds it", meta_path.display()))?;
        let model = crate::embeddings::model_key(embedding_model);
        if (actual.dim, actual.embedding_model.as_str(), actual.schema_ver) != (dim, model.as_ref(), VECTOR_STORE_VER) {
            return Err(anyhow!(
                "the vector store at {} was built for {} ({} dimensions, schema {}), and this session \
                 embeds with {model} ({dim} dimensions, schema {VECTOR_STORE_VER}): search with \
                 the preset the scan used, or run `basemind scan` with this one",
                dir.display(),
                actual.embedding_model,
                actual.dim,
                actual.schema_ver
            ));
        }
        Self::connect(dir, dim, &model, &[], session::shared())
    }

    /// Make this store, opened by [`Self::open_existing`], one a writer can use: create those of
    /// `tables` it lacks, on its own connection and runtime, under the same lock and checks as
    /// [`Self::open`]. `Ok(false)`, creating nothing, when the directory's `meta.json` no longer
    /// names this store's dimension, model and schema (it was wiped or rebuilt since): the caller
    /// opens it again.
    ///
    /// A writer must not open a second store on a directory this process already reads through
    /// another. Lance keeps a loaded index in the process's session with the IO loop of the runtime
    /// that loaded it, and a store's current-thread runtime drives that loop only inside its own
    /// `block_on`; once the first store stops being used, or is dropped and shuts its runtime down,
    /// a read of the cached index through the second store (a posting list for a query term not read
    /// yet) waits on a loop nobody runs, for ever.
    #[cfg(feature = "documents")]
    pub(crate) fn adopt_tables(&self, tables: &[(&str, lancedb::arrow::arrow_schema::SchemaRef)]) -> Result<bool> {
        let dir = self.dir();
        let _opening = lock_open(dir, OPEN_LOCK_WAIT)?;
        let expected = LanceMeta {
            dim: self.inner.dim,
            embedding_model: self.inner.embedding_model.clone(),
            schema_ver: VECTOR_STORE_VER,
        };
        let current = std::fs::read(dir.join(META_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<LanceMeta>(&bytes).ok());
        if current.as_ref() != Some(&expected) {
            return Ok(false);
        }
        ensure_store_id(dir)?;
        self.inner.rt().block_on(async {
            for (name, schema) in tables {
                ensure_table(&self.inner.connection, name, schema.clone()).await?;
            }
            anyhow::Ok(())
        })?;
        Ok(true)
    }

    /// Open the store at `dir` for the model and dimension its `meta.json` records, under the rules
    /// of [`Self::open`], or `None` when `dir` holds no store. For a caller that must reach every
    /// store of a repo group, whichever preset wrote it.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the metadata is unreadable or the store cannot be opened.
    pub fn open_recorded(dir: &Path) -> Result<Option<Self>, RetrievalError> {
        Self::read_recorded(dir).map_err(|error| RetrievalError::store(&error))
    }

    fn read_recorded(dir: &Path) -> Result<Option<Self>> {
        let meta_path = dir.join(META_FILE);
        let bytes = match std::fs::read(&meta_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("read {}", meta_path.display())),
        };
        let meta: LanceMeta =
            serde_json::from_slice(&bytes).with_context(|| format!("unreadable {}", meta_path.display()))?;
        Self::open_waiting(dir, meta.dim, &meta.embedding_model, OPEN_LOCK_WAIT).map(Some)
    }

    /// Connect to the store at `dir` of model `model_key` through `session` (its caches), creating
    /// those of `tables` it lacks.
    fn connect(
        dir: &Path,
        dim: u16,
        model_key: &str,
        tables: &[(&str, lancedb::arrow::arrow_schema::SchemaRef)],
        session: Arc<lancedb::Session>,
    ) -> Result<Self> {
        let runtime = runtime::store()?;
        let uri = dir.to_string_lossy().into_owned();
        let connection = runtime
            .block_on(async { lancedb::connect(&uri).session(session).execute().await })
            .with_context(|| format!("open lancedb at {uri}"))?;

        runtime.block_on(async {
            for (name, schema) in tables {
                ensure_table(&connection, name, schema.clone()).await?;
            }
            anyhow::Ok(())
        })?;

        Ok(Self {
            inner: Arc::new(LanceStoreInner {
                runtime: Some(runtime),
                connection,
                dim,
                embedding_model: model_key.to_string(),
                dir: dir.to_path_buf(),
                commits: std::sync::Mutex::new(std::collections::HashMap::new()),
            }),
        })
    }

    pub fn dim(&self) -> u16 {
        self.inner.dim
    }

    pub fn embedding_model(&self) -> &str {
        &self.inner.embedding_model
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    /// Delete every `code_chunks` row of the contents `hashes`, batching them into `IN (...)`
    /// predicates so a purge of N contents is a handful of deletes rather than N table versions.
    /// Idempotent: a content with no rows is a no-op. Answers how many rows the table reported
    /// deleted, which is what a component's `VectorDelete` returns; a caller that only wants the
    /// purge drops the count.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be opened or written.
    #[cfg(feature = "code-search")]
    pub fn delete_code_chunks_for_content(&self, hashes: &[String]) -> Result<u64, RetrievalError> {
        // Each batch is one delete transaction (a new table version plus a scan of `content_hash`),
        // so a large purge is dominated by the batch COUNT; 2000 literals keep the predicate small.
        const BATCH: usize = 2_000;
        if hashes.is_empty() {
            return Ok(0);
        }
        self.inner
            .rt()
            .block_on(async {
                let table = self
                    .inner
                    .connection
                    .open_table(schema::CODE_CHUNKS_TABLE)
                    .execute()
                    .await
                    .with_context(|| format!("open {} table", schema::CODE_CHUNKS_TABLE))?;
                let mut deleted = 0;
                for batch in hashes.chunks(BATCH) {
                    let result = table.delete(&content_in(batch)).await.with_context(|| {
                        format!("delete {} contents from {}", batch.len(), schema::CODE_CHUNKS_TABLE)
                    })?;
                    deleted += result.num_deleted_rows;
                    self.after_commit(&table, schema::CODE_CHUNKS_TABLE).await;
                }
                anyhow::Ok(deleted)
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// The distinct contents the `code_chunks` table holds rows for.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be opened or read.
    #[cfg(feature = "code-search")]
    pub fn code_content_hashes(&self) -> Result<ahash::AHashSet<String>, RetrievalError> {
        self.inner
            .rt()
            .block_on(async {
                let table = self
                    .inner
                    .connection
                    .open_table(schema::CODE_CHUNKS_TABLE)
                    .execute()
                    .await
                    .with_context(|| format!("open {} table", schema::CODE_CHUNKS_TABLE))?;
                let mut stream = table
                    .query()
                    .select(lancedb::query::Select::columns(&["content_hash"]))
                    .execute()
                    .await
                    .context("list code_chunks contents")?;
                let mut hashes = ahash::AHashSet::new();
                while let Some(batch) = stream.try_next().await.context("read code_chunks contents")? {
                    let column = batch
                        .column_by_name("content_hash")
                        .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                        .ok_or_else(|| anyhow!("`content_hash` column missing"))?;
                    hashes.extend((0..column.len()).map(|i| column.value(i).to_string()));
                }
                anyhow::Ok(hashes)
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// KNN over the `code_chunks` table. `Some(live)` restricts it to those contents, so another
    /// worktree's rows cannot crowd out the view's own; an empty list names nothing and ranks
    /// nothing. `None` ranks every row and leaves the restriction to the caller, which drops a hit
    /// no live file holds (a view of more than [`CODE_LIVE_PREFILTER`] files). Returns pointer hits
    /// (chunk id + span + symbol + distance), best-first.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read or the query vector has another
    /// dimension than the store.
    #[cfg(feature = "code-search")]
    pub fn search_code_chunks(
        &self,
        query: Vec<f32>,
        limit: usize,
        live: Option<&[String]>,
    ) -> Result<Vec<CodeChunkHit>, RetrievalError> {
        if query.len() != usize::from(self.inner.dim) {
            return Err(RetrievalError::Store(
                format!(
                    "query vector dim {} does not match store dim {}",
                    query.len(),
                    self.inner.dim
                )
                .into(),
            ));
        }
        if live.is_some_and(<[String]>::is_empty) {
            return Ok(Vec::new());
        }
        self.inner
            .rt()
            .block_on(async {
                let table = self
                    .inner
                    .connection
                    .open_table(schema::CODE_CHUNKS_TABLE)
                    .execute()
                    .await
                    .with_context(|| format!("open {} table", schema::CODE_CHUNKS_TABLE))?;
                let mut q = table
                    .vector_search(query)
                    .context("build code chunk vector search")?
                    .limit(limit);
                if let Some(live) = live {
                    q = q.only_if(content_in(live));
                }
                let mut stream = q.execute().await.context("run code chunk search")?;
                let mut hits = Vec::new();
                while let Some(batch) = stream.try_next().await.context("stream next batch")? {
                    decode_code_chunk_hits(&batch, &mut hits)?;
                }
                anyhow::Ok(hits)
            })
            .map_err(|error| RetrievalError::store(&error))
    }
}

/// Write `meta.json` through a sibling temp file and a rename, so a crash leaves the previous file
/// or the whole new one, never a truncated file that fails every later open.
fn write_meta(meta_path: &Path, meta: &LanceMeta) -> Result<()> {
    use std::io::Write;

    let body = serde_json::to_vec_pretty(meta).context("serialize lance meta.json")?;
    // Named by pid: two processes opening a new store at once must not write one temp file.
    let tmp = meta_path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = std::fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    file.write_all(&body)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, meta_path).with_context(|| format!("write {}", meta_path.display()))
}

/// The one field of `meta.json` every layout of it has had. Read on its own, so a file whose other
/// fields this binary cannot parse still says which basemind wrote it.
#[derive(Deserialize)]
struct MetaVersion {
    schema_ver: u32,
}

fn wipe_on_mismatch(dir: &Path, meta_path: &Path, expected: &LanceMeta) -> Result<()> {
    if !meta_path.exists() {
        return Ok(());
    }
    let bytes = std::fs::read(meta_path).with_context(|| format!("read {}", meta_path.display()))?;
    // A newer store is refused before anything else is asked of its meta.json: a newer layout
    // need not parse as this one, and a parse failure must not read as leave to wipe it.
    if let Ok(MetaVersion { schema_ver }) = serde_json::from_slice(&bytes)
        && schema_ver > expected.schema_ver
    {
        return Err(anyhow!(
            "lance store at {} written by a newer basemind (schema {schema_ver}); this binary understands {} — upgrade basemind",
            dir.display(),
            expected.schema_ver
        ));
    }
    // A meta.json with no readable version says nothing about the tables beside it, which is a
    // mismatch, not a reason to fail every open of a store that is only a cache.
    match serde_json::from_slice::<LanceMeta>(&bytes) {
        Ok(actual) if actual == *expected => return Ok(()),
        Ok(actual) => tracing::warn!(
            old_dim = actual.dim,
            new_dim = expected.dim,
            old_model = %actual.embedding_model,
            new_model = %expected.embedding_model,
            old_schema_ver = actual.schema_ver,
            new_schema_ver = expected.schema_ver,
            "lance store dim/model/schema mismatch — wiping {}",
            dir.display()
        ),
        Err(error) => tracing::warn!(%error, "lance meta.json is unreadable — wiping {}", dir.display()),
    }
    // meta.json goes last: while it is there a wipe that was cut short is seen and finished by the
    // next open.
    remove_entries(dir, meta_path, &remove_entry)?;
    std::fs::remove_file(meta_path).with_context(|| format!("remove {}", meta_path.display()))
}

/// Remove every entry of `dir` but `keep` and the open lock, through `remove`.
fn remove_entries(dir: &Path, keep: &Path, remove: &dyn Fn(&Path) -> std::io::Result<()>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read_dir {}", dir.display()))? {
        let path = entry.context("entry")?.path();
        if path != keep && path.file_name().is_none_or(|name| name != OPEN_LOCK_FILE) {
            remove(&path).with_context(|| format!("remove {}", path.display()))?;
        }
    }
    Ok(())
}

fn remove_entry(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

async fn ensure_table(
    connection: &Connection,
    name: &str,
    schema: lancedb::arrow::arrow_schema::SchemaRef,
) -> Result<()> {
    let existing: Vec<String> = connection.table_names().execute().await.context("list lance tables")?;
    if existing.iter().any(|t| t == name) {
        return Ok(());
    }
    connection
        .create_empty_table(name, schema)
        .execute()
        .await
        .with_context(|| format!("create {name} table"))?;
    Ok(())
}

#[cfg(feature = "code-search")]
fn build_code_chunks_batch(dim: u16, rows: &[CodeRow]) -> Result<RecordBatch> {
    let mut content_hash = StringBuilder::new();
    let mut chunk_id = StringBuilder::new();
    let mut symbol = StringBuilder::new();
    let mut kind = StringBuilder::new();
    let mut lang = StringBuilder::new();
    let mut line_start = UInt32Builder::new();
    let mut line_end = UInt32Builder::new();
    let mut byte_start = UInt32Builder::new();
    let mut byte_end = UInt32Builder::new();
    let mut text = StringBuilder::new();
    let mut embedding = FixedSizeListBuilder::new(Float32Builder::new(), i32::from(dim));

    for r in rows {
        if r.embedding.len() != usize::from(dim) {
            return Err(anyhow!(
                "code_chunks row embedding dim {} does not match store dim {}",
                r.embedding.len(),
                dim
            ));
        }
        content_hash.append_value(&r.content_hash);
        chunk_id.append_value(&r.chunk_id);
        symbol.append_value(&r.symbol);
        kind.append_value(&r.kind);
        lang.append_value(&r.lang);
        line_start.append_value(r.line_start);
        line_end.append_value(r.line_end);
        byte_start.append_value(r.byte_start);
        byte_end.append_value(r.byte_end);
        text.append_value(&r.text);
        for v in &r.embedding {
            embedding.values().append_value(*v);
        }
        embedding.append(true);
    }

    let schema = schema::code_chunks_schema(dim);
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(content_hash.finish()),
            Arc::new(chunk_id.finish()),
            Arc::new(symbol.finish()),
            Arc::new(kind.finish()),
            Arc::new(lang.finish()),
            Arc::new(line_start.finish()),
            Arc::new(line_end.finish()),
            Arc::new(byte_start.finish()),
            Arc::new(byte_end.finish()),
            Arc::new(text.finish()),
            Arc::new(embedding.finish()),
        ],
    )
    .context("assemble code_chunks batch")
}

#[cfg(feature = "code-search")]
fn decode_code_chunk_hits(batch: &RecordBatch, out: &mut Vec<CodeChunkHit>) -> Result<()> {
    use lancedb::arrow::arrow_array::{Float32Array, UInt32Array};
    let str_col = |name: &str| -> Result<&StringArray> {
        batch
            .column_by_name(name)
            .and_then(|c| c.as_any().downcast_ref::<StringArray>())
            .ok_or_else(|| anyhow!("`{name}` column missing"))
    };
    let u32_col = |name: &str| -> Result<&UInt32Array> {
        batch
            .column_by_name(name)
            .and_then(|c| c.as_any().downcast_ref::<UInt32Array>())
            .ok_or_else(|| anyhow!("`{name}` column missing"))
    };
    let chunk_id = str_col("chunk_id")?;
    let symbol = str_col("symbol")?;
    let kind = str_col("kind")?;
    let lang = str_col("lang")?;
    let line_start = u32_col("line_start")?;
    let line_end = u32_col("line_end")?;
    let byte_start = u32_col("byte_start")?;
    let byte_end = u32_col("byte_end")?;
    let distance = batch
        .column_by_name("_distance")
        .and_then(|c| c.as_any().downcast_ref::<Float32Array>());

    for i in 0..batch.num_rows() {
        out.push(CodeChunkHit {
            chunk_id: chunk_id.value(i).to_string(),
            symbol: symbol.value(i).to_string(),
            kind: kind.value(i).to_string(),
            lang: lang.value(i).to_string(),
            line_start: line_start.value(i),
            line_end: line_end.value(i),
            byte_start: byte_start.value(i),
            byte_end: byte_end.value(i),
            distance: distance.map(|d| d.value(i)).unwrap_or(0.0),
        });
    }
    Ok(())
}

/// `content_hash IN ('a', 'b')` over `hashes`.
#[cfg(feature = "code-search")]
fn content_in(hashes: &[String]) -> String {
    let list = hashes
        .iter()
        .map(|hash| format!("'{}'", escape_sql_literal(hash)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("content_hash IN ({list})")
}

/// `chunk_id IN ('a:0', 'a:1')` over `ids`: the rows of one batch, leaving its content's other
/// chunks in place.
#[cfg(feature = "code-search")]
fn chunk_in(ids: &[String]) -> String {
    let list = ids
        .iter()
        .map(|id| format!("'{}'", escape_sql_literal(id)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("chunk_id IN ({list})")
}

/// Single-quote escape for the simple SQL-literal predicates we use.
fn escape_sql_literal(s: &str) -> String {
    s.replace('\'', "''")
}

/// Predicate selecting a whole `(scope, visibility, agent_id)` memory namespace.
///
/// Used by [`LanceStore::search_memory`] so an individual search can never surface another
/// agent's rows and a group search only sees group rows.
fn memory_namespace_predicate(scope: &str, visibility: &str, agent_id: &str) -> String {
    format!(
        "scope = '{}' AND visibility = '{}' AND agent_id = '{}'",
        escape_sql_literal(scope),
        escape_sql_literal(visibility),
        escape_sql_literal(agent_id),
    )
}

/// Convenience: current time as microseconds since unix epoch, saturating on
/// the (effectively impossible) clock-before-epoch case.
pub fn now_micros() -> i64 {
    let dur = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    i64::try_from(dur.as_micros()).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
