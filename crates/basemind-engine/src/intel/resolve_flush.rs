//! The unflushed-row bound the resolve pass keeps between chunks.
//!
//! Staging a chunk writes its `refs_by_def` and `refs_by_path` rows into fjall memtables. fjall
//! flushes a memtable only when it fills, and a flush that lags the writer leaves sealed memtables
//! queued behind the active one, so on a large corpus the pass holds hundreds of MiB of rows that
//! are already durable in the journal. [`FlushBound`] names how many unflushed bytes the pass
//! tolerates; [`settle`] flushes the largest memtables once a chunk's staging pushes past it, which
//! also makes the writer wait for the flush worker instead of outrunning it.

use crate::index::IndexDb;

/// Environment variable overriding [`DEFAULT_FLUSH_BOUND_MB`], in MiB. `0` turns the settling off.
pub(crate) const FLUSH_BOUND_ENV: &str = "BASEMIND_RESOLVE_FLUSH_MB";

/// Unflushed MiB the resolve pass tolerates between chunks by default. Large enough that a small
/// repository never flushes mid-pass, small enough to cap the memtable share of the peak.
const DEFAULT_FLUSH_BOUND_MB: u64 = 64;

const MIB: u64 = 1 << 20;

/// How many unflushed index bytes the resolve pass tolerates before it flushes between chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlushBound {
    bytes: Option<u64>,
}

impl FlushBound {
    /// The bound set by [`FLUSH_BOUND_ENV`], or the default when it is unset or not a whole number
    /// of MiB (the latter is logged).
    pub(crate) fn from_env() -> Self {
        Self::parse(std::env::var(FLUSH_BOUND_ENV).ok().as_deref())
    }

    fn parse(raw: Option<&str>) -> Self {
        let mb = match raw.map(str::trim) {
            None | Some("") => DEFAULT_FLUSH_BOUND_MB,
            Some(text) => text.parse::<u64>().unwrap_or_else(|_| {
                tracing::warn!(
                    value = text,
                    "{FLUSH_BOUND_ENV} is not a whole number of MiB; using the default {DEFAULT_FLUSH_BOUND_MB}"
                );
                DEFAULT_FLUSH_BOUND_MB
            }),
        };
        Self {
            bytes: (mb > 0).then(|| mb.saturating_mul(MIB)),
        }
    }

    /// The bound in bytes; `None` when settling is off.
    pub(crate) fn bytes(self) -> Option<u64> {
        self.bytes
    }

    /// Whether `unflushed` bytes are past the bound (never, when settling is off).
    pub(crate) fn exceeded(self, unflushed: u64) -> bool {
        self.bytes.is_some_and(|bound| unflushed > bound)
    }
}

/// Flush the index's largest memtables when more than `bound` sits unflushed. Returns how many
/// keyspaces were flushed.
pub(crate) fn settle(index_db: &IndexDb, bound: FlushBound) -> usize {
    let Some(limit) = bound.bytes() else {
        return 0;
    };
    if !bound.exceeded(index_db.unflushed_bytes()) && !index_db.journal_over_ceiling() {
        return 0;
    }
    index_db.settle_write_buffer_above(limit)
}

/// The step after a chunk's rows are staged: [`settle`] the write buffer, then record the
/// `chunk_staged` memory reading with what is still unflushed.
pub(crate) fn after_chunk(index_db: &IndexDb, bound: FlushBound) {
    let flushed = settle(index_db, bound);
    crate::intel::stage_memory::record_with_unflushed("chunk_staged", None, Some(index_db.unflushed_bytes()));
    if flushed > 0 {
        tracing::debug!(flushed, "resolve pass: flushed memtables between chunks");
    }
}

#[cfg(test)]
#[path = "resolve_flush_tests.rs"]
mod tests;
