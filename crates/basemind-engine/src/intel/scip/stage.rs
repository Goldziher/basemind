//! The SCIP ingest stage of the resolve pass (issue #811).
//!
//! The stage runs after the module stitch, once the per-file engines' edges are in the index. For each
//! configured, usable SCIP index it ingests the documents ([`super::ingest`]) and, document by
//! document, makes the index's edges the edges of the uses it covers
//! ([`crate::index::writer::scip_edges`]); the engines keep every use the index does not cover.
//!
//! With `[code_intel.external_indexes]` off or no index configured the stage reads nothing and
//! returns an empty outcome. A failing index is a warning in the outcome, never a scan failure.
//!
//! A use whose SCIP edge is withdrawn (its document went stale, or the index no longer names it) has
//! lost the engine's edge when SCIP replaced it. Those files come back in
//! [`StageOutcome::reresolve`] for the caller to resolve again.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::config::{ExternalIndexFormat, ExternalIndexesConfig};
use crate::index::IndexDb;
use crate::index::writer::scip_edges::ScipEdgeRow;
use crate::intel::external_index::record::{IngestRecord, IngestState, fingerprint_key};
use crate::intel::external_index::staleness::{IndexStaleness, read_sidecar};
use crate::intel::external_index::{self, ResolvedIndex};
use crate::intel::model::RESOLVE_EPOCH;
use crate::intel::stage_budget::BudgetedWriter;
use crate::intel::stage_memory;
use crate::path::RelPath;
use crate::store::Store;

use super::fingerprint::IndexFingerprint;
use super::ingest::{self, IngestError, IngestOptions, IngestReport, SourceFile, SourceProvider};
use super::reader::ReadLimits;

/// Documents staged per commit.
pub(super) const DOCS_PER_BATCH: usize = 256;
/// Largest source file the ingest reads to verify a document.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
/// Why an index that was not read was left alone.
pub const UNCHANGED_REASON: &str = "unchanged since its last ingest";

/// What happened to one index.
#[derive(Debug)]
pub enum IndexRun {
    /// Ingested; the report carries the counts and coverage.
    Ingested(Box<IngestReport>),
    /// Not read, with the reason (a missing or oversized index).
    Skipped(String),
    /// Read and refused or failed.
    Failed(String),
}

/// One index's outcome.
#[derive(Debug)]
pub struct IndexOutcome {
    pub rel: String,
    pub run: IndexRun,
    /// The index-level staleness note for `index_status` and `resolution_note`.
    pub staleness_note: Option<String>,
}

/// What the stage did.
#[derive(Debug, Default)]
pub struct StageOutcome {
    pub indexes: Vec<IndexOutcome>,
    /// Files whose engine edges SCIP had replaced and no longer covers: resolve them again.
    pub reresolve: Vec<String>,
    /// Every index commit succeeded.
    pub committed: bool,
}

/// The stage's inputs.
pub struct StageInputs<'a> {
    pub root: &'a Path,
    pub store: &'a Store,
    pub index_db: &'a IndexDb,
    pub config: &'a ExternalIndexesConfig,
    /// How many commits `HEAD` is ahead of the given commit; `None` when unknown.
    pub commits_behind: &'a dyn Fn(&str) -> Option<u32>,
    /// Leave an index alone when it is unchanged since its last ingest. Only right when the edges
    /// that ingest staged are still in place: nothing resolved the files since.
    pub reuse_unchanged: bool,
}

pub(super) struct StoreSources<'a> {
    pub(super) root: &'a Path,
    pub(super) store: &'a Store,
}

impl SourceProvider for StoreSources<'_> {
    fn language(&self, rel: &str) -> Option<String> {
        self.store.lookup(rel).map(|entry| entry.language.clone())
    }

    fn read(&self, rel: &str) -> Option<SourceFile> {
        let path = self.root.join(rel);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_SOURCE_BYTES {
            return None;
        }
        Some(SourceFile {
            bytes: std::fs::read(&path).ok()?,
            modified: meta.modified().ok(),
        })
    }
}

/// Run the stage over every index `inputs.config` selects.
pub fn run_stage(inputs: &StageInputs<'_>) -> StageOutcome {
    let mut outcome = StageOutcome {
        committed: true,
        ..StageOutcome::default()
    };
    for index in external_index::resolve_configured(inputs.root, inputs.config) {
        let (run, staleness_note) = run_index(inputs, &index, &mut outcome);
        outcome.indexes.push(IndexOutcome {
            rel: index.rel,
            run,
            staleness_note,
        });
    }
    outcome
}

fn run_index(
    inputs: &StageInputs<'_>,
    index: &ResolvedIndex,
    outcome: &mut StageOutcome,
) -> (IndexRun, Option<String>) {
    if let Some(warning) = index.status.warning(&index.rel) {
        tracing::warn!(index = %index.rel, "{warning}");
        let run = IndexRun::Skipped(warning);
        remember(inputs.index_db, &index.rel, record_of(&run, None), true);
        return (run, None);
    }
    let note = staleness_note(inputs, index);
    if let Some(note) = &note {
        tracing::warn!(index = %index.rel, "{note}");
    }
    let key = fingerprint_of(index);
    if inputs.reuse_unchanged && is_unchanged(inputs, index, key.as_deref()) {
        tracing::debug!(index = %index.rel, "{UNCHANGED_REASON}");
        return (IndexRun::Skipped(UNCHANGED_REASON.to_string()), note);
    }
    let ingested = match index.format {
        ExternalIndexFormat::Scip => ingest_index(inputs, index, outcome).map_err(|error| error.to_string()),
        ExternalIndexFormat::Hiedb | ExternalIndexFormat::Indexstore => {
            super::compiler::ingest(inputs, index, outcome)
        }
    };
    let run = match ingested {
        Ok(report) => IndexRun::Ingested(Box::new(report)),
        Err(error) => {
            tracing::warn!(index = %index.rel, %error, "external index not ingested");
            IndexRun::Failed(error)
        }
    };
    let record = IngestRecord {
        fingerprint: key.unwrap_or_default(),
        ..record_of(&run, note.as_deref())
    };
    remember(inputs.index_db, &index.rel, record, outcome.committed);
    (run, note)
}

/// The fingerprint key of `index` under the current resolver epoch; `None` when it cannot be read.
fn fingerprint_of(index: &ResolvedIndex) -> Option<String> {
    let identity = IndexFingerprint::of(&index.path, RESOLVE_EPOCH).ok()?.key();
    Some(fingerprint_key(&identity, index))
}

/// Whether the record of the last ingest of `index` says it was read whole under `key`.
fn is_unchanged(inputs: &StageInputs<'_>, index: &ResolvedIndex, key: Option<&str>) -> bool {
    let Some(key) = key else {
        return false;
    };
    IngestRecord::stored(inputs.index_db, &index.rel)
        .is_some_and(|record| record.state == IngestState::Ingested && record.fingerprint == key)
}

fn record_of(run: &IndexRun, note: Option<&str>) -> IngestRecord {
    let note = note.map(str::to_string);
    match run {
        IndexRun::Ingested(report) => IngestRecord {
            note,
            documents: report.documents,
            edges: report.edges,
            stale: report.stale_total(),
            dropped: report.dropped_uses,
            ..IngestRecord::empty(IngestState::Ingested)
        },
        IndexRun::Failed(reason) => IngestRecord {
            note: Some(reason.clone()),
            ..IngestRecord::empty(IngestState::Failed)
        },
        IndexRun::Skipped(reason) => IngestRecord {
            note: Some(reason.clone()),
            ..IngestRecord::empty(IngestState::Skipped)
        },
    }
}

/// Store `record` as the last ingest of the index at `rel`. An ingest whose edges were not all
/// committed (`committed` false) leaves no record, so the next scan reads the index again.
fn remember(index_db: &IndexDb, rel: &str, record: IngestRecord, committed: bool) {
    let stored = if committed || record.state != IngestState::Ingested {
        index_db.set_external_index_record(rel, &record.encode())
    } else {
        index_db.clear_external_index_record(rel)
    };
    if let Err(error) = stored {
        tracing::warn!(%error, index = rel, "could not record the external index ingest");
    }
}

fn staleness_note(inputs: &StageInputs<'_>, index: &ResolvedIndex) -> Option<String> {
    let sidecar = read_sidecar(&index.path)?;
    let behind = (inputs.commits_behind)(&sidecar.head);
    IndexStaleness::classify(behind, inputs.config.max_commits_behind).note(&index.rel)
}

fn ingest_index(
    inputs: &StageInputs<'_>,
    index: &ResolvedIndex,
    outcome: &mut StageOutcome,
) -> Result<IngestReport, IngestError> {
    let fingerprint = IndexFingerprint::of(&index.path, RESOLVE_EPOCH).map_err(IngestError::Open)?;
    let path = index.path.clone();
    let open = move || -> std::io::Result<Box<dyn Read>> { Ok(Box::new(File::open(&path)?)) };
    let options = IngestOptions {
        root: inputs.root,
        languages: &index.languages,
        index_modified: index.modified,
        limits: ReadLimits {
            max_index_bytes: index.max_bytes,
            max_document_bytes: ReadLimits::DEFAULT_MAX_DOCUMENT_BYTES,
        },
        deadline: Some(Instant::now() + Duration::from_secs(inputs.config.stage_timeout_secs)),
    };
    let sources = StoreSources {
        root: inputs.root,
        store: inputs.store,
    };
    let mut writer = BudgetedWriter::new(inputs.index_db, DOCS_PER_BATCH, "scip");
    let report = ingest::ingest(&open, &options, &sources, &mut |doc| {
        let rows: Vec<ScipEdgeRow> = doc
            .edges
            .iter()
            .map(|edge| ScipEdgeRow {
                use_start: edge.use_start,
                def_path: RelPath::from(&*edge.def_path),
                def_start: edge.def_start,
            })
            .collect();
        stage_document(&mut writer, outcome, doc.path, &rows);
    });
    if !writer.finish() {
        outcome.committed = false;
    }
    let report = report?;
    retract_stale(inputs.index_db, outcome, &report.stale_paths);
    stage_memory::record("scip_ingest_done", Some(report.heap_bytes));
    tracing::info!(
        index = %index.rel,
        fingerprint = %fingerprint.key(),
        documents = report.documents,
        fresh = report.fresh_by_text + report.fresh_by_sample,
        stale = report.stale_total(),
        edges = report.edges,
        external_uses = report.external_uses,
        timed_out = report.timed_out,
        "scip ingest"
    );
    Ok(report)
}

pub(super) fn stage_document(
    writer: &mut BudgetedWriter<'_>,
    outcome: &mut StageOutcome,
    path: &str,
    rows: &[ScipEdgeRow],
) {
    let use_rel = RelPath::from(path);
    match writer.writer().replace_with_scip_edges(&use_rel, rows) {
        Ok(replaced) if replaced.scip_orphaned > 0 => outcome.reresolve.push(path.to_string()),
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%error, path, "could not stage scip edges");
            outcome.committed = false;
        }
    }
    writer.item_staged();
}

/// Withdraw the SCIP edges an earlier ingest wrote in files whose documents are stale now.
fn retract_stale(index_db: &IndexDb, outcome: &mut StageOutcome, stale_paths: &[String]) {
    let mut writer = BudgetedWriter::new(index_db, DOCS_PER_BATCH, "scip");
    for path in stale_paths {
        stage_document(&mut writer, outcome, path, &[]);
    }
    if !writer.finish() {
        outcome.committed = false;
    }
}

#[cfg(test)]
#[path = "stage_tests.rs"]
mod tests;
