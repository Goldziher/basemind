//! SCIP occurrences to definition and reference edges (issue #811), under the freshness rules of
//! #810.
//!
//! The index is read twice, streaming each time, so memory is one document, the symbol table and the
//! definitions table, never the index:
//!
//! 1. **Definitions.** Each document is checked for freshness against the file on disk. A fresh one
//!    contributes its definition occurrences (`Definition` role) to a table keyed by interned symbol;
//!    a symbol defined at several sites keeps every site (bounded per symbol). A stale document
//!    contributes nothing, so no edge points into it.
//! 2. **References.** Each fresh document's non-definition occurrences become edges to the sites of
//!    their symbol. A document-local symbol (`local N`) binds only inside its document. A symbol with
//!    no definition in an indexed fresh document is external and yields no edge.
//!
//! The caller receives one [`DocEdges`] per fresh document, in index order, and decides how to write
//! them (see [`super::stage`]). The wall-clock deadline is checked between documents: a timeout in the
//! first pass emits nothing, one in the second leaves the documents already emitted in place.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use ahash::AHashMap;
use thiserror::Error;

use super::fresh::{self, Basis, StaleReason};
use super::paths::{self, RootError};
use super::position::LineIndex;
use super::proto::{Document, ROLE_IMPORT, ROLE_READ_ACCESS, ROLE_WRITE_ACCESS};
use super::reader::{self, Flow, Item, ReadError, ReadLimits, VisitError};
use super::symbol;

/// Most definition sites kept for one symbol; a symbol defined more often than this (a header's
/// declarations repeated across a build) keeps the first ones and counts the rest.
pub const MAX_SITES_PER_SYMBOL: usize = 256;
/// Estimated heap bytes per interned symbol beyond its text: the map entry and its id.
const SYMBOL_OVERHEAD_BYTES: u64 = 56;
/// Estimated heap bytes of one definition site.
const SITE_BYTES: u64 = 32;

/// A source file as the ingest needs it.
pub struct SourceFile {
    pub bytes: Vec<u8>,
    pub modified: Option<SystemTime>,
}

/// Where the ingest finds the repository's files.
pub trait SourceProvider {
    /// The language of the indexed file `rel`; `None` when `rel` is not an indexed file.
    fn language(&self, rel: &str) -> Option<String>;
    /// The current content of `rel`; `None` when it cannot be read.
    fn read(&self, rel: &str) -> Option<SourceFile>;
}

/// What the occurrence is, for the edge kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EdgeRole {
    Reference,
    Read,
    Write,
    Import,
}

/// One use bound to one definition site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipEdge {
    pub use_start: u32,
    pub use_end: u32,
    pub def_path: Arc<str>,
    pub def_start: u32,
    pub def_end: u32,
    pub role: EdgeRole,
}

/// The edges of the uses in one fresh document.
pub struct DocEdges<'a> {
    pub path: &'a str,
    pub edges: Vec<ScipEdge>,
}

/// The knobs of one ingest.
pub struct IngestOptions<'a> {
    /// The repository root.
    pub root: &'a Path,
    /// Languages to ingest (the store's names); empty for all.
    pub languages: &'a [String],
    /// The index file's mtime, for the document freshness rule.
    pub index_modified: Option<SystemTime>,
    pub limits: ReadLimits,
    pub deadline: Option<Instant>,
}

/// Documents of one language and how many were fresh.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LanguageCoverage {
    pub fresh: u64,
    pub stale: u64,
}

/// What an ingest did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IngestReport {
    pub tool_name: String,
    pub tool_version: String,
    pub documents: u64,
    pub fresh_by_text: u64,
    pub fresh_by_sample: u64,
    /// Stale documents by reason (`StaleReason::as_str`).
    pub stale: BTreeMap<&'static str, u64>,
    /// Repo-relative paths of the stale documents.
    pub stale_paths: Vec<String>,
    pub skipped_unindexed: u64,
    pub skipped_language: u64,
    pub skipped_unsafe_path: u64,
    pub skipped_duplicate: u64,
    pub malformed_documents: u64,
    pub malformed_ranges: u64,
    pub definitions: u64,
    pub truncated_sites: u64,
    pub symbols: u64,
    pub edges: u64,
    pub external_uses: u64,
    /// References left to the per-file engines because their position no longer reads as the symbol.
    pub dropped_uses: u64,
    pub timed_out: bool,
    /// Estimated heap bytes of the symbol table and definitions table at their peak.
    pub heap_bytes: u64,
    pub languages: BTreeMap<String, LanguageCoverage>,
}

impl IngestReport {
    /// Stale documents of every reason.
    pub fn stale_total(&self) -> u64 {
        self.stale.values().sum()
    }
}

/// Why an ingest did not run.
#[derive(Debug, Error)]
pub enum IngestError {
    #[error("could not open the index: {0}")]
    Open(#[source] io::Error),
    #[error(transparent)]
    Read(ReadError),
    #[error(transparent)]
    Root(RootError),
}

#[derive(Clone)]
struct DefSite {
    path: Arc<str>,
    start: u32,
    end: u32,
}

/// What the first pass learned.
#[derive(Default)]
struct Collected {
    prefix: String,
    symbols: AHashMap<Box<str>, u32>,
    sites: AHashMap<u32, Vec<DefSite>>,
    fresh: AHashMap<String, Basis>,
    report: IngestReport,
    symbol_bytes: u64,
    site_count: u64,
}

impl Collected {
    fn intern(&mut self, symbol: &str) -> u32 {
        if let Some(id) = self.symbols.get(symbol) {
            return *id;
        }
        let id = u32::try_from(self.symbols.len()).unwrap_or(u32::MAX);
        self.symbols.insert(symbol.into(), id);
        self.symbol_bytes += symbol.len() as u64 + SYMBOL_OVERHEAD_BYTES;
        id
    }

    fn heap_bytes(&self) -> u64 {
        self.symbol_bytes + self.site_count * SITE_BYTES
    }
}

/// How one document was handled in either pass.
enum Handled {
    Fresh {
        path: String,
        source: SourceFile,
        lines: LineIndex,
        basis: Basis,
    },
    Skipped,
}

/// Ingest the index `open` yields, calling `emit` once per fresh document.
pub fn ingest(
    open: &dyn Fn() -> io::Result<Box<dyn Read>>,
    options: &IngestOptions<'_>,
    sources: &dyn SourceProvider,
    emit: &mut dyn FnMut(DocEdges<'_>),
) -> Result<IngestReport, IngestError> {
    let mut collected = collect(open, options, sources)?;
    collected.report.symbols = collected.symbols.len() as u64;
    collected.report.heap_bytes = collected.heap_bytes();
    if collected.report.timed_out {
        return Ok(collected.report);
    }
    emit_edges(open, options, sources, &mut collected, emit)?;
    Ok(collected.report)
}

fn out_of_time(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

fn open_index(open: &dyn Fn() -> io::Result<Box<dyn Read>>) -> Result<Box<dyn Read>, IngestError> {
    open().map_err(IngestError::Open)
}

fn unwrap_read(error: VisitError<IngestError>) -> IngestError {
    match error {
        VisitError::Read(error) => IngestError::Read(error),
        VisitError::Visit(error) => error,
    }
}

/// Resolve and verify one document; `Handled::Skipped` after counting why.
fn handle(
    document: &Document<'_>,
    prefix: &str,
    options: &IngestOptions<'_>,
    sources: &dyn SourceProvider,
    report: &mut IngestReport,
) -> Handled {
    let Some(path) = paths::repo_relative(prefix, document.relative_path) else {
        report.skipped_unsafe_path += 1;
        return Handled::Skipped;
    };
    let Some(language) = sources.language(&path) else {
        report.skipped_unindexed += 1;
        return Handled::Skipped;
    };
    if !options.languages.is_empty() && !options.languages.contains(&language) {
        report.skipped_language += 1;
        return Handled::Skipped;
    }
    let stale = |report: &mut IngestReport, reason: StaleReason| {
        *report.stale.entry(reason.as_str()).or_default() += 1;
        report.languages.entry(language.clone()).or_default().stale += 1;
        report.stale_paths.push(path.clone());
    };
    let Some(source) = sources.read(&path) else {
        stale(report, StaleReason::SourceMissing);
        return Handled::Skipped;
    };
    let Some(lines) = LineIndex::new(&source.bytes) else {
        stale(report, StaleReason::SourceMissing);
        return Handled::Skipped;
    };
    match fresh::check(document, &source.bytes, &lines, source.modified, options.index_modified) {
        Ok(basis) => {
            report.languages.entry(language).or_default().fresh += 1;
            Handled::Fresh {
                path,
                source,
                lines,
                basis,
            }
        }
        Err(reason) => {
            stale(report, reason);
            Handled::Skipped
        }
    }
}

fn collect(
    open: &dyn Fn() -> io::Result<Box<dyn Read>>,
    options: &IngestOptions<'_>,
    sources: &dyn SourceProvider,
) -> Result<Collected, IngestError> {
    let mut state = Collected::default();
    let summary = reader::read_index(open_index(open)?, options.limits, |item| {
        match item {
            Item::Metadata(metadata) => {
                state.prefix =
                    paths::project_prefix(options.root, &metadata.project_root).map_err(IngestError::Root)?;
                state.report.tool_name.clone_from(&metadata.tool_name);
                state.report.tool_version.clone_from(&metadata.tool_version);
            }
            Item::Malformed(_) => {}
            Item::Document(document) => {
                if out_of_time(options.deadline) {
                    state.report.timed_out = true;
                    return Ok(Flow::Stop);
                }
                collect_document(&mut state, document, options, sources);
            }
        }
        Ok(Flow::Continue)
    })
    .map_err(unwrap_read)?;
    state.report.documents = summary.documents;
    state.report.malformed_documents = summary.malformed_documents;
    Ok(state)
}

fn collect_document(
    state: &mut Collected,
    document: &Document<'_>,
    options: &IngestOptions<'_>,
    sources: &dyn SourceProvider,
) {
    state.report.malformed_ranges += u64::from(document.malformed_ranges);
    let prefix = std::mem::take(&mut state.prefix);
    let handled = handle(document, &prefix, options, sources, &mut state.report);
    state.prefix = prefix;
    let Handled::Fresh {
        path,
        source,
        lines,
        basis,
    } = handled
    else {
        return;
    };
    if state.fresh.contains_key(&path) {
        state.report.skipped_duplicate += 1;
        return;
    }
    match basis {
        Basis::Text => state.report.fresh_by_text += 1,
        Basis::Sampled => state.report.fresh_by_sample += 1,
    }
    let shared: Arc<str> = Arc::from(path.as_str());
    for occurrence in document
        .occurrences
        .iter()
        .filter(|occurrence| occurrence.is_definition())
    {
        if occurrence.symbol.is_empty() || symbol::is_local(occurrence.symbol) {
            continue;
        }
        let Some((start, end)) = lines.byte_span(&source.bytes, occurrence.range, document.position_encoding) else {
            continue;
        };
        state.report.definitions += 1;
        let id = state.intern(occurrence.symbol);
        let sites = state.sites.entry(id).or_default();
        if sites.len() >= MAX_SITES_PER_SYMBOL {
            state.report.truncated_sites += 1;
            continue;
        }
        sites.push(DefSite {
            path: Arc::clone(&shared),
            start,
            end,
        });
        state.site_count += 1;
    }
    state.fresh.insert(path, basis);
}

fn role_of(roles: i32) -> EdgeRole {
    if roles & ROLE_IMPORT != 0 {
        EdgeRole::Import
    } else if roles & ROLE_WRITE_ACCESS != 0 {
        EdgeRole::Write
    } else if roles & ROLE_READ_ACCESS != 0 {
        EdgeRole::Read
    } else {
        EdgeRole::Reference
    }
}

fn emit_edges(
    open: &dyn Fn() -> io::Result<Box<dyn Read>>,
    options: &IngestOptions<'_>,
    sources: &dyn SourceProvider,
    state: &mut Collected,
    emit: &mut dyn FnMut(DocEdges<'_>),
) -> Result<(), IngestError> {
    let mut scratch = IngestReport::default();
    let (mut edges_total, mut external, mut dropped) = (0u64, 0u64, 0u64);
    let mut timed_out = false;
    let mut emitted: ahash::AHashSet<String> = ahash::AHashSet::new();
    reader::read_index(open_index(open)?, options.limits, |item| {
        let Item::Document(document) = item else {
            return Ok(Flow::Continue);
        };
        if out_of_time(options.deadline) {
            timed_out = true;
            return Ok(Flow::Stop);
        }
        let Handled::Fresh {
            path,
            source,
            lines,
            basis,
        } = handle(document, &state.prefix, options, sources, &mut scratch)
        else {
            return Ok(Flow::Continue);
        };
        if state.fresh.get(&path) != Some(&basis) || !emitted.insert(path.clone()) {
            return Ok(Flow::Continue);
        }
        let outcome = document_edges(state, document, &path, &source, &lines, basis);
        edges_total += outcome.edges.len() as u64;
        external += outcome.external;
        dropped += outcome.dropped;
        emit(DocEdges {
            path: &path,
            edges: outcome.edges,
        });
        Ok::<_, IngestError>(Flow::Continue)
    })
    .map_err(unwrap_read)?;
    state.report.edges = edges_total;
    state.report.external_uses = external;
    state.report.dropped_uses = dropped;
    state.report.timed_out = timed_out;
    Ok(())
}

struct DocOutcome {
    edges: Vec<ScipEdge>,
    external: u64,
    dropped: u64,
}

fn document_edges(
    state: &Collected,
    document: &Document<'_>,
    path: &str,
    source: &SourceFile,
    lines: &LineIndex,
    basis: Basis,
) -> DocOutcome {
    let locals = local_definitions(document, source, lines);
    let here: Arc<str> = Arc::from(path);
    let mut outcome = DocOutcome {
        edges: Vec::new(),
        external: 0,
        dropped: 0,
    };
    for occurrence in document
        .occurrences
        .iter()
        .filter(|occurrence| !occurrence.is_definition())
    {
        if occurrence.symbol.is_empty() {
            continue;
        }
        let Some((use_start, use_end)) = lines.byte_span(&source.bytes, occurrence.range, document.position_encoding)
        else {
            outcome.dropped += 1;
            continue;
        };
        if basis == Basis::Sampled && !fresh::use_matches(document, &source.bytes, lines, occurrence) {
            outcome.dropped += 1;
            continue;
        }
        let role = role_of(occurrence.roles);
        let mut bind = |def_path: &Arc<str>, def_start: u32, def_end: u32| {
            if **def_path == *path && def_start == use_start {
                return;
            }
            outcome.edges.push(ScipEdge {
                use_start,
                use_end,
                def_path: Arc::clone(def_path),
                def_start,
                def_end,
                role,
            });
        };
        if symbol::is_local(occurrence.symbol) {
            for (start, end) in locals.get(occurrence.symbol).into_iter().flatten() {
                bind(&here, *start, *end);
            }
        } else if let Some(sites) = state.symbols.get(occurrence.symbol).and_then(|id| state.sites.get(id)) {
            for site in sites {
                bind(&site.path, site.start, site.end);
            }
        } else {
            outcome.external += 1;
        }
    }
    outcome
        .edges
        .sort_by(|a, b| (a.use_start, &a.def_path, a.def_start).cmp(&(b.use_start, &b.def_path, b.def_start)));
    outcome
        .edges
        .dedup_by(|a, b| a.use_start == b.use_start && a.def_path == b.def_path && a.def_start == b.def_start);
    outcome
}

fn local_definitions<'d>(
    document: &Document<'d>,
    source: &SourceFile,
    lines: &LineIndex,
) -> AHashMap<&'d str, Vec<(u32, u32)>> {
    let mut locals: AHashMap<&str, Vec<(u32, u32)>> = AHashMap::new();
    for occurrence in document
        .occurrences
        .iter()
        .filter(|occurrence| occurrence.is_definition() && symbol::is_local(occurrence.symbol))
    {
        if let Some(span) = lines.byte_span(&source.bytes, occurrence.range, document.position_encoding) {
            locals.entry(occurrence.symbol).or_default().push(span);
        }
    }
    locals
}

#[cfg(test)]
#[path = "ingest_tests.rs"]
mod tests;
