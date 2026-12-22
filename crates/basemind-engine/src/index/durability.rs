//! The scan-generation stamp that ties the Fjall index to the file map (`index.msgpack`).
//!
//! Batch commits reach the OS but are not fsynced, while the file map is. After a power loss the
//! file map could therefore name a file as indexed and unchanged whose rows never reached the disk,
//! and every later scan skipped that file. [`IndexDb::seal_scan`] closes the window from the index
//! side: it stamps a generation and fsyncs the journal in one batch, and the caller writes the same
//! number into the file map only afterwards. An index whose stamp is below the file map's lost the
//! tail of its journal and is rebuilt: discarded by a writer open (`Store::open_with_holder`),
//! emptied in place by a scan into a store that was opened without one
//! (`Store::rebuild_index_if_behind`). [`IndexDb::seal_scan`] refuses to stamp such an index, so no
//! path can make the two sides agree again without that rebuild.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use fjall::{Keyspace, PersistMode};

use super::view::Part;
use super::{INDEX_DIR, INDEX_SCHEMA_VER, IndexDb, IndexError, META_SCHEMA_VER};
use crate::path::RelPath;

const META_SCAN_GENERATION: &[u8] = b"scan_generation";
/// Whether a pass that writes rows is open (see [`IndexDb::open_rows_pass`]): [`ROWS_PASS_OPEN`]
/// from before its first row until the seal of the flush that ends it writes [`ROWS_PASS_ENDED`].
const META_ROWS_UNLISTED: &[u8] = b"rows_unlisted";
const ROWS_PASS_OPEN: [u8; 1] = [1];
const ROWS_PASS_ENDED: [u8; 1] = [0];
/// Paths whose rows one commit removes when an interrupted pass is cleaned up.
const PURGE_PATHS_PER_COMMIT: usize = 256;
/// Name prefix of an index directory renamed aside by [`discard_dir`] and not yet deleted.
pub(crate) const DISCARD_PREFIX: &str = "index.fjall.discard-";

/// Sealed journals fjall keeps only until every keyspace they cover has flushed. `meta` and the
/// other lightly written keyspaces never fill a memtable on their own, so without a flush of every
/// keyspace one straggler keeps each sealed journal (64 MiB preallocated) alive for good.
const RECLAIM_SEALED_JOURNALS: usize = 1;

/// Unflushed memtable bytes an index may keep once a pass has ended. fjall flushes a memtable only
/// when it reaches its keyspace's `max_memtable_size` (4 to 16 MiB, `KEYSPACE_MEMTABLE_BYTES`),
/// so a daemon whose rescans keep rewriting a small repository's rows holds every keyspace's
/// memtable growing toward its own ceiling, over 100 MiB of heap in all, for as long as it runs.
/// A soak of the daemon grew its heap by about 2.7 MiB/min in memtable entries this way.
const SETTLED_WRITE_BUFFER_BYTES: u64 = 8 * 1_024 * 1_024;

/// On-disk size up to which a keyspace [`IndexDb::settle_write_buffer`] flushed is compacted back
/// into one table. Each flush adds a level-0 table, and leveled compaction merges them only at four,
/// so a small keyspace flushed every few minutes would hold several tables, each an open descriptor
/// and a set of cached blocks; at this size the rewrite costs less than the flush that preceded it.
const SMALL_KEYSPACE_BYTES: u64 = 16 * 1_024 * 1_024;

/// Journal bytes on disk past which a pass flushes every keyspace rather than only its largest
/// memtables (four times the 64 MiB journal ceiling, the bound rule R8b holds the set to).
const JOURNAL_RECLAIM_BYTES: u64 = 256 * 1_024 * 1_024;

/// Whether `bytes` of journals on disk are past [`JOURNAL_RECLAIM_BYTES`].
fn past_journal_ceiling(bytes: u64) -> bool {
    bytes > JOURNAL_RECLAIM_BYTES
}

/// How long [`IndexDb::settle_write_buffer`] waits for its flushes before it leaves them running.
const SETTLE_FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Flush the active memtable of each of `keyspaces` to disk and wait for it. Stops at the first
/// error. A journal is deleted once every keyspace it covers has flushed past it, so this releases
/// the sealed ones.
pub(super) fn rotate_memtables<'a>(keyspaces: impl IntoIterator<Item = &'a Keyspace>) -> Result<(), IndexError> {
    for keyspace in keyspaces {
        keyspace.rotate_memtable_and_wait()?;
    }
    Ok(())
}

/// Tell a database that is damaged on disk from one that merely could not be opened right now. Only
/// the first may be discarded: a lock held elsewhere, an I/O error (a full disk, a permission) and a
/// format version this fjall does not know all leave data that is, or may be, perfectly good.
pub(super) fn classify_open_error(error: fjall::Error) -> IndexError {
    use fjall::{Error, LsmError};
    let damaged = match &error {
        Error::JournalRecovery(_)
        | Error::Decompress(_)
        | Error::InvalidTrailer
        | Error::InvalidTag(_)
        | Error::Unrecoverable => true,
        Error::Storage(inner) => !matches!(inner, LsmError::Io(_) | LsmError::InvalidVersion(_)),
        _ => false,
    };
    if damaged {
        IndexError::Corrupt(error)
    } else {
        IndexError::Fjall(error)
    }
}

impl IndexDb {
    /// The generation the last [`Self::seal_scan`] stamped; `0` for an index no scan has sealed.
    pub fn scan_generation(&self) -> Result<u64, IndexError> {
        Ok(self
            .meta
            .get(META_SCAN_GENERATION)?
            .and_then(|bytes| <[u8; 8]>::try_from(&bytes[..]).ok())
            .map_or(0, u64::from_be_bytes))
    }

    /// Stamp the next generation and fsync the journal in the same batch: every commit made through
    /// this handle before the call is on disk once it returns. Returns the stamped generation, for
    /// the caller to record in the file map.
    ///
    /// Refuses a file map ahead of the index ([`IndexError::BehindFileMap`]): stamping past it would
    /// make the two sides agree over rows the index lost.
    ///
    /// One fsync per call, so this belongs at the end of a scan's writes, never in the per-file loop.
    pub fn seal_scan(&self, file_map_generation: u64) -> Result<u64, IndexError> {
        self.seal(file_map_generation)
    }

    fn seal(&self, file_map_generation: u64) -> Result<u64, IndexError> {
        let stored = self.scan_generation()?;
        if file_map_generation > stored {
            return Err(IndexError::BehindFileMap {
                index: stored,
                file_map: file_map_generation,
            });
        }
        let generation = stored + 1;
        // Read before the commit: a write landing after the fsync must not be recorded as synced.
        // The batch takes one sequence number, so any other write leaves the two unequal. ~keep
        let synced_seqno = self.db.seqno() + 1;
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        self.meta
            .stage_insert(&mut batch, META_SCAN_GENERATION, generation.to_be_bytes().into());
        let sealed = batch.commit().map_err(IndexError::from);
        if let Err(error) = &sealed {
            self.record_commit_error(error);
        }
        sealed?;
        self.synced_seqno.store(synced_seqno, Ordering::Release);
        Ok(generation)
    }

    /// Whether rows of paths no file map lists may be left: a pass that writes rows began and its
    /// ending flush never ran, or the index has no record at all (one from before the record, or
    /// one just emptied, where the check finds nothing at the cost of one walk).
    pub(crate) fn rows_may_be_unlisted(&self) -> Result<bool, IndexError> {
        Ok(self
            .meta
            .get(META_ROWS_UNLISTED)?
            .is_none_or(|bytes| bytes.as_ref() != ROWS_PASS_ENDED))
    }

    /// Record, before a pass commits its first row, that it is open. Its rows are listed by a file
    /// map only once the flush that ends it is written, which clears the record
    /// ([`Self::end_empty_rows_pass`], called once the file map is durable). Written without a sync: the journal keeps it ahead of
    /// every row committed after it.
    pub(crate) fn open_rows_pass(&self) -> Result<(), IndexError> {
        if self.meta.get(META_ROWS_UNLISTED)?.as_deref() != Some(&ROWS_PASS_OPEN[..]) {
            self.meta.insert(META_ROWS_UNLISTED, ROWS_PASS_OPEN)?;
        }
        Ok(())
    }

    /// Record that the open pass ended, so the next pass need not look for rows no file map lists.
    /// Call it only when every row the pass wrote is listed by a durable file map, or the pass wrote
    /// none: ended earlier, a crash before the map is written would hide the orphans.
    pub(crate) fn end_empty_rows_pass(&self) -> Result<(), IndexError> {
        self.meta.insert(META_ROWS_UNLISTED, ROWS_PASS_ENDED)?;
        Ok(())
    }

    /// Remove every row of `paths`, a few hundred paths per commit.
    pub(crate) fn purge_paths(&self, paths: &[RelPath]) -> Result<(), IndexError> {
        for chunk in paths.chunks(PURGE_PATHS_PER_COMMIT) {
            let mut writer = self.writer();
            for path in chunk {
                writer.remove_file(path)?;
                writer.remove_resolved_file(path)?;
                #[cfg(feature = "code-search")]
                writer.remove_bm25_file(path)?;
            }
            writer.commit()?;
        }
        Ok(())
    }

    /// Every path holding a row in a partition keyed by path, each once: one seek per distinct path
    /// and partition, not a read of every row. Content-keyed rows name no path and are not read.
    pub(crate) fn indexed_paths(&self) -> Result<ahash::AHashSet<RelPath>, IndexError> {
        let mut paths = ahash::AHashSet::new();
        for keyspace in [
            &self.implementations_by_path,
            &self.refs_by_path,
            &self.import_targets,
            &self.code_bm25_by_path,
        ] {
            let mut from = Vec::new();
            while let Some(row) = keyspace
                .range(std::ops::Bound::Included(from.as_slice()), std::ops::Bound::Unbounded)
                .next()
            {
                let (key, _) = row?;
                let mut cursor = 0;
                // A key that does not parse is stepped over, not taken for the end of the partition. ~keep
                let next = match super::keys::read_len_prefixed_ref(&key, &mut cursor) {
                    Some(rel) => {
                        paths.insert(RelPath::from(rel));
                        prefix_successor(&key[..cursor])
                    }
                    None => Some([&key[..], &[0]].concat()),
                };
                match next {
                    Some(next) => from = next,
                    None => break,
                }
            }
        }
        Ok(paths)
    }

    /// Fsync the journal if anything was written since the last [`Self::seal_scan`] or call of this,
    /// and report whether it did. For the rows a scan writes after its seal (the resolve pass, BM25
    /// statistics): the file map already calls their files unchanged, so no later scan rewrites them.
    ///
    /// At most one fsync per call, so once at the end of a scan, never per file or per batch.
    pub fn sync_tail(&self) -> Result<bool, IndexError> {
        let seqno = self.db.seqno();
        if seqno == self.synced_seqno.load(Ordering::Acquire) {
            return Ok(false);
        }
        let synced = self.db.persist(PersistMode::SyncAll).map_err(IndexError::from);
        if let Err(error) = &synced {
            self.record_commit_error(error);
        }
        synced?;
        self.synced_seqno.store(seqno, Ordering::Release);
        Ok(true)
    }

    /// Flush every keyspace so the sealed journals can be deleted. Call after [`Self::seal_scan`] and
    /// [`Self::sync_tail`]: the rows are already durable in the journal, so a failure here costs disk
    /// space only and is logged, not returned. Returns whether the flush completed. fjall's worker
    /// thread deletes the released journals after its last flush, so the files and
    /// `journal_count` may trail the return by a moment.
    ///
    /// Waits for every flush, so it belongs at the end of a scan, never in the per-file loop. It
    /// cannot shrink the ACTIVE journal: fjall seals that one only at a memtable flush after it
    /// passes 64 MB, so an index that never wrote that much keeps its one journal however it is
    /// flushed, and flushing it only writes segments sooner.
    pub fn reclaim_journal(&self) -> bool {
        #[cfg(test)]
        {
            self.fault.rotations.fetch_add(1, Ordering::AcqRel);
            if self
                .fault
                .injected_rotate_failures
                .try_update(Ordering::AcqRel, Ordering::Acquire, |left| left.checked_sub(1))
                .is_ok()
            {
                tracing::warn!("index journal reclaim failed: injected");
                return false;
            }
        }
        let keyspaces = Part::ALL
            .into_iter()
            .map(|part| self.keyspace(part).raw())
            .chain(std::iter::once(&self.embeddings));
        rotate_memtables(keyspaces)
            .inspect_err(|error| tracing::warn!(%error, "index journal reclaim failed; the journal stays on disk"))
            .is_ok()
    }

    /// [`Self::reclaim_journal`], but only once fjall holds a sealed journal, i.e. the index has
    /// written past a journal's worth (64 MB) since the last flush: the case a straggler keyspace
    /// keeps alive. Reads fjall's in-memory journal count, so a scan or a watcher batch that has not
    /// costs nothing; a flush of a small index would only add segments and delay the scan.
    pub fn reclaim_journal_if_grown(&self) -> bool {
        (self.db.journal_count() > RECLAIM_SEALED_JOURNALS || self.journal_over_ceiling()) && self.reclaim_journal()
    }

    /// Whether the journals on disk are past [`JOURNAL_RECLAIM_BYTES`]. fjall keeps a journal until
    /// every keyspace it covers has flushed, so a keyspace the pass never fills pins them all: a
    /// resolve pass that flushed only its largest memtables was seen holding a 2.8 GiB journal set.
    pub(crate) fn journal_over_ceiling(&self) -> bool {
        self.db.journal_disk_space().is_ok_and(past_journal_ceiling)
    }

    /// Once more than `SETTLED_WRITE_BUFFER_BYTES` sit unflushed, flush the largest memtables
    /// until at most half of it is left (the budget is [`Self::settle_write_buffer_above`]'s `limit`), compact each flushed keyspace still under
    /// `SMALL_KEYSPACE_BYTES` into one table, and return how many were flushed. Call at the end of
    /// a pass: the rows are durable in the journal, and flushing only the big memtables keeps the
    /// tables (and their open descriptors) few. A failure only logs, since the rows stay in the
    /// memtable and the journal.
    pub fn settle_write_buffer(&self) -> usize {
        self.settle_write_buffer_above(SETTLED_WRITE_BUFFER_BYTES)
    }

    /// [`Self::settle_write_buffer`] with the budget a caller picks: once more than `limit` bytes
    /// sit unflushed, flush the largest memtables until at most `limit / 2` is left. The resolve
    /// pass calls it between chunks, where the rows it stages would otherwise pile up in fjall's
    /// memtables (and the sealed ones awaiting the flush worker) for the whole chunk phase.
    pub fn settle_write_buffer_above(&self, limit: u64) -> usize {
        use fjall::AbstractTree;
        let deadline = std::time::Instant::now() + SETTLE_FLUSH_WAIT;
        let mut flushed = Vec::new();
        if self.journal_over_ceiling() {
            flushed = self.queue_reclaim_rotations();
            Self::wait_for_flushes(&flushed, deadline);
        }
        let mut unflushed = self.db.write_buffer_size();
        if unflushed <= limit {
            return flushed.len();
        }
        let mut sized: Vec<(&Keyspace, u64)> = Part::ALL
            .into_iter()
            .map(|part| self.keyspace(part).raw())
            .chain(std::iter::once(&self.embeddings))
            .map(|keyspace| (keyspace, keyspace.tree.active_memtable().size()))
            .collect();
        sized.sort_by_key(|(_, size)| std::cmp::Reverse(*size));
        for (keyspace, size) in sized {
            if unflushed <= limit / 2 || size == 0 {
                break;
            }
            match keyspace.rotate_memtable() {
                Ok(true) => {
                    if !flushed.iter().any(|queued| std::ptr::eq(*queued, keyspace)) {
                        flushed.push(keyspace);
                    }
                    unflushed = unflushed.saturating_sub(size);
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "index memtable flush failed; the rows stay in memory until the next pass");
                    break;
                }
            }
        }
        // Wait for these flushes only, not every flush queued on the shared group database, and not
        // past a failing flush: the compaction then waits for the next pass.
        if !Self::wait_for_flushes(&flushed, deadline) {
            return flushed.len();
        }
        for keyspace in &flushed {
            if keyspace.table_count() > 1
                && keyspace.disk_space() <= SMALL_KEYSPACE_BYTES
                && let Err(error) = keyspace.major_compact()
            {
                tracing::warn!(%error, "index keyspace compaction failed; its tables merge at the next compaction");
            }
        }
        flushed.len()
    }

    /// Queue a memtable rotation on every keyspace holding rows, without waiting for any flush.
    /// Returns the keyspaces whose rotation was queued; a failed rotation only logs, since the rows
    /// stay in the journal.
    fn queue_reclaim_rotations(&self) -> Vec<&Keyspace> {
        Part::ALL
            .into_iter()
            .map(|part| self.keyspace(part).raw())
            .chain(std::iter::once(&self.embeddings))
            .filter(|keyspace| match keyspace.rotate_memtable() {
                Ok(queued) => queued,
                Err(error) => {
                    tracing::warn!(%error, "index journal reclaim failed; the journal stays on disk");
                    false
                }
            })
            .collect()
    }

    /// Wait until none of `keyspaces` has a sealed memtable left, or `deadline` passes. Returns
    /// whether every flush finished; an unfinished one stays queued and its rows stay journaled.
    fn wait_for_flushes(keyspaces: &[&Keyspace], deadline: std::time::Instant) -> bool {
        while keyspaces.iter().any(|keyspace| keyspace.sealed_memtable_count() > 0) {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    /// Whether no other clone of this handle is alive, so dropping it releases fjall's lock.
    pub(crate) fn is_sole_handle(&self) -> bool {
        std::sync::Arc::strong_count(&self.synced_seqno) == 1
    }

    #[cfg(test)]
    pub(crate) fn has_unsynced_tail(&self) -> bool {
        self.db.seqno() != self.synced_seqno.load(Ordering::Acquire)
    }

    /// Empty every keyspace in place, leaving a current-schema index no scan has sealed. The
    /// in-place form of [`discard_index`], for a store that cannot drop every clone of its handle.
    ///
    /// `meta` is emptied first and the journal synced before the rest: fjall writes a cleared
    /// keyspace's empty version durably at once but journals the clear itself buffered, and recovery
    /// replays a keyspace's journaled writes over an empty version. Unsynced, a power loss could bring
    /// back a sealed generation that vouches for rows whose clear did reach the disk.
    ///
    /// In a group index only this view's rows go: the rows the group shares by content, and the
    /// group's schema stamp, belong to every view. The view's BM25 rows go first, with the postings
    /// only it held ([`IndexDb::drop_view_bm25`]); a view that held rows owes the group's content
    /// sweep, since contents only it named are dead once its file map is emptied.
    pub(crate) fn clear_for_rebuild(&self) -> Result<(), IndexError> {
        let shared = self.group.is_some();
        if shared {
            if self.holds_view_rows()? {
                self.owe_content_sweep()?;
            }
            self.drop_view_bm25(&self.code_bm25_by_path, self.holder_view_id())?;
        }
        self.meta.clear(&self.db)?;
        self.db.persist(PersistMode::SyncAll)?;
        for part in Part::ALL.into_iter().filter(|part| *part != Part::Meta) {
            let keyspace = self.keyspace(part);
            if shared && !keyspace.is_view_scoped() {
                continue;
            }
            keyspace.clear(&self.db)?;
        }
        self.bm25_live.invalidate();
        if !shared {
            self.meta.insert(META_SCHEMA_VER, INDEX_SCHEMA_VER.to_be_bytes())?;
        }
        Ok(())
    }
}

impl IndexDb {
    /// Whether any keyspace of this view's own holds a row.
    fn holds_view_rows(&self) -> Result<bool, IndexError> {
        for part in Part::ALL {
            let keyspace = self.keyspace(part);
            if keyspace.is_view_scoped() && keyspace.keys().next().transpose()?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// The least key above every key that starts with `prefix`, or `None` when there is none.
fn prefix_successor(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut next = prefix.to_vec();
    while let Some(last) = next.pop() {
        if last < u8::MAX {
            next.push(last + 1);
            return Some(next);
        }
    }
    None
}

/// Delete the index database under `view_dir`. The caller must have dropped every handle to it.
pub(crate) fn discard_index(view_dir: &Path) -> Result<(), IndexError> {
    discard_dir(&view_dir.join(INDEX_DIR))
}

/// Delete the database directory `dir` so that a crash at any point leaves either the whole
/// database or none of it at `dir`: a half-deleted one can be neither recovered nor created over.
/// It is renamed aside first, the rename made durable, and only then deleted; a deletion that does
/// not finish is completed by [`sweep_discarded`] on a later open.
pub(super) fn discard_dir(dir: &Path) -> Result<(), IndexError> {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    let aside = dir.with_file_name(format!(
        "{DISCARD_PREFIX}{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::rename(dir, &aside).map_err(|source| IndexError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if let Some(parent) = dir.parent()
        && let Err(error) = crate::store_layout::sync_directory(parent)
    {
        tracing::warn!(%error, "could not fsync the view directory after setting the index aside");
    }
    if let Err(error) = std::fs::remove_dir_all(&aside) {
        tracing::warn!(%error, path = %aside.display(), "discarded index not fully deleted; the next open retries");
    }
    Ok(())
}

/// Delete what an interrupted [`discard_dir`] left under `view_dir`. Best-effort: a leftover costs
/// disk space only.
pub(crate) fn sweep_discarded(view_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(view_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(DISCARD_PREFIX)
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!(%error, path = %entry.path().display(), "could not delete a discarded index");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_scan_advances_one_generation_at_a_time_and_survives_a_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        assert_eq!(db.scan_generation().expect("read"), 0, "an unsealed index reads 0");
        assert_eq!(db.seal_scan(0).expect("seal"), 1);
        assert_eq!(db.seal_scan(1).expect("seal"), 2);
        assert_eq!(
            db.seal_scan(0).expect("seal"),
            3,
            "a file map behind the index never rewinds the stamp"
        );
        drop(db);
        let reopened = IndexDb::open(dir.path()).expect("reopen");
        assert_eq!(reopened.scan_generation().expect("read"), 3);
    }

    /// Stamping past a file map that is ahead would make an index that lost rows look current.
    #[test]
    fn seal_scan_refuses_a_file_map_ahead_of_the_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        assert_eq!(db.seal_scan(0).expect("seal"), 1);
        let refused = db.seal_scan(5).expect_err("the index is four generations behind");
        assert!(
            matches!(refused, IndexError::BehindFileMap { index: 1, file_map: 5 }),
            "got {refused:?}"
        );
        assert_eq!(db.scan_generation().expect("read"), 1, "a refused seal stamps nothing");
    }

    #[test]
    fn sync_tail_syncs_only_what_was_written_after_the_seal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        db.seal_scan(0).expect("seal");
        assert!(!db.has_unsynced_tail());
        assert!(!db.sync_tail().expect("sync"), "nothing was written after the seal");

        db.set_import_probes_complete(true).expect("a write after the seal");
        assert!(db.has_unsynced_tail());
        assert!(db.sync_tail().expect("sync"));
        assert!(!db.has_unsynced_tail());
        assert!(
            !db.sync_tail().expect("sync"),
            "the tail is synced once, not on every call"
        );
    }

    #[test]
    fn clear_for_rebuild_empties_the_index_and_its_generation_but_keeps_the_schema() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        db.keyspace(Part::SymbolsByPath)
            .insert(b"row", "value")
            .expect("insert");
        db.seal_scan(0).expect("seal");

        db.clear_for_rebuild().expect("clear");
        assert!(db.keyspace(Part::SymbolsByPath).iter().next().is_none());
        assert_eq!(db.scan_generation().expect("read"), 0);
        drop(db);
        assert_eq!(
            super::super::peek_index_schema_ver(dir.path()).expect("peek"),
            Some(INDEX_SCHEMA_VER),
            "the schema stamp survived the clear"
        );
    }

    /// One key that does not parse hid every path after it in its partition.
    #[test]
    fn indexed_paths_reads_past_a_key_it_cannot_parse() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        let rows = db.keyspace(Part::ImplementationsByPath);
        rows.insert(&[0u8], "a key too short for its length prefix")
            .expect("insert");
        rows.insert(&[0u8, 4, b'a', b'.', b'r', b's', 0, 0], "row")
            .expect("insert");

        let paths = db.indexed_paths().expect("paths");

        assert_eq!(paths.into_iter().collect::<Vec<_>>(), vec![RelPath::from("a.rs")]);
    }

    /// An importer whose imports all missed has only `import_targets` rows: its file-edge row must
    /// still be found, or an interrupted scan leaves an edge from a file no map lists.
    #[test]
    fn indexed_paths_lists_an_importer_with_only_import_target_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        let importer = RelPath::from("gone.ts");
        db.keyspace(Part::ImportTargets)
            .insert(
                &super::super::keys::import_target(&importer, super::super::keys::FILE_EDGES_START),
                super::super::keys::file_edges_value(&Default::default()),
            )
            .expect("insert");

        let paths = db.indexed_paths().expect("paths");

        assert_eq!(paths.into_iter().collect::<Vec<_>>(), vec![importer]);
    }

    fn discarded_siblings(view_dir: &Path) -> Vec<String> {
        std::fs::read_dir(view_dir)
            .expect("read view dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(DISCARD_PREFIX))
            .collect()
    }

    #[test]
    fn discard_index_removes_the_database_and_leaves_nothing_aside() {
        let dir = tempfile::tempdir().expect("tempdir");
        drop(IndexDb::open(dir.path()).expect("open"));
        discard_index(dir.path()).expect("discard");
        assert!(!dir.path().join(INDEX_DIR).exists());
        assert_eq!(discarded_siblings(dir.path()), Vec::<String>::new());
    }

    /// A crash between the rename and the delete leaves the database aside; the next open removes it.
    #[test]
    fn an_index_left_aside_by_an_interrupted_discard_is_swept_on_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        db.seal_scan(0).expect("seal");
        drop(db);
        std::fs::rename(
            dir.path().join(INDEX_DIR),
            dir.path().join(format!("{DISCARD_PREFIX}4242-0")),
        )
        .expect("simulate the crash");

        let reopened = IndexDb::open(dir.path()).expect("open over a half-finished discard");
        assert_eq!(
            reopened.scan_generation().expect("read"),
            0,
            "a fresh index took its place"
        );
        assert_eq!(discarded_siblings(dir.path()), Vec::<String>::new());
    }

    fn journal_files(dir: &Path) -> usize {
        std::fs::read_dir(dir.join(INDEX_DIR))
            .expect("read index dir")
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jnl"))
            .count()
    }

    /// How long [`await_journal_count`] gives fjall's worker thread.
    const WORKER_SETTLE: std::time::Duration = std::time::Duration::from_secs(120);

    /// Waits until fjall counts `expected` journals. Its worker thread seals a journal when it takes
    /// up a flush and deletes a released one after the flush, in both cases after
    /// `rotate_memtable_and_wait` may have returned, and fjall has no call that waits for either.
    /// The count and the journal files change together under fjall's journal lock.
    fn await_journal_count(db: &IndexDb, expected: usize) {
        let deadline = std::time::Instant::now() + WORKER_SETTLE;
        while db.db.journal_count() != expected {
            assert!(
                std::time::Instant::now() < deadline,
                "fjall still counts {} journals, not {expected}",
                db.db.journal_count()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Writes past one journal's worth into one keyspace so fjall seals the journal, leaving `meta`
    /// unflushed: the straggler that keeps a sealed journal alive. Returns once the journal is
    /// sealed.
    fn seal_a_journal_with_a_straggler(db: &IndexDb) {
        let rows = db.keyspace(Part::SymbolsByPath).raw();
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for row in 0..70u32 {
            // Incompressible, or the journal's LZ4 shrinks 70 MB of writes below the seal threshold.
            let value: Vec<u8> = (0..1_024 * 1_024)
                .map(|_| {
                    state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    (state >> 56) as u8
                })
                .collect();
            rows.insert(row.to_be_bytes(), &value).expect("insert");
        }
        rows.rotate_memtable_and_wait().expect("flush the written keyspace");
        await_journal_count(db, 2);
    }

    #[test]
    fn reclaim_journal_deletes_a_sealed_journal_a_straggler_keyspace_was_holding() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        seal_a_journal_with_a_straggler(&db);
        assert_eq!(
            db.db.journal_count(),
            2,
            "meta never flushed, so the sealed journal stays"
        );
        assert_eq!(journal_files(dir.path()), 2);

        assert!(db.reclaim_journal());
        await_journal_count(&db, 1);
        assert_eq!(journal_files(dir.path()), 1, "only the active journal is left");
        drop(db);

        let reopened = IndexDb::open(dir.path()).expect("reopen");
        assert_eq!(reopened.keyspace(Part::SymbolsByPath).iter().count(), 70);
        assert_eq!(reopened.scan_generation().expect("read"), 0);
    }

    /// Writes `mib` MiB of incompressible rows into `part`, below its memtable ceiling, so fjall
    /// keeps them unflushed.
    fn buffer_rows(db: &IndexDb, part: Part, mib: u32, seed: u64) {
        let rows = db.keyspace(part).raw();
        let mut state = seed;
        for row in 0..mib * 16 {
            let value: Vec<u8> = (0..64 * 1_024)
                .map(|_| {
                    state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                    (state >> 56) as u8
                })
                .collect();
            rows.insert(row.to_be_bytes(), &value).expect("insert");
        }
    }

    /// Waits until fjall's worker has flushed the write buffer down to `bytes`.
    fn await_write_buffer_at_most(db: &IndexDb, bytes: u64) {
        let deadline = std::time::Instant::now() + WORKER_SETTLE;
        while db.unflushed_bytes() > bytes {
            assert!(
                std::time::Instant::now() < deadline,
                "{} bytes still unflushed, wanted at most {bytes}",
                db.unflushed_bytes()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Past the budget the largest memtable is flushed until half the budget is left; the smaller
    /// one stays in memory, a buffer within the budget is left alone, and a small keyspace flushed
    /// twice keeps one table.
    #[test]
    fn settle_write_buffer_flushes_the_largest_memtables_down_to_half_the_budget() {
        use fjall::AbstractTree;
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        buffer_rows(&db, Part::SymbolsByPath, 6, 1);
        buffer_rows(&db, Part::SymbolsByName, 3, 2);
        assert!(
            db.unflushed_bytes() > SETTLED_WRITE_BUFFER_BYTES,
            "the fixture must exceed the budget: {}",
            db.unflushed_bytes()
        );

        assert_eq!(db.settle_write_buffer(), 1, "one flush brings the buffer under half");
        await_write_buffer_at_most(&db, SETTLED_WRITE_BUFFER_BYTES / 2);
        let left = |part: Part| db.keyspace(part).raw().tree.active_memtable().size();
        assert_eq!(left(Part::SymbolsByPath), 0, "the largest memtable was flushed");
        assert!(left(Part::SymbolsByName) > 0, "the smaller one stays in memory");
        assert_eq!(db.settle_write_buffer(), 0, "within the budget nothing is flushed");

        buffer_rows(&db, Part::SymbolsByPath, 6, 3);
        assert_eq!(db.settle_write_buffer(), 1);
        let rows = db.keyspace(Part::SymbolsByPath).raw();
        assert_eq!(
            rows.table_count(),
            1,
            "the second flush was compacted into the first table"
        );
        assert_eq!(rows.iter().count(), 6 * 16, "the rewrite kept every row");
    }

    #[test]
    fn the_journal_ceiling_is_256_mib_exclusive() {
        const MIB: u64 = 1_024 * 1_024;
        let cases = [
            ("no journal", 0, false),
            ("one sealed journal", 64 * MIB, false),
            ("exactly the ceiling", 256 * MIB, false),
            ("one byte past it", 256 * MIB + 1, true),
            ("the set seen behind a resolve pass", 2_867 * MIB, true),
        ];
        for (name, bytes, past) in cases {
            assert_eq!(past_journal_ceiling(bytes), past, "{name}");
        }
    }

    /// Under the ceiling a settle with room in its budget flushes nothing, even with a sealed journal
    /// a straggler pins: the ceiling, not the journal count, is what makes it flush every keyspace.
    #[test]
    fn a_settle_under_the_journal_ceiling_leaves_a_pinned_journal_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        seal_a_journal_with_a_straggler(&db);
        assert!(
            !db.journal_over_ceiling(),
            "two journals are under the ceiling"
        );

        assert_eq!(db.settle_write_buffer_above(u64::MAX), 0, "nothing was flushed");
        assert_eq!(db.db.journal_count(), 2, "the pinned journal stays");
    }

    #[test]
    fn reclaim_journal_if_grown_leaves_a_small_journal_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        db.seal_scan(0).expect("seal");
        assert!(!db.reclaim_journal_if_grown(), "no sealed journal, no flush");
        assert_eq!(db.fault.rotations.load(Ordering::Acquire), 0);

        seal_a_journal_with_a_straggler(&db);
        assert!(db.reclaim_journal_if_grown());
        assert_eq!(db.fault.rotations.load(Ordering::Acquire), 1);
        await_journal_count(&db, 1);
    }

    /// The rows are durable before the flush runs, so a flush that fails costs disk space, not data.
    #[test]
    fn a_failed_reclaim_keeps_every_row_and_the_next_one_succeeds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = IndexDb::open(dir.path()).expect("open");
        seal_a_journal_with_a_straggler(&db);
        db.fault.injected_rotate_failures.store(1, Ordering::Release);

        assert!(
            !db.reclaim_journal_if_grown(),
            "the injected failure is reported, not raised"
        );
        assert_eq!(db.db.journal_count(), 2, "nothing was flushed");
        assert!(db.fatal_fault().is_none(), "a failed flush latches nothing");
        assert_eq!(db.keyspace(Part::SymbolsByPath).iter().count(), 70);

        assert!(db.reclaim_journal_if_grown());
        await_journal_count(&db, 1);
    }

    /// Only a database damaged on disk may be discarded and rebuilt: a lock held elsewhere, an I/O
    /// error and a format version this fjall does not know leave data that is, or may be, good.
    #[test]
    fn only_a_database_damaged_on_disk_is_called_corrupt() {
        use fjall::{Error, LsmError};

        let io = || std::io::Error::other("the disk is full");
        let undamaged = [
            Error::Locked,
            Error::Io(io()),
            Error::InvalidVersion(None),
            Error::Poisoned,
            Error::Storage(LsmError::Io(io())),
            Error::Storage(LsmError::InvalidVersion(9)),
        ];
        for error in undamaged {
            let shown = format!("{error:?}");
            assert!(
                matches!(classify_open_error(error), IndexError::Fjall(_)),
                "{shown} is no reason to discard the index"
            );
        }
        let damaged = [
            Error::InvalidTrailer,
            Error::Unrecoverable,
            Error::InvalidTag(("tag", 1)),
            Error::Storage(LsmError::Unrecoverable),
        ];
        for error in damaged {
            let shown = format!("{error:?}");
            assert!(
                matches!(classify_open_error(error), IndexError::Corrupt(_)),
                "{shown} is damage"
            );
        }
    }

    /// A read-only open deletes nothing: an index set aside by an interrupted discard is the
    /// business of the next writer open.
    #[test]
    fn a_read_only_open_leaves_a_discarded_index_for_the_writer_open_to_sweep() {
        let dir = tempfile::tempdir().expect("tempdir");
        let aside = dir.path().join(format!("{DISCARD_PREFIX}4242-0"));
        std::fs::create_dir_all(&aside).expect("mkdir");
        std::fs::write(aside.join("table"), b"rows").expect("write");
        let memory_dir = dir.path().join("memory.fjall");

        drop(IndexDb::open_tolerating_held_memory(dir.path(), &memory_dir).expect("read-only open"));
        assert!(aside.exists(), "a read-only open deleted what a writer set aside");

        drop(IndexDb::open_with_memory(dir.path(), &memory_dir).expect("writer open"));
        assert!(!aside.exists(), "the writer open sweeps it");
    }
}
