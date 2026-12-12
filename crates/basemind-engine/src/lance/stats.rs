//! What a dataset records and holds, read without ranking a row.
//!
//! Two questions are answered here, both from the files a store already writes: what its
//! `meta.json` records (the dimension, the model key and the table-layout version an open checks)
//! and how many rows its tables carry. A component that owns the datasets answers both over the
//! wire (`VectorStats`, ADR-0065), and it must answer them from the same `meta.json` and the same
//! tables the engine reads, so a helper and the core cannot disagree about what is on disk.
//!
//! [`recorded_store`] reads the metadata without opening anything, which is what lets a helper
//! refuse a dataset before an open would wipe it for a different model or dimension.

use std::path::Path;

use anyhow::Context;

use super::{LanceMeta, LanceStore, META_FILE};
use crate::scan_retrieval::RetrievalError;

/// The state a dataset's `meta.json` records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedStore {
    /// The vector length every row was written with.
    pub dim: u16,
    /// The model key ([`crate::embeddings::model_key`]) the rows were embedded with.
    pub model: String,
    /// The table-layout version ([`super::VECTOR_STORE_VER`]) the tables were written with.
    pub store_version: u32,
}

/// What a dataset records and holds: [`RecordedStore`] and its row count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreStats {
    /// The vector length the dataset records.
    pub dim: u16,
    /// The model the dataset records.
    pub model: String,
    /// How many rows the dataset holds across the tables named by its collection.
    pub rows: u64,
    /// The dataset's recorded store version.
    pub store_version: u32,
}

/// The store at `dir` as its `meta.json` records it, or `None` when nothing was written there.
///
/// # Errors
///
/// [`RetrievalError::Store`] when the file exists but does not parse: a directory this build cannot
/// name is not one it may overwrite, so the failure is reported rather than read as "no store".
pub fn recorded_store(dir: &Path) -> Result<Option<RecordedStore>, RetrievalError> {
    let path = dir.join(META_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            let error = anyhow::Error::from(error).context(format!("read {}", path.display()));
            return Err(RetrievalError::store(&error));
        }
    };
    let meta: LanceMeta = serde_json::from_slice(&bytes).map_err(|error| {
        let error =
            anyhow::Error::from(error).context(format!("unreadable {}; `basemind scan` rebuilds it", path.display()));
        RetrievalError::store(&error)
    })?;
    Ok(Some(RecordedStore {
        dim: meta.dim,
        model: meta.embedding_model,
        store_version: meta.schema_ver,
    }))
}

impl LanceStore {
    /// How many rows the table `name` of this store holds, `0` for a table the store does not have.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be listed or counted.
    pub fn table_rows(&self, name: &str) -> Result<u64, RetrievalError> {
        self.inner
            .rt()
            .block_on(async {
                let tables: Vec<String> = self
                    .inner
                    .connection
                    .table_names()
                    .execute()
                    .await
                    .context("list lance tables")?;
                if !tables.iter().any(|table| table == name) {
                    return Ok(0);
                }
                let table = self
                    .inner
                    .connection
                    .open_table(name)
                    .execute()
                    .await
                    .with_context(|| format!("open {name} table"))?;
                table.count_rows(None).await.with_context(|| format!("count {name}"))
            })
            .map(|rows| rows as u64)
            .map_err(|error| RetrievalError::store(&error))
    }
}
