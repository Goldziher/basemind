//! The `Store` record, split out of `store.rs` (which is at the module-size cap) so its fields
//! are `pub` only with `unstable-internals`: in a default build they are crate-private and the
//! facade documents accessors instead.

use std::path::PathBuf;

use super::file_map_log;
use super::{Index, IndexSource};
use crate::index::IndexDb;
#[cfg(feature = "intelligence")]
use crate::lance::LanceStore;
use crate::store_hash_refs::HashRefs;
use crate::store_key_order::KeyOrder;

#[cfg(feature = "unstable-internals")]
pub struct Store {
    pub root: PathBuf,
    /// The workspace and group identities the store's directories are named by: derived from
    /// [`Store::root`] unless the host supplied them ([`Store::open_with_identity`]).
    pub identity: crate::workspace_id::StoreIdentity,
    pub basemind_dir: PathBuf,
    /// Directory holding the content-addressed blob cache (`<hash>.{fm,doc,rref,chunk}.msgpack`, flat
    /// or in the bucket named for the first two digits of its hash, by the namespace's layout:
    /// `store_blob_layout`).
    /// The GLOBAL blob store at `<data home>/cache/blobs/`, shared by every workspace on the
    /// machine, so byte-identical files across repositories/worktrees are extracted + embedded
    /// exactly once. Per-workspace state (views, LanceDB, lock) lives under [`Store::basemind_dir`].
    /// See [`crate::store_layout::global_blobs_dir`].
    ///
    /// Deprecated in favour of [`Store::blobs_dir`] and [`Store::blob_store`]: blobs are read and
    /// written through the store, so the field is only the namespace label the default filesystem
    /// store uses. Nothing in this workspace reads it; it stays public for embedders that do.
    #[deprecated(note = "use Store::blobs_dir() or Store::blob_store()")]
    pub blobs_dir: PathBuf,
    /// The blob store every blob read goes through: the filesystem store over
    /// [`Store::blobs_dir`] unless the host supplied one ([`Store::with_blob_store`]).
    pub(crate) blobs: crate::store_blob_backend::SharedBlobStore,
    /// Whether [`Store::blobs`] was supplied by the host, so the filesystem presence cache does not
    /// speak for it.
    pub(crate) blobs_injected: bool,
    /// Which blobs of [`Store::blobs_dir`] are in place, answered from memory
    /// ([`crate::store_blob_presence`]); shared with the sweeps that delete blobs.
    pub(crate) blob_presence: std::sync::Arc<crate::store_blob_presence::BlobPresence>,
    /// The data home this store was opened under: where the other workspaces of its group live.
    pub data_root: crate::data_root::DataRoot,
    /// Always `true` since the blob store went global: a standalone Store references only ONE
    /// workspace's index, so it can never enumerate the full live blob set across all workspaces.
    /// Auto-GC (boot + background) is therefore disabled here — reference-counted GC that spans
    /// every workspace is the daemon's job. Retained (rather than removed) so the auto-GC skip in
    /// `mcp::background::run_background_gc` and the boot path keep compiling unchanged.
    pub blobs_shared: bool,
    pub view_dir: PathBuf,
    pub view: String,
    pub index: Index,
    pub(crate) revision_snapshot: Option<crate::scanner_source::RevisionSnapshot>,
    pub(crate) revision_writer: bool,
    /// Which content hashes `index.files` holds, kept in step by [`Store::upsert`] / [`Store::remove`]
    /// so "does any file still hold this content" is a lookup, not a pass over the manifest. Mutate
    /// `index.files` through those two methods only.
    pub(super) hash_refs: HashRefs,
    /// The keys of `index.files`, `doc_files` and `doc_tombstones` in sorted order, kept in step by
    /// the mutators below so the entries under a directory are a range lookup. Mutate those maps
    /// through the store's methods only.
    pub(crate) key_order: KeyOrder,
    /// What `index` changed since its last flush, so a flush appends the changed entries instead of
    /// rewriting the whole file map (see [`file_map_log`]).
    pub(super) file_map: file_map_log::FileMapState,
    /// This view's handle on the group index (`cache/groups/<group>/index.fjall/`, ADR-0028). Every
    /// read and write goes through `IndexDb`, which is cheap to clone (internally Arc'd).
    /// `None` for a read-only open in a process that holds no handle on the group (ADR-0036):
    /// callers must handle the absence.
    pub index_db: Option<IndexDb>,
    /// Where a daemon-hosted read store borrows the index for each read (ADR-0042): the pool
    /// writer's current handle, looked up per call. The store keeps no handle of its own, so a
    /// reopen of a poisoned database has only in-flight calls to wait for. `None` everywhere else.
    pub index_source: Option<IndexSource>,
    /// The module resolver an installed component backs, if the host set one ([`Store::with_module_resolver`]):
    /// the cross-file stitch asks it before the engine compiled into the core, so a `slim` build
    /// still resolves precise imports once the component is installed (ADR-0063).
    pub(crate) module_resolver: Option<std::sync::Arc<dyn crate::intel::module_seam::ModuleResolver>>,
    /// The document extractor an installed component backs, if the host set one
    /// ([`Store::with_document_extractor`]): the document pass asks it before the extractor compiled
    /// into the core, so a build without the extraction stack still reads documents once the
    /// component is installed (ADR-0063, #855).
    pub(crate) document_extractor: Option<std::sync::Arc<dyn crate::extract::doc_seam::DocumentExtractor>>,
    /// The embedder an installed `semantic` component backs, if the host set one
    /// ([`Store::with_embedder`]): the retrieval tier asks it before the embedder compiled into the
    /// core, so a build without the embedding stack still vectorises text once the component is
    /// installed (ADR-0063, #857).
    pub(crate) embedder: Option<std::sync::Arc<dyn crate::embed_seam::Embedder>>,
    /// The named-entity extractor an installed `semantic` component backs, if the host set one
    /// ([`Store::with_ner_extractor`]): document extraction asks it before the tier compiled into
    /// the core, so a build without `documents-ner` still stores entities (#854).
    pub(crate) ner_extractor: Option<std::sync::Arc<dyn crate::ner_seam::NerExtractor>>,
    /// The L1 namespace index (C#, Kotlin, Scala, PHP) the resolve stitch narrows imports with,
    /// kept for one scan generation so an incremental pass does not re-read every outline of a
    /// namespace language (see [`crate::intel::module_namespaces::NamespaceCache`]).
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    pub(crate) namespace_cache: crate::intel::module_namespaces::NamespaceCache,
    /// LanceDB-backed vector store. Lazy-opened on first document insert so a
    /// vanilla code-only scan doesn't pay the LanceDB startup cost.
    #[cfg(feature = "intelligence")]
    pub lance: Option<LanceStore>,
    /// Why the vector store could not be opened in this scan pass. The pass's later opens fail at
    /// once instead of each waiting out another holder of the store's open lock again.
    #[cfg(feature = "intelligence")]
    pub(crate) lance_unavailable: Option<String>,
    /// True when this open discarded a view index written under another schema (a release-minor
    /// bump): every blob that index referenced is now unreferenced, so the first scan of the
    /// rebuilt view should be followed by a blob sweep (see `Store::displaced_blobs_pending`).
    pub reset_stale_schema: bool,
    /// True when the fjall index was empty or just wiped (a partition-revision bump) while the file
    /// map was populated: symbol / call / reference reads would answer empty until a full scan
    /// rebuilds it. A writer open also empties the file map, in memory and on disk, so that scan
    /// re-extracts every file (blobs are reused by hash) instead of skipping them as unchanged over
    /// an empty index. A read-only open sets it for an index of an older schema, which it leaves
    /// untouched and unopened (`index_db` is `None`) for the scan to replace.
    pub index_rebuild_needed: bool,
    /// The view's per-view index of a release up to 0.33 is still on disk, its notes already in the
    /// group's store: [`Store::reap_legacy_index`] deletes it once a scan's free-space check passes.
    pub(super) legacy_index_adopted: bool,
    /// Paths whose vector rows are not written yet (see [`crate::store_pending`]).
    pub pending_vectors: crate::store_pending::PendingVectors,
    /// Document keys ([`doc_key`]) the file map stopped naming since the last document sweep, by
    /// [`Store::upsert_doc`] and [`Store::remove_doc`]: an incremental pass checks only these.
    pub(crate) dropped_doc_keys: Vec<String>,
    /// Declared last: fields drop in order, and the lock must outlive the index handle above.
    pub(super) _lock: Option<Box<dyn crate::store_lock_backend::WorkspaceLockGuard>>,
    /// The lock this store takes at open and again when a read-only store is upgraded to write.
    pub(crate) lock: crate::store_lock_backend::SharedLock,
}

#[cfg(not(feature = "unstable-internals"))]
pub struct Store {
    pub(crate) root: PathBuf,
    /// The workspace and group identities the store's directories are named by: derived from
    /// [`Store::root`] unless the host supplied them ([`Store::open_with_identity`]).
    pub(crate) identity: crate::workspace_id::StoreIdentity,
    pub(crate) basemind_dir: PathBuf,
    /// Directory holding the content-addressed blob cache (`<hash>.{fm,doc,rref,chunk}.msgpack`, flat
    /// or in the bucket named for the first two digits of its hash, by the namespace's layout:
    /// `store_blob_layout`).
    /// The GLOBAL blob store at `<data home>/cache/blobs/`, shared by every workspace on the
    /// machine, so byte-identical files across repositories/worktrees are extracted + embedded
    /// exactly once. Per-workspace state (views, LanceDB, lock) lives under [`Store::basemind_dir`].
    /// See [`crate::store_layout::global_blobs_dir`].
    ///
    /// Deprecated in favour of [`Store::blobs_dir`] and [`Store::blob_store`]: blobs are read and
    /// written through the store, so the field is only the namespace label the default filesystem
    /// store uses. Nothing in this workspace reads it; it stays public for embedders that do.
    #[deprecated(note = "use Store::blobs_dir() or Store::blob_store()")]
    pub(crate) blobs_dir: PathBuf,
    /// The blob store every blob read goes through: the filesystem store over
    /// [`Store::blobs_dir`] unless the host supplied one ([`Store::with_blob_store`]).
    pub(crate) blobs: crate::store_blob_backend::SharedBlobStore,
    /// Whether [`Store::blobs`] was supplied by the host, so the filesystem presence cache does not
    /// speak for it.
    pub(crate) blobs_injected: bool,
    /// Which blobs of [`Store::blobs_dir`] are in place, answered from memory
    /// ([`crate::store_blob_presence`]); shared with the sweeps that delete blobs.
    pub(crate) blob_presence: std::sync::Arc<crate::store_blob_presence::BlobPresence>,
    /// The data home this store was opened under: where the other workspaces of its group live.
    pub(crate) data_root: crate::data_root::DataRoot,
    /// Always `true` since the blob store went global: a standalone Store references only ONE
    /// workspace's index, so it can never enumerate the full live blob set across all workspaces.
    /// Auto-GC (boot + background) is therefore disabled here — reference-counted GC that spans
    /// every workspace is the daemon's job. Retained (rather than removed) so the auto-GC skip in
    /// `mcp::background::run_background_gc` and the boot path keep compiling unchanged.
    pub(crate) blobs_shared: bool,
    pub(crate) view_dir: PathBuf,
    pub(crate) view: String,
    pub(crate) index: Index,
    pub(crate) revision_snapshot: Option<crate::scanner_source::RevisionSnapshot>,
    pub(crate) revision_writer: bool,
    /// Which content hashes `index.files` holds, kept in step by [`Store::upsert`] / [`Store::remove`]
    /// so "does any file still hold this content" is a lookup, not a pass over the manifest. Mutate
    /// `index.files` through those two methods only.
    pub(super) hash_refs: HashRefs,
    /// The keys of `index.files`, `doc_files` and `doc_tombstones` in sorted order, kept in step by
    /// the mutators below so the entries under a directory are a range lookup. Mutate those maps
    /// through the store's methods only.
    pub(crate) key_order: KeyOrder,
    /// What `index` changed since its last flush, so a flush appends the changed entries instead of
    /// rewriting the whole file map (see [`file_map_log`]).
    pub(super) file_map: file_map_log::FileMapState,
    /// This view's handle on the group index (`cache/groups/<group>/index.fjall/`, ADR-0028). Every
    /// read and write goes through `IndexDb`, which is cheap to clone (internally Arc'd).
    /// `None` for a read-only open in a process that holds no handle on the group (ADR-0036):
    /// callers must handle the absence.
    pub(crate) index_db: Option<IndexDb>,
    /// Where a daemon-hosted read store borrows the index for each read (ADR-0042): the pool
    /// writer's current handle, looked up per call. The store keeps no handle of its own, so a
    /// reopen of a poisoned database has only in-flight calls to wait for. `None` everywhere else.
    pub(crate) index_source: Option<IndexSource>,
    /// The module resolver an installed component backs, if the host set one ([`Store::with_module_resolver`]):
    /// the cross-file stitch asks it before the engine compiled into the core, so a `slim` build
    /// still resolves precise imports once the component is installed (ADR-0063).
    pub(crate) module_resolver: Option<std::sync::Arc<dyn crate::intel::module_seam::ModuleResolver>>,
    /// The document extractor an installed component backs, if the host set one
    /// ([`Store::with_document_extractor`]): the document pass asks it before the extractor compiled
    /// into the core, so a build without the extraction stack still reads documents once the
    /// component is installed (ADR-0063, #855).
    pub(crate) document_extractor: Option<std::sync::Arc<dyn crate::extract::doc_seam::DocumentExtractor>>,
    /// The embedder an installed `semantic` component backs, if the host set one
    /// ([`Store::with_embedder`]): the retrieval tier asks it before the embedder compiled into the
    /// core, so a build without the embedding stack still vectorises text once the component is
    /// installed (ADR-0063, #857).
    pub(crate) embedder: Option<std::sync::Arc<dyn crate::embed_seam::Embedder>>,
    /// The named-entity extractor an installed `semantic` component backs, if the host set one
    /// ([`Store::with_ner_extractor`]): document extraction asks it before the tier compiled into
    /// the core, so a build without `documents-ner` still stores entities (#854).
    pub(crate) ner_extractor: Option<std::sync::Arc<dyn crate::ner_seam::NerExtractor>>,
    /// The L1 namespace index (C#, Kotlin, Scala, PHP) the resolve stitch narrows imports with,
    /// kept for one scan generation so an incremental pass does not re-read every outline of a
    /// namespace language (see [`crate::intel::module_namespaces::NamespaceCache`]).
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    pub(crate) namespace_cache: crate::intel::module_namespaces::NamespaceCache,
    /// LanceDB-backed vector store. Lazy-opened on first document insert so a
    /// vanilla code-only scan doesn't pay the LanceDB startup cost.
    #[cfg(feature = "intelligence")]
    pub(crate) lance: Option<LanceStore>,
    /// Why the vector store could not be opened in this scan pass. The pass's later opens fail at
    /// once instead of each waiting out another holder of the store's open lock again.
    #[cfg(feature = "intelligence")]
    pub(crate) lance_unavailable: Option<String>,
    /// True when this open discarded a view index written under another schema (a release-minor
    /// bump): every blob that index referenced is now unreferenced, so the first scan of the
    /// rebuilt view should be followed by a blob sweep (see `Store::displaced_blobs_pending`).
    pub(crate) reset_stale_schema: bool,
    /// True when the fjall index was empty or just wiped (a partition-revision bump) while the file
    /// map was populated: symbol / call / reference reads would answer empty until a full scan
    /// rebuilds it. A writer open also empties the file map, in memory and on disk, so that scan
    /// re-extracts every file (blobs are reused by hash) instead of skipping them as unchanged over
    /// an empty index. A read-only open sets it for an index of an older schema, which it leaves
    /// untouched and unopened (`index_db` is `None`) for the scan to replace.
    pub(crate) index_rebuild_needed: bool,
    /// The view's per-view index of a release up to 0.33 is still on disk, its notes already in the
    /// group's store: [`Store::reap_legacy_index`] deletes it once a scan's free-space check passes.
    pub(super) legacy_index_adopted: bool,
    /// Paths whose vector rows are not written yet (see [`crate::store_pending`]).
    pub(crate) pending_vectors: crate::store_pending::PendingVectors,
    /// Document keys ([`doc_key`]) the file map stopped naming since the last document sweep, by
    /// [`Store::upsert_doc`] and [`Store::remove_doc`]: an incremental pass checks only these.
    pub(crate) dropped_doc_keys: Vec<String>,
    /// Declared last: fields drop in order, and the lock must outlive the index handle above.
    pub(super) _lock: Option<Box<dyn crate::store_lock_backend::WorkspaceLockGuard>>,
    /// The lock this store takes at open and again when a read-only store is upgraded to write.
    pub(crate) lock: crate::store_lock_backend::SharedLock,
}
