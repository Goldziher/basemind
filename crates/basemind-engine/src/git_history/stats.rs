//! The per-commit file statistics of the git-history index: for each file a commit changed, the
//! lines it added and removed and, for a moved file, the path it came from.
//!
//! One row per commit in `gh_file_stats_by_ord`, keyed by ordinal, kept apart from the commit's
//! metadata so the head and file-list reads never decode them. A commit with no statistics (a root
//! commit, or one that changed no file) has no row.
//!
//! ```text
//! uvarint(row_count) ‖ row_count × ( uvarint(path_id) ‖ uvarint(added) ‖ uvarint(removed)
//!                                    ‖ uvarint(renamed_from_path_id + 1, or 0 for none) )
//! ```

use super::encoding::{read_uvarint, write_uvarint};
use super::{GitHistoryError, GitHistoryWriter, LocalDb, keys};

/// One file of a commit, its paths as interned ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatRow {
    pub path_id: u32,
    pub added: u32,
    pub removed: u32,
    /// The id of the path the file had before the commit moved it.
    pub renamed_from: Option<u32>,
}

/// Encode a commit's rows.
pub fn encode_rows(rows: &[StatRow]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + rows.len() * 5);
    write_uvarint(&mut out, rows.len() as u64);
    for row in rows {
        write_uvarint(&mut out, u64::from(row.path_id));
        write_uvarint(&mut out, u64::from(row.added));
        write_uvarint(&mut out, u64::from(row.removed));
        write_uvarint(&mut out, row.renamed_from.map_or(0, |id| u64::from(id) + 1));
    }
    out
}

/// Decode what [`encode_rows`] wrote; `None` on a truncated or corrupt row, which the reader treats
/// as a commit without statistics.
pub fn decode_rows(buf: &[u8]) -> Option<Vec<StatRow>> {
    let mut cursor = 0;
    let count = usize::try_from(read_uvarint(buf, &mut cursor)?).ok()?;
    let mut rows = Vec::with_capacity(count.min(buf.len()));
    for _ in 0..count {
        let path_id = u32::try_from(read_uvarint(buf, &mut cursor)?).ok()?;
        let added = u32::try_from(read_uvarint(buf, &mut cursor)?).ok()?;
        let removed = u32::try_from(read_uvarint(buf, &mut cursor)?).ok()?;
        let renamed_from = match read_uvarint(buf, &mut cursor)? {
            0 => None,
            from => Some(u32::try_from(from - 1).ok()?),
        };
        rows.push(StatRow {
            path_id,
            added,
            removed,
            renamed_from,
        });
    }
    Some(rows)
}

impl LocalDb {
    /// The statistics stored for commit `ord`, `None` when it has none or the row does not decode.
    pub(crate) fn file_stats(&self, ord: u32) -> Option<Vec<StatRow>> {
        let bytes = self.file_stats_by_ord.get(keys::u32_key(ord)).ok().flatten()?;
        decode_rows(&bytes)
    }
}

impl GitHistoryWriter {
    /// Store commit `ord`'s statistics; a commit with none gets no row.
    pub fn put_file_stats(&mut self, ord: u32, rows: &[StatRow]) -> Result<(), GitHistoryError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.batch
            .insert(&self.db.file_stats_by_ord, keys::u32_key(ord), encode_rows(rows));
        self.maybe_flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_round_trip_with_and_without_a_rename_source() {
        let rows = vec![
            StatRow {
                path_id: 7,
                added: 100,
                removed: 0,
                renamed_from: None,
            },
            StatRow {
                path_id: 300,
                added: 1,
                removed: 70_000,
                renamed_from: Some(0),
            },
        ];
        assert_eq!(decode_rows(&encode_rows(&rows)), Some(rows));
    }

    #[test]
    fn a_truncated_row_does_not_decode() {
        let buf = encode_rows(&[StatRow {
            path_id: 1,
            added: 2,
            removed: 3,
            renamed_from: Some(4),
        }]);
        assert_eq!(decode_rows(&buf[..buf.len() - 1]), None);
        assert_eq!(decode_rows(&[]), None);
    }
}
