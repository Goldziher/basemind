//! A workspace over a host-supplied [`MemoryBlobStore`]: the scan writes its blobs there, every
//! read finds them there, and a GC sweep over the same store reclaims exactly the orphans it
//! would reclaim on the filesystem. Blobs are read and written through [`BlobStore`] only, so the
//! filesystem namespace stays empty.

use std::sync::Arc;
use std::time::Duration;

use basemind::config::ConfigV1;
use basemind::hashing::{from_hex, hash_bytes};
use basemind::scanner::{EmbedMode, ScanSource, scan};
use basemind::store::{Store, VIEW_WORKING, init_isolated_cache};
use basemind::store_blob_backend::{BlobStore, BlobTier, MemoryBlobStore};
use basemind::store_gc::{LiveBlobs, gc_store};
use tempfile::TempDir;

const RS: &str = "pub fn total(n: u32) -> u32 {\n    (0..n).sum()\n}\n";

struct Fixture {
    _tmp: TempDir,
    memory: Arc<MemoryBlobStore>,
    store: Store,
    /// The content hash the scan recorded for `app.rs`.
    hash_hex: String,
}

impl Fixture {
    /// A scanned one-file workspace whose blobs live only in `memory`.
    fn scanned() -> Self {
        init_isolated_cache();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("app.rs"), RS).expect("write source");
        let memory = Arc::new(MemoryBlobStore::new());
        let mut store = Store::open(root, VIEW_WORKING)
            .expect("open store")
            .with_blob_store(memory.clone());
        scan(
            root,
            &mut store,
            &ConfigV1::with_defaults(),
            ScanSource::WorkingTree,
            EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .expect("scan");
        let hash_hex = store.lookup("app.rs").expect("app.rs indexed").hash_hex.clone();
        Self {
            _tmp: tmp,
            memory,
            store,
            hash_hex,
        }
    }
}

/// The scan writes its content-addressed blobs through the store it was given, never beside it.
#[test]
fn a_scan_writes_its_blobs_only_to_the_injected_store() {
    let fixture = Fixture::scanned();
    let hash = from_hex(&fixture.hash_hex).expect("a 64-digit hash");

    assert!(
        fixture.memory.contains(BlobTier::FileMap, &hash).unwrap(),
        "the file map blob is in the memory store"
    );
    assert!(
        std::fs::read_dir(fixture.store.blobs_dir())
            .expect("namespace dir")
            .next()
            .is_none(),
        "the filesystem namespace stays empty"
    );
}

/// Every read path — presence, outline, L2 — answers from the injected store.
#[test]
fn a_query_reads_outlines_from_the_injected_store() {
    let fixture = Fixture::scanned();

    assert!(fixture.store.filemap_blob_present(&fixture.hash_hex));
    assert!(fixture.store.filemap_blob_is_intact(&fixture.hash_hex));
    let l1 = fixture
        .store
        .read_l1_by_hex(&fixture.hash_hex)
        .expect("read the outline")
        .expect("the outline is there");
    assert!(
        l1.symbols.iter().any(|symbol| symbol.name == "total"),
        "the query sees the scanned symbol: {:?}",
        l1.symbols.iter().map(|symbol| &symbol.name).collect::<Vec<_>>()
    );
}

/// A sweep over the injected store reclaims an orphan and keeps the live blob, reporting the same
/// counts and bytes the filesystem sweep would.
#[test]
fn a_gc_sweep_over_the_injected_store_reclaims_only_the_orphan() {
    let fixture = Fixture::scanned();
    let orphan = hash_bytes(b"an orphan nothing references");
    fixture
        .memory
        .put(BlobTier::Rref, &orphan, b"orphan-bytes")
        .expect("put the orphan");
    let live = from_hex(&fixture.hash_hex).expect("a 64-digit hash");
    let referenced = LiveBlobs {
        code: [fixture.hash_hex.clone()].into_iter().collect(),
        docs: Default::default(),
    };

    let report = gc_store(&*fixture.memory, &referenced, Duration::ZERO).expect("sweep");

    assert_eq!(report.removed, 1, "only the orphan goes");
    assert_eq!(report.bytes_freed, b"orphan-bytes".len() as u64);
    assert!(
        !fixture.memory.contains(BlobTier::Rref, &orphan).unwrap(),
        "the orphan is gone"
    );
    assert!(
        fixture.memory.contains(BlobTier::FileMap, &live).unwrap(),
        "the referenced blob survives"
    );
}

/// The chunk sidecar's stamp is read back through the injected store, so an unchanged file's
/// second scan knows its chunks and embeddings are current instead of re-chunking it every pass.
#[cfg(feature = "code-search")]
#[test]
fn a_second_scan_over_the_injected_store_keeps_the_chunk_stamp() {
    init_isolated_cache();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::write(root.join("app.rs"), RS).expect("write source");
    let memory = Arc::new(MemoryBlobStore::new());
    let mut store = Store::open(root, VIEW_WORKING)
        .expect("open store")
        .with_blob_store(memory.clone());
    let config = ConfigV1::with_defaults();
    for _ in 0..2 {
        scan(
            root,
            &mut store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Deferred,
            basemind::retrieval_wiring::backend(),
        )
        .expect("scan");
    }

    let entry = store.lookup("app.rs").expect("app.rs indexed");
    assert!(
        entry.chunk_stamp.is_some(),
        "the chunk sidecar written to the injected store must be peeked back"
    );
}
