//! `git hotspots --granularity symbol` (ADR-0060): the functions and methods where change and
//! complexity coincide.
//!
//! The population is every function-like symbol (one carrying `SymbolMetrics`) of an indexed file
//! in scope that the window touched. Six factors are raw numbers: commits whose content changed the
//! symbol's body and the distinct authors among them (a bounded walk of the commits touching the
//! file, compared by the normalized fingerprint `git log --symbol` uses), lines, parameters, the
//! deepest nesting and the cyclomatic count (the outline). A symbol is reported when two or more
//! factors are in that factor's top slice, exactly as files are; each row also carries the
//! percentile rank of every factor. There is no composite score.

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use rayon::prelude::*;

use super::common::require_git_repo;
use super::fingerprint::{HashMode, outline_entry_for_blob, symbol_fingerprint};
use super::hotspots::{SLICE_PERCENT, Shared, WindowEnd, in_scope, threshold, window_ending};
use crate::engine::error::EngineError;
use crate::engine::freshness;
use crate::engine::outline_cache::{OutlineCache, OutlineEntry};
use crate::engine::timing::elapsed_us;
use crate::engine::types::git::{
    HotspotThresholds, HotspotsResponse, SymbolHotspotRow, SymbolPercentiles, SymbolThresholds,
};
use crate::engine::workspace::Workspace;
use crate::extract::{FileMapL1, Symbol, SymbolKind};
use crate::lang::{self, LangId};
use crate::path::RelPath;

/// Commits of a file's window history the symbol walk reads, newest first. Beyond it the churn is a
/// lower bound and the answer says so.
pub(super) const SYMBOL_COMMITS_MAX: usize = 50;
/// `truncated_reason` when a file's symbol walk hit [`SYMBOL_COMMITS_MAX`].
pub(super) const SYMBOL_WALK_CAP: &str = "symbol_history_cap";
/// Signals a symbol must have in their top slice to be reported.
const SYMBOL_SIGNALS_MIN: usize = 2;

/// The factor names, in [`SymbolSignals`] order.
const SYMBOL_SIGNAL_NAMES: [&str; 6] = ["commits", "authors", "lines", "params", "max_nesting", "cyclomatic"];

/// The numbers a symbol row ranks on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SymbolSignals {
    commits: u32,
    authors: u32,
    lines: u32,
    params: u32,
    max_nesting: u32,
    cyclomatic: u32,
}

impl SymbolSignals {
    fn values(&self) -> [Option<u32>; 6] {
        [
            Some(self.commits),
            Some(self.authors),
            Some(self.lines),
            Some(self.params),
            Some(self.max_nesting),
            Some(self.cyclomatic),
        ]
    }
}

/// A symbol identified across revisions: its name and kind, and the n-th definition of those in the
/// file (as `symbol_history` counts occurrences).
type SymbolKey = (String, SymbolKind, usize);

/// How often the window's commits changed each symbol's body.
#[derive(Default)]
struct Churn {
    commits: AHashMap<SymbolKey, u32>,
    authors: AHashMap<SymbolKey, AHashSet<String>>,
}

/// One indexed file whose symbols are ranked.
struct SymbolCandidate {
    path: RelPath,
    language: String,
    l1: Arc<FileMapL1>,
    /// Commits in the window touching the file, newest first, with their authors; already cut to
    /// [`SYMBOL_COMMITS_MAX`].
    history: Vec<(String, String)>,
    /// The file had more commits in the window than the walk read.
    capped: bool,
}

/// A symbol row before percentiles and the top-slice filter.
struct SymbolSeed {
    path: RelPath,
    name: String,
    kind: &'static str,
    line: u32,
    end_line: u32,
    signals: SymbolSignals,
}

/// `git hotspots --granularity symbol`: the function-like symbols of the touched files where two or
/// more of churn, size and branching are in their top slice.
pub(super) fn run_symbol_hotspots(
    ws: &Workspace,
    shared: Shared<'_>,
    end: WindowEnd<'_>,
) -> Result<HotspotsResponse, EngineError> {
    let Shared {
        since,
        span,
        limit,
        scope,
        every_row,
        started,
        mut notes,
    } = shared;
    let repo = require_git_repo(ws)?;
    // Renames are not followed: a file moved in the window keeps its earlier commits under the
    // path it had then, so its symbol churn covers the commits at its current path only.
    let window = window_ending(ws, span, true, false, false, end)?;
    let mut history: AHashMap<RelPath, Vec<(String, String)>> = AHashMap::new();
    for (((_, files), sha), author) in window
        .commit_files
        .iter()
        .zip(&window.commit_shas)
        .zip(&window.commit_authors)
    {
        for path in files {
            history
                .entry(path.clone())
                .or_default()
                .push((sha.clone(), author.clone()));
        }
    }

    let cache = ws.cache.load_full();
    let candidates: Vec<SymbolCandidate> = {
        let store = ws.store_read();
        window
            .per_path
            .keys()
            .filter(|path| in_scope(path, scope))
            .filter_map(|path| {
                let (entry, l1) = freshness::indexed_outline(&store, &cache, path)?;
                let mut commits = history.get(path).cloned().unwrap_or_default();
                let capped = commits.len() > SYMBOL_COMMITS_MAX;
                commits.truncate(SYMBOL_COMMITS_MAX);
                Some(SymbolCandidate {
                    path: path.clone(),
                    language: entry.language,
                    l1,
                    history: commits,
                    capped,
                })
            })
            .collect()
    };

    let outline_cache = &ws.outline_cache;
    let walked: Vec<(Vec<SymbolSeed>, bool)> = candidates
        .into_par_iter()
        .map(|candidate| symbols_of_file(outline_cache, repo, &candidate))
        .collect();
    let mut capped_files = 0usize;
    let mut seeds: Vec<SymbolSeed> = Vec::new();
    for (file_seeds, capped) in walked {
        capped_files += usize::from(capped);
        seeds.extend(file_seeds);
    }
    if capped_files > 0 {
        notes.push(format!(
            "symbol churn reads the newest {SYMBOL_COMMITS_MAX} commits of a file: {capped_files} file(s) \
             changed more often in the window and their earlier commits are not counted"
        ));
    }

    let population = seeds.len() as u32;
    let (thresholds, mut rows) = rank_symbols(seeds);
    let total = rows.len() as u32;
    if !every_row {
        rows.truncate(limit);
    }
    let truncated_reason = if capped_files > 0 {
        Some(SYMBOL_WALK_CAP)
    } else {
        window.truncated_reason
    };
    Ok(HotspotsResponse {
        since: since.to_string(),
        window_start: window.start,
        window_end: window.end,
        commits: window.commits,
        files_considered: population,
        slice_percent: SLICE_PERCENT,
        thresholds: HotspotThresholds::default(),
        total,
        files: Vec::new(),
        symbols: rows,
        symbol_thresholds: Some(thresholds),
        truncated: truncated_reason.is_some(),
        truncated_reason: (truncated_reason).map(str::to_string),
        notes,
        partial: window.partial,
        elapsed_us: elapsed_us(started),
    })
}

/// The symbol rows of one file: its indexed outline's function-like symbols, each with the churn
/// the window's commits give it, and whether the walk was capped.
fn symbols_of_file(
    cache: &OutlineCache,
    repo: &crate::git::Repo,
    candidate: &SymbolCandidate,
) -> (Vec<SymbolSeed>, bool) {
    if candidate.history.is_empty() {
        return (Vec::new(), false);
    }
    let Some(lang) = lang::intern(&candidate.language) else {
        return (Vec::new(), false);
    };
    // Each commit is compared with its own first parent, read even when the walk skipped it.
    let churn = symbol_churn(
        lang,
        &candidate.history,
        |sha| repo.first_parent(sha).ok().flatten(),
        |sha| outline_at(cache, repo, &candidate.path, lang, sha),
    );

    let mut seen: AHashMap<(String, SymbolKind, bool), usize> = AHashMap::new();
    let mut seeds = Vec::new();
    for symbol in candidate.l1.symbols.iter() {
        let Some(metrics) = symbol.scope.metrics else {
            continue;
        };
        let occurrence = occurrence_of(&candidate.l1.symbols, symbol, &mut seen);
        let key = (symbol.name.clone(), symbol.kind, occurrence);
        let commits = churn.commits.get(&key).copied().unwrap_or(0);
        let authors = churn.authors.get(&key).map_or(0, |authors| authors.len() as u32);
        seeds.push(SymbolSeed {
            path: candidate.path.clone(),
            name: symbol.name.clone(),
            kind: crate::engine::types::code::kind_to_str(symbol.kind),
            line: symbol.start_row + 1,
            end_line: if symbol.scope.has_span() {
                symbol.scope.end_row + 1
            } else {
                symbol.start_row + 1
            },
            signals: SymbolSignals {
                commits,
                authors,
                lines: metrics.lines,
                params: metrics.params,
                max_nesting: metrics.max_nesting,
                cyclomatic: metrics.cyclomatic,
            },
        });
    }
    (seeds, candidate.capped)
}

/// The outline of one revision of a file, from the blob read through the bounded outline cache.
fn outline_at(
    cache: &OutlineCache,
    repo: &crate::git::Repo,
    path: &RelPath,
    lang: LangId,
    sha: &str,
) -> Option<Arc<OutlineEntry>> {
    let (bytes, oid) = repo.read_blob_at_rev_with_oid(sha, path).ok()??;
    outline_entry_for_blob(cache, oid, lang, bytes)
}

/// How many of `history` (newest first) changed each symbol's body, and who wrote them. Each
/// commit is compared with its own first parent, read even when the walk skipped that parent, so a
/// commit outside the window does not hand its change to the next one kept. A commit whose file
/// cannot be read counts as absent, and the next one that has it counts as introduced.
fn symbol_churn(
    lang: LangId,
    history: &[(String, String)],
    parent_of: impl Fn(&str) -> Option<String>,
    outline_at: impl Fn(&str) -> Option<Arc<OutlineEntry>>,
) -> Churn {
    let mut outlines: AHashMap<String, Option<Arc<OutlineEntry>>> = AHashMap::new();
    let mut outline_of = |sha: &str| {
        outlines
            .entry(sha.to_string())
            .or_insert_with(|| outline_at(sha))
            .clone()
    };
    let parents: AHashMap<String, Option<String>> =
        history.iter().map(|(sha, _)| (sha.clone(), parent_of(sha))).collect();
    let mut churn = Churn::default();
    for (sha, author) in history.iter().rev() {
        let Some(entry) = outline_of(sha) else {
            continue;
        };
        let current = fingerprints(&entry, lang);
        let previous = parents
            .get(sha)
            .and_then(|parent| parent.as_deref())
            .and_then(&mut outline_of)
            .map_or_else(AHashMap::new, |entry| fingerprints(&entry, lang));
        for (key, print) in &current {
            if previous.get(key) != Some(print) {
                *churn.commits.entry(key.clone()).or_default() += 1;
                churn.authors.entry(key.clone()).or_default().insert(author.clone());
            }
        }
    }
    churn
}

/// The occurrence of `symbol` among the same-named, same-kind definitions of `symbols`, counted
/// separately for nested and item-level ones and flagged like `Picked::occurrence`, so a nested
/// function is followed as the nested definition it is rather than borrowing an item-level one.
fn occurrence_of(symbols: &[Symbol], symbol: &Symbol, seen: &mut AHashMap<(String, SymbolKind, bool), usize>) -> usize {
    let nested = crate::engine::pick::is_nested(symbols, symbol);
    let slot = seen.entry((symbol.name.clone(), symbol.kind, nested)).or_default();
    let occurrence = *slot;
    *slot += 1;
    if nested {
        occurrence | crate::engine::pick::NESTED_OCCURRENCE
    } else {
        occurrence
    }
}

/// The fingerprint of every function-like symbol of one revision, keyed as [`symbol_churn`] keys
/// them.
fn fingerprints(entry: &OutlineEntry, lang: LangId) -> AHashMap<SymbolKey, Vec<u8>> {
    let mut seen: AHashMap<(String, SymbolKind, bool), usize> = AHashMap::new();
    let mut prints = AHashMap::new();
    for symbol in entry.map.symbols.iter().filter(|s| s.scope.metrics.is_some()) {
        let occurrence = occurrence_of(&entry.map.symbols, symbol, &mut seen);
        if let Some(print) = symbol_fingerprint(
            entry,
            &symbol.name,
            Some(symbol.kind),
            occurrence,
            None,
            lang,
            HashMode::Normalized,
        ) {
            prints.insert((symbol.name.clone(), symbol.kind, occurrence), print);
        }
    }
    prints
}

/// The share of the other symbols with a lower value, a whole percentage: a tied maximum reads
/// below 100 and a value every symbol shares is 0.
fn percentile_rank(sorted: &[u32], value: u32) -> u32 {
    let lower = sorted.partition_point(|candidate| *candidate < value);
    let others = sorted.len().saturating_sub(1);
    if others == 0 {
        return 0;
    }
    u32::try_from(lower * 100 / others).unwrap_or(100)
}

/// Cut each factor's top slice over `seeds`, then the symbols with [`SYMBOL_SIGNALS_MIN`] or more
/// factors at or above their cut, sorted by how many coincide, then churn, cyclomatic, lines, path
/// and line.
fn rank_symbols(seeds: Vec<SymbolSeed>) -> (SymbolThresholds, Vec<SymbolHotspotRow>) {
    let mut cuts = [None; 6];
    let mut sorted: [Vec<u32>; 6] = Default::default();
    for (i, (cut, values)) in cuts.iter_mut().zip(sorted.iter_mut()).enumerate() {
        *cut = threshold(seeds.iter().filter_map(|seed| seed.signals.values()[i]), SLICE_PERCENT);
        *values = seeds.iter().filter_map(|seed| seed.signals.values()[i]).collect();
        values.sort_unstable();
    }
    let mut rows: Vec<(SymbolSeed, Vec<&'static str>)> = seeds
        .into_iter()
        .filter_map(|seed| {
            let signals: Vec<&'static str> = seed
                .signals
                .values()
                .iter()
                .zip(cuts)
                .zip(SYMBOL_SIGNAL_NAMES)
                .filter(|((value, cut), _)| matches!((value, cut), (Some(v), Some(c)) if v >= c))
                .map(|(_, name)| name)
                .collect();
            (signals.len() >= SYMBOL_SIGNALS_MIN).then_some((seed, signals))
        })
        .collect();
    rows.sort_by(|(a, a_signals), (b, b_signals)| {
        b_signals
            .len()
            .cmp(&a_signals.len())
            .then(b.signals.commits.cmp(&a.signals.commits))
            .then(b.signals.cyclomatic.cmp(&a.signals.cyclomatic))
            .then(b.signals.lines.cmp(&a.signals.lines))
            .then_with(|| a.path.cmp(&b.path))
            .then(a.line.cmp(&b.line))
    });
    let rows = rows
        .into_iter()
        .map(|(seed, signals)| SymbolHotspotRow {
            path: seed.path,
            name: seed.name,
            kind: (seed.kind).to_string(),
            line: seed.line,
            end_line: seed.end_line,
            signals: (signals).iter().map(|s| s.to_string()).collect(),
            commits: seed.signals.commits,
            authors: seed.signals.authors,
            lines: seed.signals.lines,
            params: seed.signals.params,
            max_nesting: seed.signals.max_nesting,
            cyclomatic: seed.signals.cyclomatic,
            percentiles: SymbolPercentiles {
                commits: percentile_rank(&sorted[0], seed.signals.commits),
                authors: percentile_rank(&sorted[1], seed.signals.authors),
                lines: percentile_rank(&sorted[2], seed.signals.lines),
                params: percentile_rank(&sorted[3], seed.signals.params),
                max_nesting: percentile_rank(&sorted[4], seed.signals.max_nesting),
                cyclomatic: percentile_rank(&sorted[5], seed.signals.cyclomatic),
            },
        })
        .collect();
    let [commits, authors, lines, params, max_nesting, cyclomatic] = cuts;
    (
        SymbolThresholds {
            commits,
            authors,
            lines,
            params,
            max_nesting,
            cyclomatic,
        },
        rows,
    )
}

#[cfg(test)]
#[path = "hotspots_symbol_tests.rs"]
mod tests;
