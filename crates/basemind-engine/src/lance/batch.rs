//! Batched writes and version maintenance for the LanceDB store.
//!
//! Every LanceDB `delete` / `add` is one dataset commit, i.e. one new table version plus a manifest
//! write. The per-file `replace_*` writers pay two commits per document, so a 14 664-document scan
//! produced ~28k versions per table, 28 GB on disk and ~2 h of pure commit latency (issue #76). The
//! `replace_*_many` writers here fold N documents into ONE delete (`content_hash IN (...)`) plus ONE append,
//! and [`LanceStore::maintain`] / the commit-counting auto-maintenance compact small fragments and
//! prune old versions so the version count stays bounded on the incremental / watch path too.

use std::time::Duration;

use anyhow::{Context, Result};
use lancedb::Table;
use lancedb::table::optimize::Duration as ChronoDuration;
use lancedb::table::{CompactionOptions, OptimizeAction};

use super::LanceStore;
use crate::scan_retrieval::RetrievalError;

/// Documents folded into one delete+append commit pair.
pub const BATCH_MAX_DOCS: usize = 256;
/// Row cap per commit pair; bounds the Arrow batch (rows x dim x 4 B) held in RAM.
pub const BATCH_MAX_ROWS: usize = 4_096;
/// Keys per delete predicate: a host batch can name thousands of chunks, and one unbounded
/// `IN (...)` grows the SQL text and the planner with it.
#[cfg(feature = "code-search")]
const SQL_KEYS_PER_STATEMENT: usize = 2_000;

/// Auto-maintenance: prune a table's old versions every this many commits...
const AUTO_PRUNE_EVERY: u64 = 32;
/// ...and also compact its fragments every this many commits.
const AUTO_COMPACT_EVERY: u64 = 128;
/// Compact a table once it holds this many small (uncompacted) fragments, whatever process wrote
/// them. The commit counter is per process, so a writer that lives for one or two commits (a
/// `basemind memory save`, a hook) never reaches [`AUTO_COMPACT_EVERY`]; the fragment count is read
/// from the table itself, so short-lived writers are bounded too.
pub(super) const AUTO_COMPACT_SMALL_FRAGMENTS: usize = 32;
/// Versions younger than this survive an auto prune (in-flight readers pin a version).
#[cfg(not(test))]
const AUTO_RETENTION: Duration = Duration::from_secs(300);
/// Tests prune everything not pinned, so the bound is observable without sleeping.
#[cfg(test)]
const AUTO_RETENTION: Duration = Duration::ZERO;
/// Versions younger than this survive the post-scan [`LanceStore::maintain`] pass.
pub const SCAN_RETENTION: Duration = Duration::from_secs(60);

/// Accumulator the scanner lanes use to turn a per-file stream into bounded batches.
pub struct PendingBatch<R> {
    items: Vec<(String, Vec<R>)>,
    rows: usize,
}

impl<R> Default for PendingBatch<R> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            rows: 0,
        }
    }
}

impl<R> PendingBatch<R> {
    /// Queue `rows` under `key`, the unit a write replaces whole (a content hash for code chunks).
    pub fn push(&mut self, key: &str, rows: Vec<R>) {
        self.rows += rows.len();
        self.items.push((key.to_string(), rows));
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= BATCH_MAX_DOCS || self.rows >= BATCH_MAX_ROWS
    }

    pub fn take(&mut self) -> Vec<(String, Vec<R>)> {
        self.rows = 0;
        std::mem::take(&mut self.items)
    }
}

impl LanceStore {
    /// Replace the `code_chunks` rows of many contents, each keyed by its content hash: one delete
    /// and one append per batch. A hash must appear once in `items`: its rows would be written twice.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read or written.
    #[cfg(feature = "code-search")]
    pub fn replace_code_chunks_many(&self, items: Vec<(String, Vec<super::CodeRow>)>) -> Result<(), RetrievalError> {
        let hashes: Vec<String> = items.iter().map(|(hash, _)| hash.clone()).collect();
        let predicates: Vec<String> = hashes.chunks(SQL_KEYS_PER_STATEMENT).map(super::content_in).collect();
        self.write_code_chunks(items, predicates)
    }

    /// Write the rows of many contents, replacing only the rows whose `chunk_id` is in `items`: an
    /// upsert of one chunk of a content leaves that content's other chunks alone.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read or written.
    #[cfg(feature = "code-search")]
    pub fn upsert_code_chunks_many(&self, items: Vec<(String, Vec<super::CodeRow>)>) -> Result<(), RetrievalError> {
        let ids: Vec<String> = items
            .iter()
            .flat_map(|(_, rows)| rows.iter().map(|row| row.chunk_id.clone()))
            .collect();
        let predicates: Vec<String> = ids.chunks(SQL_KEYS_PER_STATEMENT).map(super::chunk_in).collect();
        self.write_code_chunks(items, predicates)
    }

    /// Delete each predicate's rows and append `items`, one commit per delete.
    #[cfg(feature = "code-search")]
    fn write_code_chunks(
        &self,
        items: Vec<(String, Vec<super::CodeRow>)>,
        predicates: Vec<String>,
    ) -> Result<(), RetrievalError> {
        if items.is_empty() {
            return Ok(());
        }
        let table_name = super::schema::CODE_CHUNKS_TABLE;
        self.inner
            .rt()
            .block_on(async {
                let table = self
                    .inner
                    .connection
                    .open_table(table_name)
                    .execute()
                    .await
                    .with_context(|| format!("open {table_name} table"))?;
                // Skip the delete (a scan plus a commit) when the table holds nothing to replace; this
                // is every batch of a first scan.
                if table
                    .count_rows(None)
                    .await
                    .with_context(|| format!("count {table_name} rows"))?
                    > 0
                {
                    for predicate in predicates {
                        table
                            .delete(&predicate)
                            .await
                            .with_context(|| format!("delete {} contents from {table_name}", items.len()))?;
                        self.after_commit(&table, table_name).await;
                    }
                }
                let flat: Vec<super::CodeRow> = items.into_iter().flat_map(|(_, rows)| rows).collect();
                if flat.is_empty() {
                    return anyhow::Ok(());
                }
                table
                    .add(super::build_code_chunks_batch(self.inner.dim, &flat)?)
                    .execute()
                    .await
                    .with_context(|| format!("insert {} {table_name} rows", flat.len()))?;
                self.after_commit(&table, table_name).await;
                anyhow::Ok(())
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Count a commit against `table_name` and run the bounded-retention maintenance when due:
    /// every [`AUTO_PRUNE_EVERY`] commits of this process or versions of the table, and a compaction
    /// every [`AUTO_COMPACT_EVERY`] commits or once the table holds
    /// [`AUTO_COMPACT_SMALL_FRAGMENTS`] small fragments. Best effort: maintenance failures are
    /// logged, never propagated into the write.
    pub(super) async fn after_commit(&self, table: &Table, table_name: &str) {
        let n = {
            let mut map = self.inner.commits.lock().unwrap_or_else(|e| e.into_inner());
            let n = map.entry(table_name.to_string()).or_insert(0);
            *n += 1;
            *n
        };
        let version_due = table.version().await.is_ok_and(|v| v % AUTO_PRUNE_EVERY == 0);
        let fragments_due = table
            .stats()
            .await
            .is_ok_and(|stats| stats.fragment_stats.num_small_fragments >= AUTO_COMPACT_SMALL_FRAGMENTS);
        if n % AUTO_PRUNE_EVERY != 0 && !version_due && !fragments_due {
            return;
        }
        let compact = fragments_due || n % AUTO_COMPACT_EVERY == 0;
        if let Err(error) = optimize_table(table, compact, AUTO_RETENTION).await {
            tracing::warn!(table = table_name, ?error, "lance auto-maintenance failed");
        }
    }

    /// Compact small fragments and prune versions older than `retention` on every table that took
    /// writes since the last call. Cheap when nothing was written. Run at the end of a scan.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when a table cannot be optimized.
    pub fn maintain(&self, retention: Duration) -> Result<(), RetrievalError> {
        let dirty: Vec<String> = {
            let mut map = self.inner.commits.lock().unwrap_or_else(|e| e.into_inner());
            let names: Vec<String> = map.iter().filter(|(_, n)| **n > 0).map(|(k, _)| k.clone()).collect();
            map.clear();
            names
        };
        self.inner
            .rt()
            .block_on(async {
                for name in dirty {
                    let table = self
                        .inner
                        .connection
                        .open_table(&name)
                        .execute()
                        .await
                        .with_context(|| format!("open {name} table"))?;
                    optimize_table(&table, true, retention)
                        .await
                        .with_context(|| format!("optimize {name}"))?;
                }
                anyhow::Ok(())
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Table version counts, for diagnostics and the benchmark: `(table, versions)`.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table versions cannot be listed.
    pub fn version_counts(&self) -> Result<Vec<(String, usize)>, RetrievalError> {
        self.inner
            .rt()
            .block_on(async {
                let mut out = Vec::new();
                for name in self.inner.connection.table_names().execute().await? {
                    let table = self.inner.connection.open_table(&name).execute().await?;
                    out.push((name, table.list_versions().await?.len()));
                }
                out.sort();
                anyhow::Ok(out)
            })
            .map_err(|error| RetrievalError::store(&error))
    }
}

async fn optimize_table(table: &Table, compact: bool, retention: Duration) -> Result<()> {
    if compact {
        compact_table(table, CompactionOptions::default()).await?;
    }
    prune_table(table, retention).await?;
    Ok(())
}

/// Remove the rows a delete only marked: rewrite every fragment that holds one, however few, then
/// drop every version but the latest, so no data file of the table holds them any longer. A
/// reader in another process pinned on an older version fails that read.
pub(super) async fn purge_table(table: &Table) -> Result<()> {
    let every_deletion = CompactionOptions {
        materialize_deletions_threshold: 0.0,
        ..CompactionOptions::default()
    };
    compact_table(table, every_deletion).await?;
    let failed_deletes = prune_table(table, Duration::ZERO).await?;
    // Lance reports a data file it could not delete as a count, not an error; the rows that file
    // holds are still on disk, so a purge that left any is not done.
    anyhow::ensure!(
        failed_deletes == 0,
        "{failed_deletes} obsolete data file(s) could not be deleted, so the purge is incomplete; retry it"
    );
    Ok(())
}

async fn compact_table(table: &Table, options: CompactionOptions) -> Result<()> {
    table
        .optimize(OptimizeAction::Compact {
            options,
            remap_options: None,
        })
        .await
        .context("compact")?;
    Ok(())
}

/// Drop the versions older than `retention`; returns how many files Lance could not delete.
async fn prune_table(table: &Table, retention: Duration) -> Result<u64> {
    let older_than = ChronoDuration::try_seconds(i64::try_from(retention.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or_else(ChronoDuration::zero);
    let stats = table
        .optimize(OptimizeAction::Prune {
            older_than: Some(older_than),
            delete_unverified: Some(false),
            error_if_tagged_old_versions: Some(false),
        })
        .await
        .context("prune")?;
    Ok(stats.prune.map_or(0, |removal| removal.failed_deletes))
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod tests;
