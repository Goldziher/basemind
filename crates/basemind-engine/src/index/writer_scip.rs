//! Staging the resolved edges SCIP supplies, and replacing what the per-file engines wrote for the
//! same uses (issue #811).
//!
//! An edge row's value is empty when a per-file engine wrote it and [`PROVENANCE_SCIP`] when the SCIP
//! stage did, in both `refs_by_def` and `refs_by_path`. Readers that only follow edges ignore the
//! value, so the byte is the provenance `code_refs` and `resolution_note` can name and the marker
//! the next ingest uses to tell its own rows from the engines'.
//!
//! The merge rule is per use span: for a use the SCIP index covers, the engines' edges at that use
//! are replaced by SCIP's, and no use keeps edges from both. A use SCIP does not cover keeps the
//! engine's edges.

use ahash::AHashSet;

use super::{IndexError, IndexWriter, keys, stage_insert, stage_remove};
use crate::path::RelPath;

/// The value byte of an edge row written from a SCIP index.
pub const PROVENANCE_SCIP: u8 = 1;

/// Whether an edge row's value marks it as written from a SCIP index.
pub fn is_scip_provenance(value: &[u8]) -> bool {
    value == [PROVENANCE_SCIP]
}

/// One SCIP edge of a use file: the use's start byte and the definition it binds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipEdgeRow {
    pub use_start: u32,
    pub def_path: RelPath,
    pub def_start: u32,
}

/// What a replacement did to the rows already in the index.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReplaceOutcome {
    /// Engine edges at covered uses that SCIP's edges replaced.
    pub engine_replaced: usize,
    /// SCIP rows of an earlier ingest removed with no SCIP edge left at their use. The engine's edge for such a use
    /// was replaced earlier and is gone, so the file must be resolved again to get it back.
    pub scip_orphaned: usize,
}

impl IndexWriter {
    /// Make `rows` the SCIP edges of the uses in `use_rel`.
    ///
    /// Existing rows of the file are reconciled in one prefix scan: a SCIP row that `rows` still holds
    /// is left as it is; a SCIP row it no longer holds is removed; an engine row at a use `rows`
    /// covers is removed unless `rows` names the same edge (which is rewritten with SCIP provenance).
    /// Rows then missing are inserted. With no rows this retracts every SCIP edge of the file.
    pub fn replace_with_scip_edges(
        &mut self,
        use_rel: &RelPath,
        rows: &[ScipEdgeRow],
    ) -> Result<ReplaceOutcome, IndexError> {
        let covered: AHashSet<u32> = rows.iter().map(|row| row.use_start).collect();
        let mut missing: AHashSet<(u32, RelPath, u32)> = rows
            .iter()
            .map(|row| (row.use_start, row.def_path.clone(), row.def_start))
            .collect();
        let (db, batch, staged_bytes) = (&self.db, &mut self.batch, &mut self.staged_bytes);
        let mut outcome = ReplaceOutcome::default();
        let mut removals: Vec<(Vec<u8>, RelPath, u32, u32)> = Vec::new();
        for row in db.refs_by_path.prefix(&keys::refs_by_path_prefix(use_rel)) {
            let (key, value) = row?;
            let Some((_, use_start, def_path, def_start)) = keys::parse_ref_by_path(&key) else {
                continue;
            };
            let scip = is_scip_provenance(&value);
            let named = missing.contains(&(use_start, def_path.clone(), def_start));
            if scip && named {
                missing.remove(&(use_start, def_path, def_start));
                continue;
            }
            if named {
                continue;
            }
            if scip {
                outcome.scip_orphaned += usize::from(!covered.contains(&use_start));
            } else if covered.contains(&use_start) {
                outcome.engine_replaced += 1;
            } else {
                continue;
            }
            removals.push(((*key).to_vec(), def_path, def_start, use_start));
        }
        for (path_key, def_path, def_start, use_start) in removals {
            stage_remove(batch, staged_bytes, &db.refs_by_path, path_key);
            stage_remove(
                batch,
                staged_bytes,
                &db.refs_by_def,
                keys::ref_by_def(&def_path, def_start, use_rel, use_start),
            );
        }
        for (use_start, def_path, def_start) in missing {
            stage_insert(
                batch,
                staged_bytes,
                &db.refs_by_def,
                keys::ref_by_def(&def_path, def_start, use_rel, use_start),
                vec![PROVENANCE_SCIP],
            );
            stage_insert(
                batch,
                staged_bytes,
                &db.refs_by_path,
                keys::ref_by_path(use_rel, use_start, &def_path, def_start),
                vec![PROVENANCE_SCIP],
            );
        }
        Ok(outcome)
    }
}

#[cfg(test)]
#[path = "writer_scip_tests.rs"]
mod tests;
