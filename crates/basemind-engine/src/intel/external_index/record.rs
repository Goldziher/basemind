//! What the last ingest of one external index left behind, for the next scan and for `index_status`.
//!
//! The record sits in the index database beside the edges it describes. Its fingerprint lets a scan
//! that changed no source skip an index that has not changed since (the edges of the last ingest are
//! still there); its counts are the coverage `index_status` reports without reading the index again.

use serde::{Deserialize, Serialize};

use std::path::Path;

use super::{ResolvedIndex, resolve_configured};
use crate::config::ExternalIndexesConfig;
use crate::index::IndexDb;

/// How the last ingest of an index ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IngestState {
    /// Read and its edges staged.
    Ingested,
    /// Read and refused or failed.
    Failed,
    /// Not read: missing, oversized, or unchanged since an earlier ingest.
    Skipped,
}

/// The last ingest of one index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestRecord {
    /// The identity of the index and of what it was read under (see [`fingerprint_key`]).
    pub fingerprint: String,
    pub state: IngestState,
    /// The reason an index was skipped or failed, or its staleness note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Documents (or, for a compiler index, files) whose edges were staged.
    pub documents: u64,
    pub edges: u64,
    /// Documents or files whose edges were withdrawn because the source changed after the index.
    pub stale: u64,
    /// Uses of the index that no edge could be made for.
    pub dropped: u64,
}

impl IngestRecord {
    /// A record of `state` with no fingerprint, note or counts.
    pub fn empty(state: IngestState) -> Self {
        Self {
            fingerprint: String::new(),
            state,
            note: None,
            documents: 0,
            edges: 0,
            stale: 0,
            dropped: 0,
        }
    }

    /// The record of the last ingest of the index at `rel`; `None` when it never was, or the row is
    /// not a record.
    pub fn stored(index_db: &IndexDb, rel: &str) -> Option<Self> {
        match index_db.external_index_record(rel) {
            Ok(bytes) => bytes.as_deref().and_then(Self::decode),
            Err(error) => {
                tracing::warn!(%error, index = rel, "could not read the external index record");
                None
            }
        }
    }

    /// The record as stored.
    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// The record `bytes` hold; `None` when they are not one (an older or damaged row).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

/// One configured index in `index_status`: what it is, and what its last ingest left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ExternalIndexCoverage {
    /// The index's path as configured or detected.
    pub path: String,
    /// `scip`, `hiedb` or `indexstore`.
    pub format: String,
    /// How its last ingest ended; absent when it was never ingested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<IngestState>,
    /// Why it was skipped or failed, or how stale it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub documents: u64,
    pub edges: u64,
    pub stale: u64,
    pub dropped: u64,
}

impl ExternalIndexCoverage {
    /// The coverage row of `index` given its stored `record` (`None` when it was never ingested). A
    /// problem with the file itself (missing, oversized) takes the place of the record's note.
    pub fn of(index: &ResolvedIndex, record: Option<&IngestRecord>) -> Self {
        let warning = index.status.warning(&index.rel);
        Self {
            path: index.rel.clone(),
            format: index.format.as_str().to_string(),
            state: record.map(|record| record.state),
            note: warning.or_else(|| record.and_then(|record| record.note.clone())),
            documents: record.map_or(0, |record| record.documents),
            edges: record.map_or(0, |record| record.edges),
            stale: record.map_or(0, |record| record.stale),
            dropped: record.map_or(0, |record| record.dropped),
        }
    }
}

/// One coverage row per index `config` selects for the repository at `root`, in configuration order.
/// Empty, and the disk untouched, unless `[code_intel.external_indexes]` is enabled.
pub fn coverage(root: &Path, config: &ExternalIndexesConfig, index_db: Option<&IndexDb>) -> Vec<ExternalIndexCoverage> {
    resolve_configured(root, config)
        .iter()
        .map(|index| {
            let record = index_db.and_then(|db| IngestRecord::stored(db, &index.rel));
            ExternalIndexCoverage::of(index, record.as_ref())
        })
        .collect()
}

/// The key a record's `fingerprint` is compared on: the index file's identity and the languages the
/// entry limits it to, since a change to either changes the edges an ingest stages.
pub fn fingerprint_key(file_identity: &str, index: &ResolvedIndex) -> String {
    format!(
        "{file_identity}|{}|{}",
        index.format.as_str(),
        index.languages.join(",")
    )
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
