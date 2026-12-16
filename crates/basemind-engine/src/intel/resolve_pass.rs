//! Post-scan resolution pass: caching + secondary-index staging for per-file resolution facts,
//! plus the cross-file JS/TS join. Lifted out of `src/scanner.rs` (which owns the primary scan) so
//! that module stays under the line cap and the pass sits beside the rest of the `intel` tier.
//!
//! Two entry points share the same per-file compute/stage helpers:
//!
//! - [`resolve_pass`] — **wholesale**, run after a full `scan`. Every indexed file's intra facts
//!   are (re)staged and every importer is (re)stitched. A full scan already touches every file, so
//!   there is nothing to scope down.
//! - [`resolve_pass_incremental`] — **scoped**, run after `scan_paths` (the watcher path). Only the
//!   changed files' intra facts are restaged, and only the importers whose cross-file resolution
//!   could actually change — the changed files themselves plus every file that *imports* a changed
//!   file — are re-stitched. Every other file's `refs_by_def` / `refs_by_path` entries are left
//!   untouched. This turns a 1-file watcher event from O(entire repo) Fjall churn into O(changed +
//!   their importers).
//!
//! ## Reverse-import invariant (the correctness crux of the incremental path)
//!
//! A file's cross-file edges depend on OTHER files: if a dependency's export moves, the unchanged
//! importer must be re-stitched to the new export site. The wholesale pass gets this for free by
//! re-stitching everything. The incremental pass must find the affected importers without reading
//! the corpus, so the stitch persists, per importer, every path the resolver consulted
//! (`importers_by_probe`: hit targets, re-export hop files, failed candidates, `tsconfig.json` /
//! `package.json`). The affected set is then the changed, added and deleted paths themselves plus a
//! prefix scan of that reverse map per path — exact (a re-export chain or a shadowing file is a
//! probe like any other) and O(affected). Affected importers (changed OR unchanged) get their
//! per-file slate cleared via `upsert_resolved_file` *before* the stitch, so the re-stitch
//! replaces — never accumulates — their cross-file edges and probe rows.
//!
//! An index whose probe rows may be incomplete (created before the keyspaces existed, or a
//! wholesale pass that never finished) lacks the `import_probe_ver` stamp; the incremental pass then
//! runs the wholesale one once.
//!
//! ## Which pass a scan runs
//!
//! A working-tree `scan` does not always pay for the wholesale pass. [`crate::intel::resolve_state`]
//! compares the scan's own change set (the file map before and after the drive), the resolver state
//! the last completed pass recorded (resolver version, `precise_resolution`, and every non-indexed
//! path the resolvers read, with what they saw there: [`crate::intel::resolver_io`]) and the
//! import-probe stamp, and picks one of three modes: *skipped* (nothing
//! changed under the recorded state: no pass runs), *incremental* (this module's scoped pass over the
//! scan's changed and removed files) or *wholesale*, whenever equivalence is not provable. The mode
//! and, for a wholesale pass, the reason are logged as one `debug` event. Every file a pass reads
//! outside the index goes through `resolver_io`, which is how a changed `tsconfig` `extends` target,
//! an ignored manifest or a new file in a probed place is noticed whatever it is called.
//!
//! ## Why the pass is chunked
//!
//! [`FileResolvedRefs::intra`] carries one edge per resolved identifier use, which makes it by far
//! the largest per-file structure this pass touches — and materialising every file's at once was a
//! whole-corpus peak on top of the primary scan's. It is needed for exactly two things, and both
//! are **per-file**: `upsert_resolved_file` staging, and the [`import_bound_edges`] filter that
//! projects out the handful of import-bound edges the cross-file stitch consumes. So the pass runs
//! through [`crate::chunk_drive`]: compute a chunk in parallel, stage it, project it into
//! `xfile::FileFacts` — a type with no field capable of holding `intra` — and drop the chunk's
//! `FileResolvedRefs` before the next chunk is computed. What survives a chunk is the join's
//! import/export facts, never the corpus's resolved edges, and that is enforced by the types
//! rather than by an assertion.

use std::path::Path;

use rayon::prelude::*;

use crate::chunk_drive::{ChunkCut, drive_chunks_staged};
use crate::config::{CodeIntelConfig, MaxFootprint};
use crate::index::IndexDb;
use crate::index::view::IndexView;
use crate::intel::model::FileResolvedRefs;
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::intel::module_resolver;
use crate::intel::resolve_cache::{CacheKey, Outcome, Tally, resolve_cached};
use crate::intel::resolve_schedule;
use crate::intel::stage_budget::BudgetedWriter;
use crate::intel::stage_memory;
use crate::lang;
use crate::path::RelPath;
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
use crate::scanner_lanes::LANE_RESOLVE_CATALOGUE;
use crate::scanner_lanes::{LANE_RESOLVE_CHUNK, LANE_RESOLVE_WRITE, contain_panic};
use crate::spans;
use crate::store::Store;

/// Files staged into one Fjall write batch before committing. Mirrors the primary scan's
/// `INDEX_COMMIT_BATCH`: each commit takes Fjall's single write lock, so batching caps the
/// commit count (and thus lock contention) while keeping staged work bounded in memory. Kept
/// local to this module rather than shared with `scanner.rs` — it is an independent tuning knob
/// for the resolve pass. It is a *count* bound only; the byte bound that makes it a memory bound
/// lives in [`BudgetedWriter`].
const INDEX_COMMIT_BATCH: usize = 256;

/// Files whose [`FileResolvedRefs`] may be live at once. Sized above any plausible thread count
/// (the per-worker minimum below keeps the pool busy on top of it) and far below any repo's file
/// count. Two chunks are live at once (the one staging and the one computing), and since the
/// `locals` queries bind every Rust, C, C++, Kotlin, Dart and Elixir file, a chunk's edges, its
/// staged rows and the workers' arenas all grow with it: 256 files keep the resolve peak flat
/// across a corpus where 1024 made it track the chunk.
const RESOLVE_CHUNK_FILES: usize = 256;

/// Source bytes one chunk may cover, whatever the file count says. Resolved edges scale with the
/// number of identifiers in a file, so source size is the pre-compute proxy for how much a chunk
/// will materialise: a handful of machine-generated files can out-weigh a thousand hand-written
/// ones, and a pure file count would wave them through.
const RESOLVE_CHUNK_SOURCE_BYTES: u64 = 4 * 1024 * 1024;

/// A chunk keeps at least this many files per pool worker however heavy they are, so every worker
/// has several files left until the chunk's last one and the straggler tail the chunk barrier
/// leaves idle stays short.
const RESOLVE_MIN_FILES_PER_WORKER: usize = 4;

/// The bound on one compute chunk for a pool of `workers` threads. A named function so a test can
/// pin the constants against the cut they are supposed to produce.
fn resolve_chunk_cut(workers: usize) -> ChunkCut {
    ChunkCut::new(RESOLVE_CHUNK_FILES, RESOLVE_CHUNK_SOURCE_BYTES)
        .with_min_items(RESOLVE_MIN_FILES_PER_WORKER * workers.max(1))
}

/// A minimal per-file snapshot taken from the primary index so the compute phase holds no borrow
/// of `store.index`.
struct FileSnapshot {
    rel: String,
    hash_hex: String,
    language: String,
    /// Source size — the chunk driver's weight, and nothing else.
    size_bytes: u64,
}

/// Wholesale resolve pass: (re)stage every indexed file's intra facts and (re)stitch every
/// importer. Best-effort — a resolver failure is logged and skipped. No-op in a read-only (no
/// writable index) session.
///
/// Returns whether every index commit succeeded: only then may the caller record the pass as
/// complete. A fatal commit failure (disk full, poisoned handle) also latches on `index_db`, which
/// the scan polls to abort.
#[cfg_attr(
    not(any(feature = "code-intel-js", feature = "code-intel-stack")),
    allow(unused_variables, reason = "only the module stitch reads the Ruby load paths")
)]
pub(crate) fn resolve_pass(
    root: &Path,
    store: &Store,
    precise: bool,
    footprint: MaxFootprint,
    intel: &CodeIntelConfig,
    events: &crate::events::Sink,
) -> bool {
    let Some(index_db) = store.index_db.as_ref() else {
        return true;
    };
    let files: Vec<FileSnapshot> = store
        .index
        .files
        .iter()
        .map(|(rel, entry)| FileSnapshot {
            rel: rel.to_str_lossy().into_owned(),
            hash_hex: entry.hash_hex.clone(),
            language: entry.language.clone(),
            size_bytes: entry.size_bytes,
        })
        .collect();

    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    let committed = {
        // The probe rows are rewritten importer by importer; until the stitch commits they describe a
        // mixture of old and new state, so the stamp that vouches for them is withdrawn first.
        if let Err(error) = index_db.set_import_probes_complete(false) {
            tracing::warn!(%error, "resolve pass: could not withdraw the import-probe stamp");
        }
        let mut cross_file: ahash::AHashMap<String, crate::intel::xfile::FileFacts> = ahash::AHashMap::new();
        let mut modules: Vec<String> = Vec::new();
        let staged = resolve_in_chunks(root, store, index_db, &files, precise, footprint, events, |facts| {
            module_resolver::harvest_module_importers(&facts, &mut modules);
            harvest_cross_file_facts(facts, &mut cross_file);
        });
        stage_memory::record(
            "chunks_done",
            Some(crate::intel::xfile::resident_heap_bytes(&cross_file)),
        );
        // The chunk phase's freed arenas and the per-file snapshots are dead weight under the
        // stitch's catalogue, which holds every importer's facts at once: hand the pages back first.
        drop(files);
        crate::allocator::release_unused_memory();
        stage_memory::record("chunks_released", None);
        let stitched = stitch_in_span(root, store, index_db, cross_file, &modules, intel);
        #[cfg(feature = "code-intel-stack")]
        crate::intel::stackgraph::release_worker_scratch();
        crate::allocator::release_unused_memory();
        stage_memory::record("pass_done", None);
        if staged
            && stitched
            && let Err(error) = index_db.set_import_probes_complete(true)
        {
            tracing::warn!(%error, "resolve pass: could not stamp the import-probe index complete");
        }
        staged && stitched
    };
    #[cfg(not(any(feature = "code-intel-js", feature = "code-intel-stack")))]
    let committed = resolve_in_chunks(root, store, index_db, &files, precise, footprint, events, drop);
    committed
}

/// The external-index stage of a scan's resolve phase (issues #811, #819, #820): after the per-file
/// engines' edges are in, the configured indexes' edges replace them at the uses the indexes cover.
/// Does nothing, and reads nothing, unless `[code_intel.external_indexes]` is enabled and the build has
/// `code-intel-scip`.
///
/// `edges_in_place` says the edges the last ingest staged are still in the index, because no file was
/// resolved since: an index that has not changed since then is left alone. Otherwise every index is
/// read again.
///
/// Files whose index edges were withdrawn (they changed after the index was built) are resolved again
/// by the scoped pass, which restores the engines' edges for them and for their importers, and the
/// stage runs once more to give back the index's edges that pass cleared in them. Returns whether
/// every commit succeeded.
#[cfg(feature = "code-intel-scip")]
pub(crate) fn apply_external_indexes(
    root: &Path,
    store: &Store,
    precise: bool,
    footprint: MaxFootprint,
    intel: &CodeIntelConfig,
    events: &crate::events::Sink,
    edges_in_place: bool,
) -> bool {
    let config = &intel.external_indexes;
    let Some(index_db) = store.index_db.as_ref().filter(|_| config.enabled) else {
        return true;
    };
    let repo = crate::git::Repo::discover(root).ok();
    let commits_behind = |sha: &str| repo.as_ref().and_then(|repo| repo.commits_since(sha));
    let run = |reuse_unchanged: bool| {
        crate::intel::scip::stage::run_stage(&crate::intel::scip::stage::StageInputs {
            root,
            store,
            index_db,
            config,
            commits_behind: &commits_behind,
            reuse_unchanged,
        })
    };
    let first = run(edges_in_place);
    if first.reresolve.is_empty() {
        return first.committed;
    }
    let delta = PathDelta {
        changed: &first.reresolve,
        removed: &[],
        other: &[],
    };
    let resolved = resolve_pass_incremental(root, store, &delta, precise, footprint, intel, events);
    first.committed && resolved && run(false).committed
}

/// Without the `code-intel-scip` feature no external index is read.
#[cfg(not(feature = "code-intel-scip"))]
pub(crate) fn apply_external_indexes(
    _root: &Path,
    _store: &Store,
    _precise: bool,
    _footprint: MaxFootprint,
    _intel: &CodeIntelConfig,
    _events: &crate::events::Sink,
    _edges_in_place: bool,
) -> bool {
    true
}

/// What a watcher event touched. `changed` are the re-indexed files, `removed` the files that left
/// the index, `other` paths that are not indexed (a `tsconfig.json`, a `package.json`) but that a
/// resolver may have read or probed for. All are repo-relative.
#[cfg_attr(not(any(feature = "code-intel-js", feature = "code-intel-stack")), allow(dead_code))]
pub struct PathDelta<'a> {
    pub changed: &'a [String],
    pub removed: &'a [String],
    pub other: &'a [String],
}

/// The paths of `candidates` that some importer's resolution consulted — the only non-indexed
/// paths whose change can matter. A cheap point lookup per path.
pub(crate) fn probed_only(view: &dyn IndexView, candidates: Vec<String>) -> Vec<String> {
    candidates.into_iter().filter(|rel| view.is_probed(rel)).collect()
}

/// Incremental resolve pass: only `delta.changed` files' intra facts are restaged, and only the
/// affected importer set is re-stitched (see the module docs). Used by the watcher and, when
/// `intel::resolve_state` proves it equivalent, by a working-tree scan.
///
/// Returns whether every index commit succeeded. A caller that records the pass as complete must
/// check it.
#[cfg_attr(
    not(any(feature = "code-intel-js", feature = "code-intel-stack")),
    allow(unused_variables, reason = "only the module stitch reads the Ruby load paths")
)]
pub(crate) fn resolve_pass_incremental(
    root: &Path,
    store: &Store,
    delta: &PathDelta<'_>,
    precise: bool,
    footprint: MaxFootprint,
    intel: &CodeIntelConfig,
    events: &crate::events::Sink,
) -> bool {
    let Some(index_db) = store.index_db.as_ref() else {
        return true;
    };
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    if !index_db.view().import_probes_complete() {
        tracing::info!("resolve pass: import-probe index not built yet — running the wholesale pass once");
        return resolve_pass(root, store, precise, footprint, intel, events);
    }

    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    return resolve_with_probe_view(root, store, delta, precise, footprint, intel, events, &index_db.view()).0;
    #[cfg(not(any(feature = "code-intel-js", feature = "code-intel-stack")))]
    resolve_in_chunks(
        root,
        store,
        index_db,
        &snapshot_of(store, delta.changed.iter()),
        precise,
        footprint,
        events,
        drop,
    )
}

#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
#[allow(
    clippy::too_many_arguments,
    reason = "the probe view and the resolver settings the stitch reads"
)]
pub(crate) fn resolve_with_probe_view(
    root: &Path,
    store: &Store,
    delta: &PathDelta<'_>,
    precise: bool,
    footprint: MaxFootprint,
    intel: &CodeIntelConfig,
    events: &crate::events::Sink,
    probe_view: &dyn crate::index::view::IndexView,
) -> (bool, Vec<String>) {
    let Some(index_db) = store.index_db.as_ref() else {
        return (false, Vec::new());
    };
    let mut importers: ahash::AHashMap<String, crate::intel::xfile::FileFacts> = ahash::AHashMap::new();
    let mut modules: Vec<String> = Vec::new();
    let changed = snapshot_of(store, delta.changed.iter());
    let affected = xfile_incremental::affected_importers(probe_view, store, delta);
    let affected_snapshot = snapshot_of(store, affected.iter());
    let changed_complete = resolve_in_chunks(root, store, index_db, &changed, precise, footprint, events, |facts| {
        module_resolver::harvest_module_importers(&facts, &mut modules);
        harvest_cross_file_facts(facts, &mut importers);
    });
    let affected_complete = resolve_in_chunks(
        root,
        store,
        index_db,
        &affected_snapshot,
        precise,
        footprint,
        events,
        |facts| {
            module_resolver::harvest_module_importers(&facts, &mut modules);
            harvest_cross_file_facts(facts, &mut importers);
        },
    );
    let complete =
        changed_complete && affected_complete && stitch_in_span(root, store, index_db, importers, &modules, intel);
    (complete, affected)
}

/// The cross-file join over `importers` and the module-edge stitch over `modules`, under the
/// `resolve_catalogue` span: the join loads re-export hops' facts from the catalogue as it goes.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
fn stitch_in_span(
    root: &Path,
    store: &Store,
    index_db: &IndexDb,
    importers: ahash::AHashMap<String, crate::intel::xfile::FileFacts>,
    modules: &[String],
    intel: &CodeIntelConfig,
) -> bool {
    let _catalogue = spans::scan_lane(LANE_RESOLVE_CATALOGUE).entered();
    let resident = crate::intel::xfile::resident_heap_bytes(&importers);
    let cross_file = crate::intel::xfile::stitch_cross_file_edges(root, store, index_db, &importers);
    stage_memory::record("xfile_stitch_done", Some(resident));
    // The module-edge stitch needs only `modules`; the importers' facts (every import use site of
    // the repo) are freed before it runs instead of at the end of the pass.
    drop(importers);
    // The join's catalogue, probe memos and per-worker resolvers died with it; hand their pages back
    // before the module stitch builds its own caches on top of them.
    crate::allocator::release_unused_memory();
    stage_memory::record("xfile_released", None);
    let module_edges = module_resolver::stitch_module_edges(root, store, index_db, modules, intel);
    stage_memory::record("module_stitch_done", None);
    cross_file & module_edges
}

/// Snapshots of the indexed files among `rels`.
fn snapshot_of<'a>(store: &Store, rels: impl Iterator<Item = &'a String>) -> Vec<FileSnapshot> {
    rels.filter_map(|rel| {
        let entry = store.lookup(rel.as_str())?;
        Some(FileSnapshot {
            rel: rel.clone(),
            hash_hex: entry.hash_hex.clone(),
            language: entry.language.clone(),
            size_bytes: entry.size_bytes,
        })
    })
    .collect()
}

/// Compute → stage → project, one bounded chunk at a time.
///
/// This is the pass's whole memory story: [`drive_chunks_staged`] owns each chunk's `FileResolvedRefs`,
/// hands them to the serial staging step, offers them to `harvest` for projection, and drops them
/// before the chunk after next is computed. Staging runs on its own thread while the next chunk
/// computes, so the worker pool does not idle through Fjall commits; `harvest` stays on the
/// calling thread because it is not `Send`. `harvest` receives the results by value precisely so
/// it cannot keep them — anything it wants to retain has to be copied into a structure of its own choosing, and
/// the one caller that retains anything chooses a type with no `intra` field.
#[allow(clippy::too_many_arguments)]
fn resolve_in_chunks(
    root: &Path,
    store: &Store,
    index_db: &IndexDb,
    files: &[FileSnapshot],
    precise: bool,
    footprint: MaxFootprint,
    events: &crate::events::Sink,
    harvest: impl FnMut(Vec<(String, FileResolvedRefs)>),
) -> bool {
    // The admission point the primary scan's drive loop has and this pass lacked: before each chunk
    // is computed, park (bounded) while the process is over its footprint ceiling, so the previous
    // chunk's arenas and the allocator's freed pages can settle. Advisory by design -- the gate
    // admits after its max wait to guarantee progress -- so the hard bound on one file's memory
    // remains the per-file budgets in `intel::stackgraph`.
    let gate = crate::memory_probe::scan_gate(footprint).with_events(events.clone());
    let tally = Tally::default();
    let workers = rayon::current_num_threads();
    let flush_bound = crate::intel::resolve_flush::FlushBound::from_env();
    let all_committed = drive_chunks_staged(
        files,
        || {
            // A fatal commit failure (disk full, poisoned handle) dooms every later chunk's commit;
            // stop computing facts that can only be thrown away.
            if index_db.fatal_fault().is_some() {
                return None;
            }
            gate.admit();
            release_worker_heaps();
            Some(resolve_chunk_cut(workers))
        },
        |snapshot| snapshot.size_bytes,
        |chunk| {
            let _chunk = spans::scan_lane(LANE_RESOLVE_CHUNK).entered();
            compute_facts(
                root,
                store,
                chunk,
                precise,
                &tally,
                &crate::intel::file_resolver::BUILT_IN,
            )
        },
        || true,
        |all_committed: &mut bool, facts: &[(String, FileResolvedRefs)]| {
            let _write = spans::scan_lane(LANE_RESOLVE_WRITE).entered();
            *all_committed &= stage_facts(index_db, facts);
            crate::intel::resolve_flush::after_chunk(index_db, flush_bound);
        },
        harvest,
        |all_committed| all_committed,
    );
    stage_memory::record("chunks_driven", None);
    #[cfg(feature = "code-intel-stack")]
    crate::intel::stackgraph::release_worker_scratch();
    let (hits, misses) = tally.counts();
    tracing::debug!(files = files.len(), hits, misses, "resolve pass: per-file cache");
    all_committed && index_db.fatal_fault().is_none()
}

/// Hand the pages every pool worker's heap holds free back to the OS. A worker's freed stack-graph
/// arenas stay in its own mimalloc heap until that thread collects, and a chunk's compute leaves
/// them there; collecting between chunks keeps the process from carrying every worker's high-water
/// mark through the rest of the pass.
fn release_worker_heaps() {
    rayon::broadcast(|_| crate::allocator::release_unused_memory());
}

/// One chunk file that has a resolvable language, ready to be scheduled.
struct Prepared<'a> {
    index: usize,
    snapshot: &'a FileSnapshot,
    lang: crate::lang::LangId,
    abs: std::path::PathBuf,
}

impl Prepared<'_> {
    fn key(&self, precise: bool) -> CacheKey<'_> {
        let ext = self.abs.extension().and_then(|ext| ext.to_str());
        CacheKey::new(&self.snapshot.hash_hex, self.lang, precise, ext)
    }
}

/// Parallel-compute the resolution facts for `files` through the per-file cache
/// ([`crate::intel::resolve_cache`]). Returns the `(rel, facts)` pairs to stage, in `files` order;
/// files whose language can't be interned or whose bytes can't be read are dropped (mirrors the
/// original serial pass's `continue`). Blob WRITES for cache-miss recomputes happen inside this
/// parallel phase — the store is content-addressed, so distinct files write distinct paths and
/// `write_bytes_atomic` makes duplicate-content writes idempotent. Only the small
/// [`FileResolvedRefs`] is retained per file; source bytes are dropped immediately, and an
/// unchanged file's source is never read.
///
/// Files that share a cache key resolve once and the twins clone the result, and the distinct
/// resolutions are scheduled heaviest-first ([`crate::intel::resolve_schedule`]); neither changes
/// what any file resolves to or the order of the returned pairs.
fn compute_facts(
    root: &Path,
    store: &Store,
    files: &[FileSnapshot],
    precise: bool,
    tally: &Tally,
    resolver: &dyn crate::intel::file_resolver::FileResolver,
) -> Vec<(String, FileResolvedRefs)> {
    let prepared: Vec<Prepared<'_>> = files
        .iter()
        .enumerate()
        .filter_map(|(index, snapshot)| {
            Some(Prepared {
                index,
                snapshot,
                lang: lang::intern(&snapshot.language)?,
                abs: root.join(&snapshot.rel),
            })
        })
        .collect();
    let groups = resolve_schedule::plan(prepared.iter().enumerate().map(|(slot, file)| {
        let key = file.key(precise);
        resolve_schedule::Item {
            index: slot,
            key: (key.hash_hex, key.lang, key.dialect),
            weight: file.snapshot.size_bytes,
        }
    }));

    let parent = tracing::Span::current();
    let leaders: Vec<Option<FileResolvedRefs>> = groups
        .par_iter()
        .with_max_len(1)
        .map_init(
            || parent.clone().entered(),
            |_in_scan, group| resolve_one(store, &prepared[group[0]], precise, tally, resolver),
        )
        .collect();

    let mut resolved: Vec<Option<FileResolvedRefs>> = vec![None; files.len()];
    for (group, leader) in groups.iter().zip(leaders) {
        for &slot in &group[1..] {
            let twin = &prepared[slot];
            resolved[twin.index] = match &leader {
                Some(refs) => {
                    tally.record(Outcome::Hit);
                    Some(refs.clone())
                }
                // The leader's bytes were unreadable or its resolver panicked; a twin sits at its
                // own path and may fare differently, so it gets its own attempt.
                None => resolve_one(store, twin, precise, tally, resolver),
            };
        }
        resolved[prepared[group[0]].index] = leader;
    }
    files
        .iter()
        .zip(resolved)
        .filter_map(|(snapshot, refs)| Some((snapshot.rel.clone(), refs?)))
        .collect()
}

/// One file's facts through the cache, running the engines only on a miss.
fn resolve_one(
    store: &Store,
    file: &Prepared<'_>,
    precise: bool,
    tally: &Tally,
    resolver: &dyn crate::intel::file_resolver::FileResolver,
) -> Option<FileResolvedRefs> {
    let key = file.key(precise);
    let (refs, outcome) = resolve_cached(store, &key, || {
        resolve_source(
            &file.abs,
            file.snapshot.rel.as_str(),
            file.lang,
            precise,
            None,
            resolver,
        )
    });
    tally.record(outcome);
    refs
}

/// Read `abs` and run the resolvers over it: the engine boundary every cache miss goes through, in
/// this pass and in the scan's resolve warm-up ([`crate::intel::resolve_stream`]).
///
/// `None` when the file cannot be read, when a resolver panics (logged; the file's navigation stays
/// name-only), or when `expected_hash` is given and the bytes no longer hash to it: facts computed
/// from other bytes must never be stored under that hash.
pub(crate) fn resolve_source(
    abs: &Path,
    rel: &str,
    lang: lang::LangId,
    precise: bool,
    expected_hash: Option<&str>,
    resolver: &dyn crate::intel::file_resolver::FileResolver,
) -> Option<FileResolvedRefs> {
    let bytes = std::fs::read(abs).ok()?;
    if expected_hash.is_some_and(|expected| crate::hashing::hex(&crate::hashing::hash_bytes(&bytes)) != expected) {
        return None;
    }
    match contain_panic(|| {
        resolver.resolve(crate::intel::file_resolver::ResolveRequest {
            path: abs,
            language: lang,
            source: &bytes,
            precise,
        })
    }) {
        Ok(mut computed) => {
            // The cache key requires the facts to carry the requested language; a resolver that
            // reports its own would miss on every lookup.
            computed.language = lang.to_string();
            Some(computed)
        }
        Err(reason) => {
            tracing::warn!(
                path = rel,
                lang,
                reason,
                "resolve pass: resolver panicked on this file — skipping it; its navigation stays name-only"
            );
            None
        }
    }
}

/// Drain one chunk's computed facts into the `IndexWriter` SERIALLY, committing on
/// `INDEX_COMMIT_BATCH` files or the byte bounds [`BudgetedWriter`] enforces. Fjall staging is the
/// shared bottleneck, so it stays single-threaded (the parallel win is the compute phase above). A
/// file with empty facts still gets `remove_resolved_file` so a prior scan's edges are cleared.
///
/// Returns false when any commit failed, so the pass can refuse to be recorded as complete.
fn stage_facts(index_db: &IndexDb, facts: &[(String, FileResolvedRefs)]) -> bool {
    let mut batch = BudgetedWriter::new(index_db, INDEX_COMMIT_BATCH, "resolve pass");
    for (rel_str, refs) in facts {
        let rel = RelPath::from(rel_str.as_str());
        let staged_res = if refs.is_empty() {
            batch.writer().remove_resolved_file(&rel)
        } else {
            batch.writer().upsert_resolved_file(&rel, refs)
        };
        if let Err(error) = staged_res {
            tracing::warn!(path = %rel, %error, "resolve pass: failed to stage resolved edges — skipping file");
        }
        batch.item_staged();
    }
    batch.finish()
}

/// This file's intra edges whose definition is one of its own import bindings — the in-file use
/// sites of an imported name. Pre-filtered here (not in the stitch) so `FileFacts` carries only the
/// import-relevant slice of what can be a large `intra` vector.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
fn import_bound_edges(refs: &FileResolvedRefs) -> Vec<crate::intel::model::ResolvedEdge> {
    if refs.imports.is_empty() || refs.intra.is_empty() {
        return Vec::new();
    }
    let import_starts: ahash::AHashSet<u32> = refs.imports.iter().map(|i| i.local_start).collect();
    refs.intra
        .iter()
        .filter(|e| import_starts.contains(&e.def_start))
        .cloned()
        .collect()
}

/// Project one chunk's facts into the map the cross-file stitch consumes, then let the chunk's
/// [`FileResolvedRefs`] die. Only files that import or export something are kept (the join ignores
/// the rest). The stitch itself picks a per-language resolver, so this harvest is
/// language-agnostic.
///
/// This is the projection the whole chunking rests on: `FileFacts` has no `intra` field, so what
/// accumulates across chunks *cannot* be the O(corpus) edge set — only the import/export lists and
/// the import-bound slice of `intra`, which is the part the join actually needs.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
fn harvest_cross_file_facts(
    facts: Vec<(String, FileResolvedRefs)>,
    out: &mut ahash::AHashMap<String, crate::intel::xfile::FileFacts>,
) {
    for (rel, refs) in facts {
        if refs.imports.is_empty() && refs.exports.is_empty() && refs.reexports.is_empty() {
            continue;
        }
        let import_uses = import_bound_edges(&refs);
        let mut file_facts = crate::intel::xfile::FileFacts {
            imports: refs.imports,
            exports: refs.exports,
            reexports: refs.reexports,
            import_uses,
        };
        file_facts.shrink_to_fit();
        out.insert(rel, file_facts);
    }
}

/// Affected-set computation for the incremental re-stitch (feature `code-intel-js` or
/// `code-intel-stack`). Resolution itself goes through the shared per-language
/// [`crate::intel::resolver::SpecifierResolver`] inside the stitch, or the file-level
/// [`crate::intel::module_resolver::ModuleResolver`], so it covers every resolver-capable language
/// (JS/TS, Python, Java, Rust, Go).
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
mod xfile_incremental {
    use ahash::AHashSet;

    use super::PathDelta;
    use crate::index::view::IndexView;
    use crate::intel::module_resolver::ModuleResolver;
    use crate::intel::resolver::SpecifierResolver;
    use crate::store::Store;

    /// Indexed, resolver-capable importers that are NOT in `delta.changed` (those are re-stitched
    /// anyway) but consulted a touched path: a changed, added or deleted file, or a non-indexed
    /// config file. One prefix scan of `importers_by_probe` per touched path, plus one of the root
    /// directory `""` when a touched path can change a root listing
    /// ([`ModuleResolver::lists_in_root`]).
    pub(super) fn affected_importers(view: &dyn IndexView, store: &Store, delta: &PathDelta<'_>) -> Vec<String> {
        let changed: AHashSet<&str> = delta.changed.iter().map(String::as_str).collect();
        let mut affected: AHashSet<String> = AHashSet::new();
        let touched = || delta.changed.iter().chain(delta.removed).chain(delta.other);
        let root = touched().any(|rel| ModuleResolver::lists_in_root(rel)).then_some("");
        for probed in touched().map(String::as_str).chain(root) {
            for importer in view.importers_probing(probed) {
                let Some(key) = importer.as_str() else {
                    continue;
                };
                if !changed.contains(key)
                    && store.lookup(key).is_some_and(|entry| {
                        SpecifierResolver::supports(&entry.language) || ModuleResolver::supports(&entry.language)
                    })
                {
                    affected.insert(key.to_string());
                }
            }
        }
        affected.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk_drive::drive_chunks;

    /// The between-chunk release visits every worker of the pool and returns.
    #[test]
    fn releasing_worker_heaps_runs_on_every_worker_of_the_pool() {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(3).build().expect("a pool");
        let visited = std::sync::atomic::AtomicUsize::new(0);

        pool.install(|| {
            release_worker_heaps();
            rayon::broadcast(|_| visited.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        });

        assert_eq!(visited.load(std::sync::atomic::Ordering::Relaxed), 3);
    }

    fn snapshot(rel: &str, size_bytes: u64) -> FileSnapshot {
        FileSnapshot {
            rel: rel.to_string(),
            hash_hex: "0".repeat(64),
            language: "typescript".to_string(),
            size_bytes,
        }
    }

    /// The pass's own constants — not just the driver — must cut on bytes. A handful of
    /// machine-generated files carries more resolved edges than a thousand hand-written ones, so a
    /// cut that only counted files would materialise all of them at once.
    #[test]
    fn the_pass_cut_is_byte_aware_and_not_only_count_aware() {
        let heavy: Vec<FileSnapshot> = (0..8)
            .map(|i| snapshot(&format!("src/generated_{i}.ts"), 8 * 1024 * 1024))
            .collect();

        let mut chunk_sizes = Vec::new();
        drive_chunks(
            &heavy,
            resolve_chunk_cut(1),
            |s| s.size_bytes,
            |chunk| {
                chunk_sizes.push(chunk.len());
                Vec::<()>::new()
            },
            |_| {},
        );

        assert!(
            chunk_sizes.len() > 1,
            "eight 8 MiB files must not ride in one chunk under a {RESOLVE_CHUNK_SOURCE_BYTES}-byte budget"
        );
        assert!(
            heavy.len() < RESOLVE_CHUNK_FILES,
            "the file-count bound must not be what cut these chunks"
        );
        assert_eq!(chunk_sizes.iter().sum::<usize>(), heavy.len());
    }

    /// Every wave of the pool has several files per worker: a chunk of heavy files is not cut short
    /// of `RESOLVE_MIN_FILES_PER_WORKER` files per worker by the byte budget, so the chunk barrier's
    /// straggler tail does not leave most of the pool idle.
    #[test]
    fn a_chunk_keeps_several_files_per_worker_whatever_they_weigh() {
        const WORKERS: usize = 18;
        let heavy: Vec<FileSnapshot> = (0..400)
            .map(|i| snapshot(&format!("src/generated_{i}.ts"), 8 * 1024 * 1024))
            .collect();

        let mut chunk_sizes = Vec::new();
        drive_chunks(
            &heavy,
            resolve_chunk_cut(WORKERS),
            |s| s.size_bytes,
            |chunk| {
                chunk_sizes.push(chunk.len());
                Vec::<()>::new()
            },
            |_| {},
        );

        let minimum = RESOLVE_MIN_FILES_PER_WORKER * WORKERS;
        assert_eq!(chunk_sizes.iter().sum::<usize>(), heavy.len());
        let (last, full) = chunk_sizes.split_last().expect("chunks");
        assert!(full.iter().all(|len| *len == minimum), "full chunks: {full:?}");
        assert!(*last <= minimum, "last chunk: {last}");
    }

    /// The chunk bounds are what keeps the pass's retained facts flat: a corpus of ordinary files
    /// is cut into many small chunks, and no chunk takes more than the pinned files or source bytes.
    #[test]
    fn a_large_corpus_of_ordinary_files_is_cut_into_bounded_chunks() {
        const FILES: usize = 4_000;
        const ORDINARY_FILE_BYTES: u64 = 18 * 1024;
        let corpus: Vec<FileSnapshot> = (0..FILES)
            .map(|i| snapshot(&format!("src/module_{i:05}.rs"), ORDINARY_FILE_BYTES))
            .collect();
        let sizes = std::cell::RefCell::new(Vec::new());
        drive_chunks(
            &corpus,
            resolve_chunk_cut(8),
            |s| s.size_bytes,
            |chunk| {
                sizes.borrow_mut().push((chunk.len(), chunk.iter().map(|s| s.size_bytes).sum::<u64>()));
                Vec::<()>::new()
            },
            |_| {},
        );
        let sizes = sizes.into_inner();

        assert_eq!(sizes.iter().map(|(files, _)| files).sum::<usize>(), FILES);
        assert!(
            sizes.iter().all(|(files, _)| *files <= RESOLVE_CHUNK_FILES),
            "a chunk exceeded the file bound: {sizes:?}"
        );
        assert!(
            sizes
                .iter()
                .all(|(_, bytes)| *bytes <= RESOLVE_CHUNK_SOURCE_BYTES + ORDINARY_FILE_BYTES),
            "a chunk exceeded the source-byte bound: {sizes:?}"
        );
        assert!(sizes.len() >= 16, "4000 ordinary files must take many chunks: {}", sizes.len());
    }

    /// A repo of ordinary files still rides the cheap count bound — the byte budget must not turn
    /// every scan into a chunk-per-file commit storm.
    #[test]
    fn ordinary_files_still_ride_the_count_bound() {
        let light: Vec<FileSnapshot> = (0..RESOLVE_CHUNK_FILES)
            .map(|i| snapshot(&format!("src/hand_written_{i}.ts"), 4 * 1024))
            .collect();

        let mut chunk_sizes = Vec::new();
        drive_chunks(
            &light,
            resolve_chunk_cut(1),
            |s| s.size_bytes,
            |chunk| {
                chunk_sizes.push(chunk.len());
                Vec::<()>::new()
            },
            |_| {},
        );

        assert_eq!(chunk_sizes, vec![RESOLVE_CHUNK_FILES]);
    }

    /// The projection that lets a chunk's `FileResolvedRefs` die: what survives into `FileFacts`
    /// must be the import-bound *slice* of `intra`, never the whole vector. `FileFacts` has no
    /// field that could hold the rest, and this pins the one field that shares its element type.
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    #[test]
    fn the_harvest_retains_only_import_bound_edges() {
        use crate::intel::model::{ImportEdge, ResolvedEdge};

        let mut refs = FileResolvedRefs::new("typescript");
        refs.imports = vec![ImportEdge {
            local: "useThing".to_string(),
            specifier: "./thing".to_string(),
            imported: Some("useThing".to_string()),
            is_type: false,
            local_start: 7,
            module_only: false,
        }];
        refs.intra = (0..256)
            .map(|i| ResolvedEdge {
                use_start: 1000 + i * 16,
                use_end: 1008 + i * 16,
                // Only every 128th edge binds to the import; the rest are ordinary in-file edges.
                def_start: if i.is_multiple_of(128) { 7 } else { 500 },
                def_end: 20,
            })
            .collect();

        let mut harvested = ahash::AHashMap::new();
        harvest_cross_file_facts(vec![("src/app.ts".to_string(), refs)], &mut harvested);

        let facts = harvested.get("src/app.ts").expect("importer must be harvested");
        assert_eq!(
            facts.import_uses.len(),
            2,
            "only the edges bound to an import may survive the chunk"
        );
        assert!(facts.import_uses.iter().all(|e| e.def_start == 7));
    }

    /// The pass's half of the release invariant, over MANY chunks rather than one: what the harvest
    /// accumulates must scale with the corpus's *imports*, never with its resolved edges.
    ///
    /// The guarantee is primarily a TYPE guarantee — `FileFacts` has no field that could hold
    /// `intra`, so an accumulator of them cannot be O(corpus edges) however many chunks it sees.
    /// The exhaustive destructuring at the end is what asserts that: giving `FileFacts` a field for
    /// the full edge set stops this test compiling. The counts above it pin the runtime half, which
    /// a filter regression (harvesting every edge instead of the import-bound slice) would break
    /// without changing any type.
    #[cfg(any(feature = "code-intel-js", feature = "code-intel-stack"))]
    #[test]
    fn what_survives_the_chunks_scales_with_imports_not_with_resolved_edges() {
        use crate::intel::model::{ImportEdge, ResolvedEdge};

        const CHUNKS: usize = 8;
        const FILES_PER_CHUNK: usize = 16;
        const EDGES_PER_FILE: u32 = 4096;

        let file_facts = |rel: String| {
            let mut refs = FileResolvedRefs::new("typescript");
            refs.imports = vec![ImportEdge {
                local: "useThing".to_string(),
                specifier: "./thing".to_string(),
                imported: Some("useThing".to_string()),
                is_type: false,
                local_start: 7,
                module_only: false,
            }];
            refs.intra = (0..EDGES_PER_FILE)
                .map(|i| ResolvedEdge {
                    use_start: 1000 + i * 16,
                    use_end: 1008 + i * 16,
                    def_start: if i == 0 { 7 } else { 500 },
                    def_end: 20,
                })
                .collect();
            (rel, refs)
        };

        let mut retained: ahash::AHashMap<String, crate::intel::xfile::FileFacts> = ahash::AHashMap::new();
        for chunk in 0..CHUNKS {
            let computed: Vec<(String, FileResolvedRefs)> = (0..FILES_PER_CHUNK)
                .map(|f| file_facts(format!("src/c{chunk}/f{f}.ts")))
                .collect();
            harvest_cross_file_facts(computed, &mut retained);
        }

        let files = CHUNKS * FILES_PER_CHUNK;
        let computed_edges = files * EDGES_PER_FILE as usize;
        let survived: usize = retained.values().map(|f| f.import_uses.len()).sum();
        assert_eq!(retained.len(), files, "every importer must be harvested");
        assert_eq!(
            survived, files,
            "exactly the one import-bound edge per file may outlive its chunk"
        );
        assert!(
            survived * 1000 < computed_edges,
            "{survived} edges survived {computed_edges} computed — the projection stopped being one"
        );

        let (_rel, facts) = retained.into_iter().next().expect("at least one importer");
        let crate::intel::xfile::FileFacts {
            imports,
            exports,
            reexports,
            import_uses,
        } = facts;
        assert_eq!(imports.len(), 1);
        assert!(exports.is_empty());
        assert!(reexports.is_empty());
        assert_eq!(import_uses.len(), 1);
    }
}

#[cfg(test)]
#[path = "resolve_pass_compute_tests.rs"]
mod compute_tests;
