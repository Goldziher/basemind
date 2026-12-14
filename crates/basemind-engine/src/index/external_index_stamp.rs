//! The record of the last ingest of each external index, kept in the `meta` keyspace (issue #1011).
//!
//! The value is opaque here (`intel::external_index::record::IngestRecord` encodes it). The edges the
//! record describes live in the resolution keyspaces, so the record is only as durable as they are:
//! a rebuild of the index drops both.

use super::{IndexDb, IndexError};

const META_EXTERNAL_INDEX_PREFIX: &str = "external_index:";

fn key(rel: &str) -> Vec<u8> {
    format!("{META_EXTERNAL_INDEX_PREFIX}{rel}").into_bytes()
}

impl IndexDb {
    /// The record of the last ingest of the external index at `rel`; `None` when it never was.
    pub(crate) fn external_index_record(&self, rel: &str) -> Result<Option<Vec<u8>>, IndexError> {
        Ok(self.meta.get(&key(rel))?.map(|bytes| bytes.to_vec()))
    }

    /// Record the last ingest of the external index at `rel`. Only the SCIP ingest writes one, so a
    /// build without it does not carry the setter.
    #[cfg(feature = "code-intel-scip")]
    pub(crate) fn set_external_index_record(&self, rel: &str, record: &[u8]) -> Result<(), IndexError> {
        self.meta.insert(&key(rel), record)?;
        Ok(())
    }

    /// Forget the record of the external index at `rel`, so the next scan reads it again. Set beside
    /// the write above; a build without the ingest does not carry it.
    #[cfg(feature = "code-intel-scip")]
    pub(crate) fn clear_external_index_record(&self, rel: &str) -> Result<(), IndexError> {
        self.meta.remove(&key(rel))?;
        Ok(())
    }
}
