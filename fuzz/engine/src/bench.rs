//! A store over an in-memory blob store, opened once per process.

use std::sync::Arc;

use basemind_engine::hashing;
use basemind_engine::store::{Store, VIEW_WORKING, init_isolated_cache};
use basemind_engine::store_blob_backend::{BlobStore, BlobTier, MemoryBlobStore};

/// The hash every fuzzed blob is stored under.
pub const HASH_HEX: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

/// A store whose blobs live in memory, and the handle to put fuzzed bytes into it.
pub struct Bench {
    store: Store,
    memory: Arc<MemoryBlobStore>,
    hash: hashing::Hash,
    _dir: tempfile::TempDir,
}

thread_local! {
    static BENCH: Bench = Bench::open();
}

impl Bench {
    fn open() -> Self {
        init_isolated_cache();
        let dir = tempfile::tempdir().expect("create the store directory");
        let memory = Arc::new(MemoryBlobStore::new());
        let store = Store::open(dir.path(), VIEW_WORKING)
            .expect("open the store")
            .with_blob_store(memory.clone());
        let hash = hashing::from_hex(HASH_HEX).expect("a 64-digit hash");
        Self {
            store,
            memory,
            hash,
            _dir: dir,
        }
    }

    /// Run `f` against the process's bench.
    pub fn with<R>(f: impl FnOnce(&Bench) -> R) -> R {
        BENCH.with(f)
    }

    /// The store over the in-memory blobs.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Replace the blob of `tier` under [`HASH_HEX`] by `bytes`.
    pub fn put(&self, tier: BlobTier, bytes: &[u8]) {
        self.memory
            .put(tier, &self.hash, bytes)
            .expect("an in-memory put never fails");
    }

    /// Drop the blob of `tier` under [`HASH_HEX`].
    pub fn clear(&self, tier: BlobTier) {
        self.memory
            .delete(tier, &self.hash)
            .expect("an in-memory delete never fails");
    }
}

/// Every read the engine makes of a file-map blob, over whatever is stored under [`HASH_HEX`].
pub fn read_filemap(store: &Store) {
    let _ = store.read_l1_by_hex(HASH_HEX);
    let _ = store.read_l2_by_hex(HASH_HEX);
    let _ = store.has_l2_by_hex(HASH_HEX);
    let _ = store.filemap_blob_is_intact(HASH_HEX);
    let _ = store.filemap_blob_present(HASH_HEX);
}

/// Every read the engine makes of a code-chunk sidecar.
pub fn read_chunk(store: &Store) {
    let _ = store.peek_chunk_state(HASH_HEX);
    let _ = store.read_chunks_by_hex(HASH_HEX);
    let _ = store.read_chunk_texts_by_hex(HASH_HEX);
    let _ = store.chunk_blob_present(HASH_HEX);
}

/// Every read the engine makes of a document blob and a resolution blob.
pub fn read_single(store: &Store) {
    let _ = store.doc_blob_is_intact(HASH_HEX);
    let _ = store.doc_blob_present(HASH_HEX);
    let _ = store.read_resolved_by_hex(HASH_HEX);
}
