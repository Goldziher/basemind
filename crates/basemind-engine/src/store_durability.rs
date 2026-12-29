//! Recovery for a store whose Fjall index fell behind its file map: the writer open's check, and
//! its in-place form for a store opened read-only and then scanned into.
//!
//! Either way the rebuilt index counts its generations from 0 again, so the emptied file map is
//! written at once. A file map that still listed every file would otherwise wait on disk for the new
//! count to reach its generation (each flush seals the index before the write that can fail) and then
//! vouch for a rebuild that never finished.

use std::path::Path;

use super::{HashRefs, Index, KeyOrder, LockHolder, Store, StoreError, ViewOnOpen};
use crate::index::IndexDb;

/// Why a whole-tree pass is owed: each is a state an incremental pass does not repair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullScanReason {
    /// The index is owed a rebuild (it was wiped, or its format changed).
    RebuildPending,
    /// The index lists no file yet.
    EmptyIndex,
    /// A scan of this workspace never finished, so its blobs are to be verified, which only a
    /// full pass does.
    BlobsUnverified,
}

impl FullScanReason {
    /// Whether a rescan of named paths must run over the whole tree instead: scanning only those
    /// paths would leave the index wrong. Blobs owed a verification are not such a state: the named
    /// paths are verified as they are scanned, and the rest wait for the next whole-tree pass.
    /// Widening them made every named rescan of a large tree a full pass, which a client's timeout
    /// cancelled before it could withdraw the request, so the next named rescan widened again.
    pub fn widens_named_paths(self) -> bool {
        !matches!(self, Self::BlobsUnverified)
    }

    /// The reason as a sentence a rescan response carries.
    pub fn explain(self) -> &'static str {
        match self {
            Self::RebuildPending => "the index is owed a rebuild",
            Self::EmptyIndex => "the index is empty",
            Self::BlobsUnverified => "an earlier scan never finished, so its blobs are to be verified",
        }
    }
}

/// Open the group index of `view` for a writer, reconciling the file map `index` with it (see
/// [`super::group`]). Returns the handle, whether a full scan must rebuild the view (in which
/// case `index` lists no files any more) and whether the view's per-view index of an older release
/// is ready to be reaped.
pub(crate) fn open_index_for_writer(
    root: &Path,
    identity: &crate::workspace_id::StoreIdentity,
    view: &str,
    view_dir: &Path,
    index: &mut Index,
    holder: LockHolder,
    unowned_revision: bool,
) -> Result<(IndexDb, bool, bool), StoreError> {
    super::group::open_index_for_writer(root, identity, view, view_dir, index, holder, unowned_revision)
}

/// Remove the file map of a view written for an earlier blob store layout, or one of this version
/// that does not decode. A map whose version cannot be read (`why`) is set aside instead of
/// deleted. The caller holds the workspace lock.
///
/// The view's rows need no discard here: the emptied map names no group incarnation, so the writer
/// open that follows clears them ([`super::group::open_index_for_writer`]). That open also moves the
/// memory notes an index of the per-view layout may still hold to the group store before it deletes
/// that index; deleting it here, first, lost them.
pub(super) fn discard_view_of_a_stale_layout(view_dir: &Path, why: &StoreError) -> Result<(), StoreError> {
    if super::file_map::sets_aside(why) {
        super::file_map::set_aside_unreadable_map(view_dir)?;
    } else {
        super::wipe_view(view_dir)?;
    }
    Ok(())
}

/// What a reader is told when [`Store::rescan_owed`]: one line, naming the command that fixes it.
pub const RESCAN_OWED: &str = "the code index of this workspace must be rebuilt (an older basemind wrote it, or a \
     rebuild was interrupted): run `basemind scan` (MCP: `index_rescan`). Until then symbol, reference and call \
     queries answer from cached blobs or come back empty";

impl Index {
    /// Forget every file so a full scan re-indexes them, and record that it must. The hashes the
    /// files held stay pinned for the blob sweep: the rebuild reads those blobs, and an emptied
    /// map would otherwise leave them unreferenced for as long as the rebuild takes.
    pub(super) fn empty_for_rebuild(&mut self) {
        self.rebuild_pins
            .extend(self.files.drain().map(|(_, entry)| entry.hash_hex));
        self.rebuild_pins.sort_unstable();
        self.rebuild_pins.dedup();
        self.rebuild_pending = true;
    }

    /// A full pass re-indexed every file: the rebuild is done and its pins are released.
    pub(crate) fn rebuild_done(&mut self) {
        self.rebuild_pending = false;
        self.rebuild_pins = Vec::new();
    }
}

impl Store {
    pub(super) fn flush_sealing(&mut self, ends_rows_pass: bool, delta: bool) -> Result<(), StoreError> {
        crate::scanner_source::fence_revision_flush(self)?;
        self.pending_vectors.persist(&self.view_dir)?;
        if let Some(db) = self.index_db.as_ref() {
            self.index.generation = db.seal_scan(self.index.generation)?;
        }
        self.file_map.write(&self.view_dir, &self.index, delta)?;
        // The record ends only once the map that lists the pass's rows is written: a stop between the
        // seal and the map write must leave it open, so the next pass looks for the unlisted rows. A
        // failed map write returns above with the record still open.
        if ends_rows_pass && let Some(db) = self.index_db.as_ref() {
            db.end_empty_rows_pass()?;
        }
        crate::cache_activity::note_write();
        self.publish_live_keys();
        Ok(())
    }

    /// Open a view (`working`, `staged`, or `rev-<sha7>`). A revision view defers writer recovery
    /// until a scan supplies and validates its full revision ID.
    pub fn open(root: &Path, view: &str) -> Result<Self, StoreError> {
        Self::open_with_holder(root, view, LockHolder::Maintenance)
    }

    /// Like [`Store::open`] but records which command (`serve` / `watch` / `scan` / `rescan`)
    /// is taking the lock, so a concurrent acquirer's contention error names the live holder.
    pub fn open_with_holder(root: &Path, view: &str, holder: LockHolder) -> Result<Self, StoreError> {
        Self::open_with_identity(root, view, holder, super::StoreIdentity::from_root(root))
    }

    /// [`Store::open_with_holder`] under a host-supplied `identity`: the cache directory, the lock,
    /// `status.json`, the group index and the memory store are named by it, not by `root`. The same
    /// identity opened at two paths reuses one index; two identities at one path never share rows.
    pub fn open_with_identity(
        root: &Path,
        view: &str,
        holder: LockHolder,
        identity: super::StoreIdentity,
    ) -> Result<Self, StoreError> {
        Self::open_with_lock(root, view, holder, identity, super::SharedLock::default())
    }

    /// [`Store::open_with_identity`] taking the workspace lock through `lock`: acquired once at open,
    /// or when a revision view starts a scan, and released when the store drops. A lock that refuses
    /// fails the open with the store-busy error ([`StoreError::Locked`]).
    pub fn open_with_lock(
        root: &Path,
        view: &str,
        holder: LockHolder,
        identity: super::StoreIdentity,
        lock: super::SharedLock,
    ) -> Result<Self, StoreError> {
        Self::open_with_expected_revision(root, view, holder, identity, lock, None)
    }

    internal_method!(
        /// Open a revision writer as `revision`, checking ownership before recovering its cache.
        fn open_revision_with_lock(
            root: &Path,
            view: &str,
            identity: crate::store::StoreIdentity,
            lock: crate::store::SharedLock,
            revision: &str,
        ) -> Result<Self, StoreError> {
            Self::open_with_expected_revision(root, view, LockHolder::Scan, identity, lock, Some(revision))
        }
    );

    /// Delete the per-view index of an older release that the writer open found and adopted the
    /// notes of. A scan calls it once its free-space check has passed: the open must not, or a
    /// refused scan would leave no usable index under either release (issue #438). A no-op without
    /// one.
    pub(crate) fn reap_legacy_index(&mut self) -> Result<(), StoreError> {
        if std::mem::take(&mut self.legacy_index_adopted) {
            crate::index::durability::discard_index(&self.view_dir)?;
        }
        Ok(())
    }

    /// Whether the index cannot answer until a scan rebuilds it: this open found an index it must
    /// not serve, or the file map records a rebuild that never finished.
    pub fn rescan_owed(&self) -> bool {
        self.index_rebuild_needed || self.index.rebuild_pending
    }

    /// Write the file map [`open_index_for_writer`] emptied, before any scan can die over the full
    /// one (see the module docs). [`Store::index_rebuild_needed`] stays set for the scan that follows.
    pub(super) fn persist_file_map_emptied_on_open(&mut self) -> Result<(), StoreError> {
        if self.index_rebuild_needed {
            self.flush()?;
        }
        Ok(())
    }

    /// Whether this store was opened holding the workspace lock, or has taken it since: only then
    /// may this process create or rebuild the workspace's vector store.
    #[cfg(test)]
    pub(crate) fn holds_writer_lock(&self) -> bool {
        self._lock.is_some()
    }

    /// Whether an incremental scan would be wrong for this store: see [`Self::full_scan_reason`].
    pub fn needs_full_scan(&self) -> bool {
        self.full_scan_reason().is_some()
    }

    /// Why a rescan of named paths must run over the whole tree instead, or `None` when scanning
    /// them alone is right: [`Self::full_scan_reason`] narrowed by [`FullScanReason::widens_named_paths`].
    pub fn named_paths_full_scan_reason(&self) -> Option<FullScanReason> {
        self.full_scan_reason().filter(|reason| reason.widens_named_paths())
    }

    /// Why an incremental scan would be wrong for this store, or `None` when it would not: a rebuild
    /// is pending, the file map lists nothing, or its blobs are to be verified, which only a full
    /// pass does. The pending rebuild is read from the file map itself ([`Index::rebuild_pending`]),
    /// so it outlives a process that died between writing the emptied map and finishing the rebuild
    /// scan, whatever else the map still lists: the rebuild empties `files` only, and a store with
    /// documents would otherwise pass for scanned.
    pub fn full_scan_reason(&self) -> Option<FullScanReason> {
        crate::scan_evidence::settle_dead_hosts();
        if self.index_rebuild_needed || self.index.rebuild_pending {
            Some(FullScanReason::RebuildPending)
        } else if self.index.files.is_empty() && self.index.doc_files.is_empty() {
            Some(FullScanReason::EmptyIndex)
        } else if crate::scan_evidence::blobs_need_verifying(&self.basemind_dir) {
            Some(FullScanReason::BlobsUnverified)
        } else {
            None
        }
    }

    /// Take the workspace lock for a scan into a store opened without it, and keep it. Refused with
    /// [`StoreError::Locked`] while another process holds it: a scan in place beside that writer
    /// raced it on the file map, and through a store with no index handle recorded files in the map
    /// whose rows it never wrote. Returns whether it took the lock, which a store already holding it
    /// does not.
    pub(crate) fn take_writer_lock(&mut self) -> Result<bool, StoreError> {
        if self._lock.is_some() {
            return Ok(false);
        }
        self._lock = Some(self.lock.acquire(&self.basemind_dir, super::LockHolder::Rescan)?);
        Ok(true)
    }

    /// Open, for the scan about to write into this store, the group index a read-only open did not
    /// hold (ADR-0036 rule 3), or one beside a file map of another schema or blob layout. The file
    /// map is read again under the lock, since the one loaded at open may be an earlier writer's,
    /// and gets the reconciliation a writer open gives it, written at once. A no-op for a store that
    /// has an index handle.
    ///
    /// The open may wipe and rewrite, so it runs under the workspace lock a writer open holds. A
    /// store opened read-only has none: it is taken here and kept, and the scan is refused with
    /// [`StoreError::Locked`] while another process holds it.
    pub(crate) fn open_index_owed_to_scan(&mut self, revision: Option<&str>) -> Result<(), StoreError> {
        if revision.is_none() && self.view.starts_with("rev-") {
            return Err(StoreError::RevisionViewRequiresRevision {
                view: self.view.clone(),
            });
        }
        self.take_writer_lock()?;
        let scoped = revision
            .map(|revision| {
                let on_open = super::file_map::view_on_open(&self.view_dir);
                let unowned =
                    crate::scanner_source::check_revision_open(&self.view, &self.view_dir, revision, &on_open)?;
                Ok::<_, StoreError>((on_open, unowned))
            })
            .transpose()?;
        if let Some(db) = self.index_db.as_ref() {
            if let (Some((on_open, unowned)), Some(revision)) = (scoped, revision) {
                if let ViewOnOpen::Refuse(error) = on_open {
                    return Err(error);
                }
                if unowned
                    && db
                        .group
                        .as_ref()
                        .is_none_or(|view| view.group.view_has_rows(view.view_id))
                {
                    return Err(StoreError::RevisionViewUnowned {
                        view: self.view.clone(),
                    });
                }
                crate::scanner_source::claim_revision_owner(self, revision)?;
            }
            return Ok(());
        }
        let (on_open, unowned_revision) =
            scoped.unwrap_or_else(|| (super::file_map::view_on_open(&self.view_dir), false));
        self.ensure_dirs()?;
        if revision.is_some() && !unowned_revision && !matches!(&on_open, ViewOnOpen::Refuse(_)) {
            crate::scanner_source::mark_revision_in_progress(&self.view_dir)?;
        }
        let mut index = match on_open {
            ViewOnOpen::Keep(index) => *index,
            ViewOnOpen::Absent => Index::empty(),
            ViewOnOpen::OlderSchema { .. } => {
                self.reset_stale_schema = true;
                super::wipe_view(&self.view_dir)?;
                Index::empty()
            }
            ViewOnOpen::Discard(error) => {
                self.reset_stale_schema = true;
                discard_view_of_a_stale_layout(&self.view_dir, &error)?;
                Index::empty()
            }
            ViewOnOpen::Refuse(error) => return Err(error),
        };
        let (index_db, rebuild_needed, legacy_adopted) = open_index_for_writer(
            &self.root,
            &self.identity,
            &self.view,
            &self.view_dir,
            &mut index,
            super::LockHolder::Rescan,
            unowned_revision,
        )?;
        self.index = index;
        self.file_map.force_full();
        self.index_rebuild_needed |= rebuild_needed;
        self.legacy_index_adopted |= legacy_adopted;
        self.hash_refs = HashRefs::of(&self.index.files);
        self.key_order = KeyOrder::of(&self.index);
        self.index_db = Some(index_db);
        if let Some(revision) = revision {
            crate::scanner_source::claim_revision_owner(self, revision)?;
        }
        self.flush()
    }

    /// Whether the file map vouches for a scan generation the index never sealed (see
    /// [`crate::index::durability`]). `false` for a store with no index handle.
    pub(crate) fn index_is_behind_file_map(&self) -> Result<bool, StoreError> {
        match self.index_db.as_ref() {
            Some(db) => Ok(self.index.generation > db.scan_generation()?),
            None => Ok(false),
        }
    }

    /// Take the recovery [`Store::open_with_holder`] takes for an index behind its file map, on a
    /// store that is already open: empty the index and forget the file map, so the scan that follows
    /// re-indexes every file (from its cached blob) instead of skipping it as unchanged over rows
    /// the index lost. The emptied file map is written before returning (see the module docs).
    /// Returns whether it did; the caller must then run a full scan.
    ///
    /// The index is emptied in place rather than discarded: clones of the handle may be live, and a
    /// reopen fails while one is.
    pub(crate) fn rebuild_index_if_behind(&mut self) -> Result<bool, StoreError> {
        if !self.index_is_behind_file_map()? {
            return Ok(false);
        }
        tracing::warn!(
            view = %self.view,
            "code index is older than its file map (unclean shutdown); rebuilding it"
        );
        if let Some(db) = self.index_db.as_ref() {
            db.clear_for_rebuild()?;
        }
        self.index.empty_for_rebuild();
        self.file_map.force_full();
        self.hash_refs = HashRefs::of(&self.index.files);
        self.key_order = KeyOrder::of(&self.index);
        self.index.generation = 0;
        self.flush()?;
        Ok(true)
    }
}
