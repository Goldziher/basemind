//! The `memory` table: one vector row per saved note.
//!
//! The Fjall `memory_by_key` record is the truth for a note; a row here only makes it findable by
//! meaning. A caller must join every hit against that record (see `crate::engine::memory::vectors`).

use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use futures::TryStreamExt;
use lancedb::arrow::arrow_array::builder::{
    FixedSizeListBuilder, Float32Builder, ListBuilder, StringBuilder, TimestampMicrosecondBuilder,
};
use lancedb::arrow::arrow_array::{RecordBatch, StringArray};
use lancedb::query::{ExecutableQuery, QueryBase};

use super::schema::{MEMORY_TABLE, memory_schema};
use super::{LanceStore, MemoryHit, MemoryRow, escape_sql_literal, memory_namespace_predicate};
use crate::scan_retrieval::RetrievalError;

/// The rows of one memory namespace, by key: the `updated_at` each was embedded from, and the keys
/// that have more than one row (two processes upserting the same note at once).
#[derive(Debug, Default)]
pub struct MemoryStamps {
    pub stamps: ahash::AHashMap<String, i64>,
    pub duplicated: ahash::AHashSet<String>,
}

/// Predicate selecting the rows of `keys` in one `(scope, visibility, agent_id)` namespace.
pub(super) fn memory_keys_predicate(scope: &str, visibility: &str, agent_id: &str, keys: &[&str]) -> String {
    let list = keys
        .iter()
        .map(|key| format!("'{}'", escape_sql_literal(key)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} AND key IN ({list})",
        memory_namespace_predicate(scope, visibility, agent_id)
    )
}

impl LanceStore {
    /// Insert / upsert one memory row keyed by `(scope, visibility, agent_id, key)`.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the row cannot be written.
    pub fn upsert_memory(&self, row: MemoryRow) -> Result<(), RetrievalError> {
        self.upsert_memory_rows(std::slice::from_ref(&row))
    }

    /// Upsert the rows of ONE `(scope, visibility, agent_id)` namespace: one delete, then one
    /// insert. For each key the delete takes the rows embedded from the same write or an earlier
    /// one, so it removes the duplicates two racing writers left, and run again with the same rows
    /// it leaves the same table. A row embedded from a LATER write stays: a caller that embedded
    /// from a listing may be behind a save made since, and must not remove that save's row.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be written, or the rows span more than one
    /// namespace.
    pub fn upsert_memory_rows(&self, rows: &[MemoryRow]) -> Result<(), RetrievalError> {
        let Some(first) = rows.first() else {
            return Ok(());
        };
        if rows
            .iter()
            .any(|r| r.scope != first.scope || r.visibility != first.visibility || r.agent_id != first.agent_id)
        {
            return Err(RetrievalError::Store(
                "memory rows of more than one namespace in one upsert".into(),
            ));
        }
        let superseded = rows
            .iter()
            .map(|row| {
                format!(
                    "(key = '{}' AND updated_at <= to_timestamp_micros({}))",
                    escape_sql_literal(&row.key),
                    row.updated_at
                )
            })
            .collect::<Vec<_>>()
            .join(" OR ");
        let predicate = format!(
            "{} AND ({superseded})",
            memory_namespace_predicate(&first.scope, &first.visibility, &first.agent_id)
        );
        let batch = build_memory_batch(self.inner.dim, rows).map_err(|error| RetrievalError::store(&error))?;
        self.inner
            .rt()
            .block_on(async {
                let table = self.memory_table().await?;
                table.delete(&predicate).await.context("delete previous memory rows")?;
                self.after_commit(&table, MEMORY_TABLE).await;
                table.add(batch).execute().await.context("insert memory rows")?;
                self.after_commit(&table, MEMORY_TABLE).await;
                anyhow::Ok(())
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Insert rows without removing the ones their keys already have: what a writer racing another
    /// leaves behind.
    #[cfg(test)]
    pub(crate) fn add_memory_rows_unchecked(&self, rows: &[MemoryRow]) -> Result<()> {
        let batch = build_memory_batch(self.inner.dim, rows)?;
        self.inner.rt().block_on(async {
            let table = self.memory_table().await?;
            table.add(batch).execute().await.context("insert memory rows")?;
            anyhow::Ok(())
        })
    }

    /// Delete one memory entry by `(scope, visibility, agent_id, key)`. Returns the
    /// number of rows LanceDB actually deleted (`0` when no row matched the predicate).
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted.
    pub fn delete_memory(
        &self,
        scope: &str,
        visibility: &str,
        agent_id: &str,
        key: &str,
    ) -> Result<u64, RetrievalError> {
        self.delete_memory_keys(scope, visibility, agent_id, &[key], None)
    }

    /// Delete the rows of `keys` in one namespace with one predicate. With `written_by`, only rows
    /// whose `updated_at` is at or before that instant (microseconds) go: a caller that decided
    /// from an earlier listing must not remove a row written since.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted.
    pub fn delete_memory_keys(
        &self,
        scope: &str,
        visibility: &str,
        agent_id: &str,
        keys: &[&str],
        written_by: Option<i64>,
    ) -> Result<u64, RetrievalError> {
        if keys.is_empty() {
            return Ok(0);
        }
        let mut predicate = memory_keys_predicate(scope, visibility, agent_id, keys);
        if let Some(micros) = written_by {
            predicate.push_str(&format!(" AND updated_at <= to_timestamp_micros({micros})"));
        }
        self.inner
            .rt()
            .block_on(async {
                let table = self.memory_table().await?;
                let result = table.delete(&predicate).await.context("delete memory rows")?;
                self.after_commit(&table, MEMORY_TABLE).await;
                anyhow::Ok(result.num_deleted_rows)
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Delete one note's rows like [`Self::delete_memory`], then purge the table
    /// ([`super::batch::purge_table`]): the rows are gone from its files and from every earlier
    /// version, not only hidden. Returns the number of rows deleted.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted or the table cannot be purged.
    pub fn purge_memory(
        &self,
        scope: &str,
        visibility: &str,
        agent_id: &str,
        key: &str,
    ) -> Result<u64, RetrievalError> {
        self.purge_memory_where(&memory_keys_predicate(scope, visibility, agent_id, &[key]))
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Delete every row of the table, of every scope, tier and owner, and purge it as
    /// [`Self::purge_memory`] does. Returns the number of rows deleted.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted or the table cannot be purged.
    pub fn purge_all_memory(&self) -> Result<u64, RetrievalError> {
        self.purge_memory_where("true")
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Delete and purge every memory row of `scope`, of every tier and owner: the host backend's
    /// counterpart of [`Self::purge_all_memory`], which this scope's notes belong to.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted or the table cannot be purged.
    pub fn clear_memory_scope(&self, scope: &str) -> Result<u64, RetrievalError> {
        let predicate = format!("scope = '{}'", escape_sql_literal(scope));
        self.purge_memory_where(&predicate)
            .map_err(|error| RetrievalError::store(&error))
    }

    /// Delete and purge every memory row of one `(scope, visibility, agent_id)` namespace.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the rows cannot be deleted or the table cannot be purged.
    pub fn clear_memory_namespace(
        &self,
        scope: &str,
        visibility: &str,
        agent_id: &str,
    ) -> Result<u64, RetrievalError> {
        self.purge_memory_where(&memory_namespace_predicate(scope, visibility, agent_id))
            .map_err(|error| RetrievalError::store(&error))
    }

    fn purge_memory_where(&self, predicate: &str) -> Result<u64> {
        self.inner.rt().block_on(async {
            let table = self.memory_table().await?;
            let result = table.delete(predicate).await.context("delete memory rows")?;
            super::batch::purge_table(&table)
                .await
                .context("purge the memory table")?;
            anyhow::Ok(result.num_deleted_rows)
        })
    }

    /// Rows of the memory table that a delete marked and no data file has dropped yet.
    #[cfg(all(test, feature = "memory"))]
    pub(crate) fn memory_rows_marked_deleted(&self) -> Result<Option<usize>> {
        self.inner.rt().block_on(async {
            let table = self.memory_table().await?;
            anyhow::Ok(table.stats().await.context("memory table stats")?.num_deleted_rows)
        })
    }

    async fn memory_table(&self) -> Result<lancedb::Table> {
        self.inner
            .connection
            .open_table(MEMORY_TABLE)
            .execute()
            .await
            .with_context(|| format!("open {MEMORY_TABLE} table"))
    }

    /// Which write of each note one `(scope, visibility, agent_id)` namespace holds a vector for.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read.
    pub fn memory_stamps(&self, scope: &str, visibility: &str, agent_id: &str) -> Result<MemoryStamps, RetrievalError> {
        use lancedb::arrow::arrow_array::TimestampMicrosecondArray;
        use lancedb::query::Select;

        self.inner
            .rt()
            .block_on(async {
                let table = self.memory_table().await?;
                let mut stream = table
                    .query()
                    .only_if(memory_namespace_predicate(scope, visibility, agent_id))
                    .select(Select::columns(&["key", "updated_at"]))
                    .execute()
                    .await
                    .context("list memory rows")?;
                let mut found = MemoryStamps::default();
                while let Some(batch) = stream.try_next().await.context("stream next batch")? {
                    let key = batch
                        .column_by_name("key")
                        .and_then(|c| c.as_any().downcast_ref::<StringArray>())
                        .ok_or_else(|| anyhow!("`key` column missing"))?;
                    let updated = batch
                        .column_by_name("updated_at")
                        .and_then(|c| c.as_any().downcast_ref::<TimestampMicrosecondArray>())
                        .ok_or_else(|| anyhow!("`updated_at` column missing"))?;
                    for i in 0..batch.num_rows() {
                        if found
                            .stamps
                            .insert(key.value(i).to_string(), updated.value(i))
                            .is_some()
                        {
                            found.duplicated.insert(key.value(i).to_string());
                        }
                    }
                }
                anyhow::Ok(found)
            })
            .map_err(|error| RetrievalError::store(&error))
    }

    /// KNN over the memory table for one `(scope, visibility, agent_id)` namespace, optionally
    /// only rows carrying one of `tags`.
    ///
    /// The `visibility` + `agent_id` predicate is mandatory so an individual search never
    /// returns another agent's rows and a group search only sees group rows. A row's tags are the
    /// note's as of the write the row was embedded from, so the `tags` filter (a row carrying any
    /// of them; empty for none) is exact for every row the caller's join against the notes keeps.
    ///
    /// # Errors
    ///
    /// [`RetrievalError::Store`] when the table cannot be read or the query vector has another
    /// dimension than the store.
    pub fn search_memory(
        &self,
        scope: &str,
        visibility: &str,
        agent_id: &str,
        query: Vec<f32>,
        limit: usize,
        tags: &[String],
    ) -> Result<Vec<MemoryHit>, RetrievalError> {
        use lancedb::query::Select;

        if query.len() != usize::from(self.inner.dim) {
            return Err(RetrievalError::Store(
                format!(
                    "query vector dim {} does not match store dim {}",
                    query.len(),
                    self.inner.dim
                )
                .into(),
            ));
        }
        let mut predicate = memory_namespace_predicate(scope, visibility, agent_id);
        if !tags.is_empty() {
            let any: Vec<String> = tags
                .iter()
                .map(|tag| format!("array_has(tags, '{}')", escape_sql_literal(tag)))
                .collect();
            predicate.push_str(&format!(" AND ({})", any.join(" OR ")));
        }
        self.inner
            .rt()
            .block_on(async {
                let table = self.memory_table().await?;
                let mut stream = table
                    .vector_search(query)
                    .context("build memory vector search")?
                    .limit(limit)
                    .only_if(predicate)
                    .select(Select::columns(&["key", "updated_at", "_distance"]))
                    .execute()
                    .await
                    .context("run memory search")?;
                let mut hits = Vec::new();
                while let Some(batch) = stream.try_next().await.context("stream next batch")? {
                    decode_memory_hits(&batch, &mut hits)?;
                }
                anyhow::Ok(hits)
            })
            .map_err(|error| RetrievalError::store(&error))
    }
}

fn build_memory_batch(dim: u16, rows: &[MemoryRow]) -> Result<RecordBatch> {
    let mut scope = StringBuilder::new();
    let mut key = StringBuilder::new();
    let mut value = StringBuilder::new();
    let mut tags = ListBuilder::new(StringBuilder::new());
    let mut visibility = StringBuilder::new();
    let mut agent_id = StringBuilder::new();
    let mut embedding = FixedSizeListBuilder::new(Float32Builder::new(), i32::from(dim));
    let mut created = TimestampMicrosecondBuilder::new();
    let mut updated = TimestampMicrosecondBuilder::new();

    for r in rows {
        if r.embedding.len() != usize::from(dim) {
            return Err(anyhow!(
                "memory row embedding dim {} does not match store dim {}",
                r.embedding.len(),
                dim
            ));
        }
        scope.append_value(&r.scope);
        key.append_value(&r.key);
        // The column stays for stores created with it; the text is never written to it.
        value.append_value("");
        for t in &r.tags {
            tags.values().append_value(t);
        }
        tags.append(true);
        visibility.append_value(&r.visibility);
        agent_id.append_value(&r.agent_id);
        for v in &r.embedding {
            embedding.values().append_value(*v);
        }
        embedding.append(true);
        created.append_value(r.created_at);
        updated.append_value(r.updated_at);
    }

    let schema = memory_schema(dim);
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(scope.finish()),
            Arc::new(key.finish()),
            Arc::new(value.finish()),
            Arc::new(tags.finish()),
            Arc::new(visibility.finish()),
            Arc::new(agent_id.finish()),
            Arc::new(embedding.finish()),
            Arc::new(created.finish()),
            Arc::new(updated.finish()),
        ],
    )
    .context("assemble memory batch")
}

fn decode_memory_hits(batch: &RecordBatch, out: &mut Vec<MemoryHit>) -> Result<()> {
    use lancedb::arrow::arrow_array::{Float32Array, TimestampMicrosecondArray};
    let key = batch
        .column_by_name("key")
        .and_then(|c| c.as_any().downcast_ref::<StringArray>())
        .ok_or_else(|| anyhow!("`key` column missing"))?;
    let updated = batch
        .column_by_name("updated_at")
        .and_then(|c| c.as_any().downcast_ref::<TimestampMicrosecondArray>())
        .ok_or_else(|| anyhow!("`updated_at` column missing"))?;
    let distance = batch
        .column_by_name("_distance")
        .and_then(|c| c.as_any().downcast_ref::<Float32Array>());

    for i in 0..batch.num_rows() {
        out.push(MemoryHit {
            key: key.value(i).to_string(),
            updated_at: updated.value(i),
            distance: distance.map(|d| d.value(i)).unwrap_or(0.0),
        });
    }
    Ok(())
}
