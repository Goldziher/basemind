//! The git-history store's on-disk lifecycle: opening a database under the module's budgets and
//! retiring one without leaving a half-deleted directory a later open cannot use.

use std::path::Path;

use fjall::config::CompressionPolicy;
use fjall::{CompressionType, Database, KeyspaceCreateOptions};

use super::{CACHE_BYTES, CACHED_FILES, DISCARD_PREFIX, GitHistoryError, JOURNAL_BYTES, KEYSPACE_MEMTABLE_BYTES};

/// The database at `dir` under this module's budgets.
pub(super) fn open_database(dir: &Path) -> Result<Database, fjall::Error> {
    Database::builder(dir)
        .worker_threads(1)
        .cache_size(CACHE_BYTES)
        .max_journaling_size(JOURNAL_BYTES)
        .max_cached_files(Some(CACHED_FILES))
        .open()
}

/// The memtable ceiling, then LZ4 on data and index blocks at every level; see [`crate::index`]'s
/// `index_keyspace_options`. Fjall persists both when a keyspace is created, which is why the
/// ceiling shipped with a [`GIT_HISTORY_SCHEMA`](super::GIT_HISTORY_SCHEMA) bump.
pub(super) fn keyspace_options() -> KeyspaceCreateOptions {
    KeyspaceCreateOptions::default()
        .max_memtable_size(KEYSPACE_MEMTABLE_BYTES)
        .data_block_compression_policy(CompressionPolicy::all(CompressionType::Lz4))
        .index_block_compression_policy(CompressionPolicy::all(CompressionType::Lz4))
}

/// Delete the database directory `dir` so a crash at any point leaves the whole database or none of
/// it at `dir`. A half-deleted one fails every later open, which left the history tools on the live
/// walk for good. Renamed aside first, the rename made durable, then deleted; a deletion that does
/// not finish is completed by [`sweep_discarded`] on a later open.
pub(super) fn discard_dir(dir: &Path) -> Result<(), GitHistoryError> {
    static SEQUENCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let aside = dir.with_file_name(format!(
        "{DISCARD_PREFIX}{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::rename(dir, &aside).map_err(|source| GitHistoryError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if let Some(parent) = dir.parent()
        && let Err(error) = crate::store_layout::sync_directory(parent)
    {
        tracing::warn!(%error, "could not fsync the workspace directory after setting git history aside");
    }
    if let Err(error) = std::fs::remove_dir_all(&aside) {
        tracing::warn!(%error, path = %aside.display(), "git history not fully deleted; the next open retries");
    }
    Ok(())
}

/// Delete what an interrupted [`discard_dir`] left under `basemind_dir`. Best-effort: a leftover
/// costs disk space only.
pub(super) fn sweep_discarded(basemind_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(basemind_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(DISCARD_PREFIX)
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            tracing::warn!(%error, path = %entry.path().display(), "could not delete discarded git history");
        }
    }
}

/// The tips to drop so that `tips` plus the tip being written (`keep`, which is never dropped) stay
/// within `cap`: the ones synced least recently.
pub(super) fn evicted_tips(mut tips: Vec<([u8; 20], u64)>, keep: &[u8; 20], cap: usize) -> Vec<[u8; 20]> {
    tips.retain(|(head, _)| head != keep);
    let excess = (tips.len() + 1).saturating_sub(cap);
    tips.sort_by_key(|&(head, stamp)| (stamp, head));
    tips.into_iter().take(excess).map(|(head, _)| head).collect()
}
