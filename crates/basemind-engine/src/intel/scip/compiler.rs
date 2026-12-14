//! The stage's path for the compiler indexes that are not SCIP (issues #819 and #820): read the
//! database or store with its tool, convert the sites to byte-offset edges under the freshness rule
//! of [`super::compiler_edges`], and write them like a SCIP document's edges.
//!
//! The same replacement rule holds: an edge from the index replaces the engines' edge at its use, and a
//! use it does not cover keeps the engines'. A file of the index's languages that the index no longer
//! has an edge for, or that changed after the index was built, has its earlier index edges withdrawn.

use std::collections::BTreeSet;
use std::time::Duration;

use super::compiler_edges::{Conversion, SiteEdge, convert};
use super::hiedb;
use super::indexstore;
use super::ingest::IngestReport;
use super::proto::PositionEncoding;
use super::stage::{DOCS_PER_BATCH, StageInputs, StageOutcome, StoreSources, stage_document};
use crate::config::ExternalIndexFormat;
use crate::intel::external_index::ResolvedIndex;
use crate::intel::stage_budget::BudgetedWriter;

/// The languages a Haskell index covers when its entry names none.
const HIEDB_LANGUAGES: &[&str] = &["haskell"];
/// The languages an index store covers when its entry names none. C and C++ are left out: their
/// edges come from `scip-clang`, and withdrawing a file's index edges would remove those too.
const INDEXSTORE_LANGUAGES: &[&str] = &["swift", "objc"];

/// The sites a tool printed, and the unit of their columns.
struct Sites {
    tool: &'static str,
    edges: Vec<SiteEdge>,
    malformed: u64,
    encoding: PositionEncoding,
    default_languages: &'static [&'static str],
}

fn read(index: &ResolvedIndex, timeout: Duration) -> Result<Sites, String> {
    match index.format {
        ExternalIndexFormat::Hiedb => {
            let rows = hiedb::read_edges(&index.path, timeout).map_err(|error| error.to_string())?;
            Ok(Sites {
                tool: "hiedb",
                edges: rows.edges,
                malformed: rows.malformed,
                encoding: PositionEncoding::Utf32,
                default_languages: HIEDB_LANGUAGES,
            })
        }
        ExternalIndexFormat::Indexstore => {
            let dump = indexstore::read_edges(&index.path, timeout).map_err(|error| error.to_string())?;
            Ok(Sites {
                tool: "indexstore",
                edges: dump.edges,
                malformed: dump.malformed,
                encoding: PositionEncoding::Utf8,
                default_languages: INDEXSTORE_LANGUAGES,
            })
        }
        ExternalIndexFormat::Scip => Err("a SCIP index is not read by the compiler-index adapters".to_string()),
    }
}

/// Ingest one `hiedb` database or index store and stage its edges.
pub(super) fn ingest(
    inputs: &StageInputs<'_>,
    index: &ResolvedIndex,
    outcome: &mut StageOutcome,
) -> Result<IngestReport, String> {
    let timeout = Duration::from_secs(inputs.config.stage_timeout_secs);
    let sites = read(index, timeout)?;
    let sources = StoreSources {
        root: inputs.root,
        store: inputs.store,
    };
    let conversion = convert(inputs.root, &sites.edges, sites.encoding, index.modified, &sources);
    let languages: BTreeSet<&str> = if index.languages.is_empty() {
        sites.default_languages.iter().copied().collect()
    } else {
        index.languages.iter().map(String::as_str).collect()
    };
    stage(inputs, outcome, &conversion, &languages);
    tracing::info!(
        index = %index.rel,
        tool = sites.tool,
        edges = conversion.edges(),
        stale = conversion.stale_paths.len(),
        dropped = conversion.dropped,
        malformed = sites.malformed,
        "compiler index ingest"
    );
    Ok(report(&sites, &conversion))
}

fn report(sites: &Sites, conversion: &Conversion) -> IngestReport {
    let mut report = IngestReport {
        tool_name: sites.tool.to_string(),
        documents: conversion.files.len() as u64,
        fresh_by_sample: conversion.files.len() as u64,
        edges: conversion.edges(),
        dropped_uses: conversion.dropped,
        malformed_ranges: sites.malformed,
        stale_paths: conversion.stale_paths.clone(),
        ..IngestReport::default()
    };
    if !conversion.stale_paths.is_empty() {
        report
            .stale
            .insert("modified_after_index", conversion.stale_paths.len() as u64);
    }
    report
}

/// Write the rows of every converted file and withdraw those of the index's other files.
fn stage(inputs: &StageInputs<'_>, outcome: &mut StageOutcome, conversion: &Conversion, languages: &BTreeSet<&str>) {
    let mut writer = BudgetedWriter::new(inputs.index_db, DOCS_PER_BATCH, "scip");
    for (path, rows) in &conversion.files {
        stage_document(&mut writer, outcome, path, rows);
    }
    let withdrawn = inputs
        .store
        .index
        .files
        .iter()
        .filter(|(_, entry)| languages.contains(entry.language.as_str()))
        .map(|(rel, _)| rel.to_str_lossy().into_owned())
        .filter(|rel| !conversion.files.contains_key(rel))
        .chain(conversion.stale_paths.iter().cloned())
        .collect::<BTreeSet<String>>();
    for path in withdrawn.iter().filter(|path| !conversion.files.contains_key(*path)) {
        stage_document(&mut writer, outcome, path, &[]);
    }
    if !writer.finish() {
        outcome.committed = false;
    }
}

#[cfg(test)]
#[path = "compiler_tests.rs"]
mod tests;
