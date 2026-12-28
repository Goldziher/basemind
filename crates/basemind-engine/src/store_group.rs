//! The store side of the group index (ADR-0028): the group lock, and the checks that tie a view's
//! file map to the group database.
//!
//! A file map names the incarnation of the group database it was written against and the id the
//! group gave its view. A map naming another incarnation or id, or a seal generation the view never
//! reached, describes rows that are gone: the map is emptied and the view's rows are cleared. The
//! group database and every other view stay.

use std::path::Path;
use std::sync::Arc;

use super::{Index, LockHolder, QUERY_WAIT, Store, StoreError, acquire_lock_as, acquire_lock_waiting_as};
use crate::data_root::DataRoot;
use crate::index::group::{GroupDb, GroupLock};
use crate::index::{IndexDb, IndexError};
use crate::store_layout::group_db_dir_in;
use crate::workspace_id::StoreIdentity;

fn memory_store_dir_of(identity: &StoreIdentity) -> std::path::PathBuf {
    DataRoot::current().memory_store_dir_of(&identity.group)
}

/// File in the group directory naming the checkout that keyed it, for diagnostics.
const GROUP_MARKER_FILE: &str = "group.json";

/// The field of the group marker holding the index format.
const INDEX_FORMAT_FIELD: &str = "index_format";

/// Take the group lock for `holder`, as a guard the group database keeps.
fn take_lock(dir: &Path, holder: LockHolder) -> Result<GroupLock, StoreError> {
    std::fs::create_dir_all(dir).map_err(|source| StoreError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    Ok(Box::new(acquire_lock_as(dir, holder)?))
}

/// [`GroupDb::open_shared`] on this binary's database in `group_dir`, under the group lock taken for
/// `holder`. A lock held by another process is reported as the store's [`StoreError::Locked`],
/// naming the holder.
fn open_locked(group_dir: &Path, holder: LockHolder) -> Result<Arc<GroupDb>, StoreError> {
    let mut refused = None;
    let opened = GroupDb::open_shared(&group_db_dir_in(group_dir), || {
        take_lock(group_dir, holder).map_err(|error| {
            refused = Some(error);
            IndexError::Fjall(fjall::Error::Locked)
        })
    });
    match (opened, refused) {
        (Err(_), Some(error)) => Err(error),
        (opened, _) => Ok(opened?),
    }
}

/// [`open_locked`], retrying a fjall `Locked`: with the group lock held, fjall's own directory lock
/// can only be held by a handle shutting down.
fn open_with_retry(group_dir: &Path, holder: LockHolder) -> Result<Arc<GroupDb>, StoreError> {
    let mut attempt = 0;
    loop {
        match open_locked(group_dir, holder) {
            Err(StoreError::Index(IndexError::Fjall(fjall::Error::Locked))) if attempt < super::INDEX_OPEN_RETRIES => {
                attempt += 1;
                std::thread::sleep(super::INDEX_OPEN_BACKOFF);
            }
            opened => return opened,
        }
    }
}

/// The format of the group index a writer last opened in the group directory `dir`
/// ([`crate::version::INDEX_FORMAT`]), as its marker records it; `None` for a marker written before
/// the field, or none. `basemind upgrade --plan` reads it: the index itself cannot be read without
/// opening it, which writes.
pub(crate) fn recorded_index_format(dir: &Path) -> Option<u32> {
    let bytes = std::fs::read(dir.join(GROUP_MARKER_FILE)).ok()?;
    let marker: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    u32::try_from(marker.get(INDEX_FORMAT_FIELD)?.as_u64()?).ok()
}

/// Record which checkout keyed the group, and the index format opened in it. Written once, and again
/// when a binary of another index format opens the group. Best-effort: diagnostics and the upgrade
/// plan only.
fn write_group_marker(dir: &Path, root: &Path) {
    let path = dir.join(GROUP_MARKER_FILE);
    if path.exists() && recorded_index_format(dir) == Some(crate::version::INDEX_FORMAT) {
        return;
    }
    let main_root = crate::git::Repo::discover(root)
        .map(|repo| repo.main_worktree_root())
        .unwrap_or_else(|_| root.to_path_buf());
    let marker = serde_json::json!({
        "main_root": main_root.to_string_lossy(),
        (INDEX_FORMAT_FIELD): crate::version::INDEX_FORMAT,
    });
    let _ = std::fs::write(path, marker.to_string());
}

/// The group database of `root`, opened for a writer: this process's handle, or a new one under the
/// group lock. A database found damaged is rebuildable cache and is replaced.
fn open_group_for_writer(
    root: &Path,
    identity: &StoreIdentity,
    holder: LockHolder,
) -> Result<Arc<GroupDb>, StoreError> {
    let dir = DataRoot::current().group_index_dir_of(&identity.group);
    let group = match open_with_retry(&dir, holder) {
        Err(StoreError::Index(IndexError::Corrupt(error))) => {
            tracing::warn!(%error, dir = %dir.display(), "group index is damaged; discarding it for a rebuild");
            crate::index::durability::discard_index(&group_db_dir_in(&dir))?;
            open_with_retry(&dir, holder)?
        }
        opened => opened?,
    };
    write_group_marker(&dir, root);
    Ok(group)
}

/// Whether `index` was written against `db`'s view of `group`: the same incarnation and view id,
/// and no seal generation beyond the view's.
fn file_map_matches(index: &Index, group: &GroupDb, db: &IndexDb, view_id: u32) -> Result<bool, StoreError> {
    Ok(index.group_incarnation == group.incarnation()
        && index.view_id == view_id
        && index.generation <= db.scan_generation()?)
}

/// Point `index` at `db`'s view, emptying it (and clearing the view's rows) when it describes rows
/// the view does not hold. Returns whether a full scan must rebuild the view.
fn reconcile(index: &mut Index, group: &GroupDb, db: &IndexDb, view_id: u32, view: &str) -> Result<bool, StoreError> {
    let mut rebuild = false;
    if !file_map_matches(index, group, db, view_id)? {
        if !index.files.is_empty() || index.generation > 0 {
            tracing::warn!(
                view,
                "file map does not match the group index (another incarnation, view or generation); rebuilding the view"
            );
        }
        db.clear_for_rebuild()?;
        rebuild = !index.files.is_empty();
        if rebuild {
            index.empty_for_rebuild();
        }
        index.generation = 0;
    }
    index.group_incarnation = group.incarnation();
    index.view_id = view_id;
    Ok(rebuild || index.rebuild_pending)
}

/// The writer open of a view in the group layout: the group database, the view's id (allocated on
/// first use) and the reconciled file map. The view's database of its own, left by the per-view
/// layout is replaced by the group index. Notes an older build kept in it move to the group's notes
/// store first; while that store cannot take them, the database is kept. The database is not
/// deleted here: the returned flag says it is ready to go ([`Store::reap_legacy_index`]), which a
/// scan does once its free-space check has passed, so a refusal leaves the old release's index.
pub(super) fn open_index_for_writer(
    root: &Path,
    identity: &StoreIdentity,
    view: &str,
    view_dir: &Path,
    index: &mut Index,
    holder: LockHolder,
    unowned_revision: bool,
) -> Result<(IndexDb, bool, bool), StoreError> {
    let group = if unowned_revision {
        let dir = DataRoot::current().group_index_dir_of(&identity.group);
        let group = open_with_retry(&dir, holder)?;
        if view_dir
            .join(crate::index::INDEX_DIR)
            .try_exists()
            .map_err(|source| StoreError::Io {
                path: view_dir.to_owned(),
                source,
            })?
            || group
                .view_id(identity.workspace.as_str(), view)?
                .is_some_and(|id| group.view_has_rows(id))
        {
            return Err(StoreError::RevisionViewUnowned { view: view.to_owned() });
        }
        write_group_marker(&dir, root);
        group
    } else {
        open_group_for_writer(root, identity, holder)?
    };
    let claim = group.claim_view(identity.workspace.as_str(), view)?;
    let view_id = claim.id();
    let db = group.open_claimed(claim, &memory_store_dir_of(identity), false)?;
    let mut legacy_adopted = false;
    if view_dir.join(crate::index::INDEX_DIR).exists() {
        if db.adopt_legacy_view_notes(view_dir)? {
            legacy_adopted = true;
        } else {
            tracing::warn!(
                view,
                "the notes store cannot take this view's notes yet; its old index is kept until it can"
            );
        }
    }
    let rebuild = reconcile(index, &group, &db, view_id, view)?;
    Ok((db, rebuild, legacy_adopted))
}

/// How a read-only open may reach the group database when its process holds no handle on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadAccess {
    /// Only through a handle the process already holds: a long-lived reader (`serve` beside a
    /// writer) must never hold the group lock, or every writer of the group would wait on it.
    HeldHandle,
    /// Also by taking the group lock, waiting a bounded time for it, and opening the database for
    /// reading only, for the length of one CLI command run with no daemon (ADR-0036 rule 3).
    BriefLock,
}

/// The group database opened for a one-shot query: under the group lock, by an open that writes no
/// row. A lock held by another one-shot query is waited for up to [`QUERY_WAIT`], so concurrent
/// queries queue instead of degrading. `None` when a long-lived writer holds the lock, the lock is
/// still held after the wait (serve from blobs), the database does not exist, or no writer has
/// opened it yet.
fn open_group_for_query(dir: &Path) -> Result<Option<Arc<GroupDb>>, StoreError> {
    let db_dir = group_db_dir_in(dir);
    if !db_dir.join(crate::index::INDEX_DIR).is_dir() {
        return Ok(None);
    }
    let lock = match super::try_acquire_lock_as(dir, LockHolder::Query) {
        Ok(lock) => lock,
        Err(StoreError::Locked { holder: Some(meta), .. })
            if crate::store_lock::embed_yield::held_by_worker(&meta.command) =>
        {
            // The background pass asks to be waited for rather than answered around: it gives the
            // lock up at its next file boundary.
            match crate::store_lock::embed_yield::wait_for_worker(dir, || {
                super::try_acquire_lock_as(dir, LockHolder::Query)
            }) {
                Ok(lock) => lock,
                Err(StoreError::Locked { .. }) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        // Another one-shot query: it holds the lock for one command, so this query waits its turn,
        // and only a lock still held after the wait is served from blobs.
        Err(StoreError::Locked { .. }) if crate::store_lock::held_by_query(dir) => {
            match acquire_lock_waiting_as(dir, LockHolder::Query, QUERY_WAIT) {
                Ok(lock) => lock,
                Err(StoreError::Locked { .. }) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        // A long-lived writer (`serve`, `watch`, a scan) will not let go for this query: serve from
        // blobs at once, so the caller can name the daemon that would answer.
        Err(StoreError::Locked { .. }) => return Ok(None),
        Err(error) => return Err(error),
    };
    match GroupDb::open_shared_for_reading(&db_dir, Box::new(lock)) {
        Ok(group) => Ok(group),
        Err(IndexError::Fjall(fjall::Error::Locked)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl Store {
    /// Open another view of a group this process already holds open, such as a revision view beside
    /// the working view a query is reading. Unlike [`Store::open_read_only`] it may read the group
    /// index while this process holds the workspace write lock: the group handle is ours, so the
    /// read takes no lock and writes nothing. `identity` is the one the holding workspace opened
    /// under, so the view is read from the cache directory and group that workspace writes. A second
    /// *session* still opens with [`Store::open_read_only`] and stays blob-only while a writer holds
    /// the group (ADR-0042).
    pub(crate) fn open_held_view(root: &Path, view: &str, identity: StoreIdentity) -> Result<Self, StoreError> {
        Self::open_read_only_inner(root, view, Some(ReadAccess::HeldHandle), identity, true)
    }
}

/// Whether this process already holds the repository group's database. A read of another view may
/// then open that view's index even while this process holds the workspace write lock for a scan:
/// the group is already open, and the read takes no lock and writes nothing.
pub(crate) fn group_is_held(identity: &StoreIdentity) -> bool {
    let dir = DataRoot::current().group_index_dir_of(&identity.group);
    GroupDb::shared(&group_db_dir_in(&dir)).is_some()
}

/// The read-only open of a view. Opening the group database as a writer does (journal flush,
/// schema stamp, incarnation, wipe) is never done here: an open without the workspace lock writes
/// nothing (ADR-0030 rule 26). `access` says whether a process holding no handle may open the
/// database for reading under a briefly held group lock. `Ok(None)` serves from blobs: no handle,
/// the view was never scanned into the group, or its file map does not match the group. The second
/// value says whether a scan owes the view a rebuild.
pub(super) fn open_index_read_only(
    identity: &StoreIdentity,
    view: &str,
    index: &Index,
    access: ReadAccess,
) -> Result<(Option<IndexDb>, bool), StoreError> {
    let dir = DataRoot::current().group_index_dir_of(&identity.group);
    let held = GroupDb::shared(&group_db_dir_in(&dir));
    let group = match (held, access) {
        (Some(group), _) => group,
        (None, ReadAccess::HeldHandle) => return Ok((None, false)),
        (None, ReadAccess::BriefLock) => match open_group_for_query(&dir) {
            Ok(Some(group)) => group,
            Ok(None) => return Ok((None, false)),
            Err(StoreError::Index(IndexError::NeedsRescan { .. })) => return Ok((None, !index.files.is_empty())),
            Err(error) => return Err(error),
        },
    };
    let Some(claim) = group.claim_existing_view(identity.workspace.as_str(), view)? else {
        return Ok((None, !index.files.is_empty()));
    };
    let view_id = claim.id();
    let db = group.open_claimed(claim, &memory_store_dir_of(identity), true)?;
    // A view with no file map yet claims nothing, so it is read as it stands, as a view with a
    // database of its own is. ~keep
    let claims_nothing = index.group_incarnation == 0 && index.files.is_empty() && index.generation == 0;
    if !claims_nothing && !file_map_matches(index, &group, &db, view_id)? {
        return Ok((None, !index.files.is_empty()));
    }
    Ok((Some(db), false))
}

/// How long a reopen waits for the other handles on the group database to be dropped.
const REOPEN_RELEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const REOPEN_RELEASE_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// A fresh handle on `view` of `root`'s group, for a store whose handle was poisoned and dropped. A
/// handle still open elsewhere in this process would be handed back by the registry, so the reopen
/// waits for every one to drop and fails with [`IndexError::StillOpen`] when one outlives the wait.
pub(super) fn reopen_view(identity: &StoreIdentity, view: &str) -> Result<IndexDb, IndexError> {
    let dir = DataRoot::current().group_index_dir_of(&identity.group);
    let deadline = std::time::Instant::now() + REOPEN_RELEASE_WAIT;
    let db_dir = group_db_dir_in(&dir);
    while GroupDb::shared(&db_dir).is_some() {
        if std::time::Instant::now() >= deadline {
            return Err(IndexError::StillOpen { dir: db_dir });
        }
        std::thread::sleep(REOPEN_RELEASE_POLL);
    }
    let group = open_with_retry(&dir, LockHolder::Maintenance).map_err(|error| match error {
        StoreError::Index(error) => error,
        StoreError::Locked { .. } => IndexError::Fjall(fjall::Error::Locked),
        other => IndexError::Io {
            path: dir.clone(),
            source: std::io::Error::other(other.to_string()),
        },
    })?;
    let claim = group.claim_view(identity.workspace.as_str(), view)?;
    group.open_claimed(claim, &memory_store_dir_of(identity), false)
}
