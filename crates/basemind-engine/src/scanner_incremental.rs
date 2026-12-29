//! The incremental pass: [`scan_paths`] and its variants process only the given absolute paths
//! (watcher batches and named rescans) instead of walking the whole tree. Split out of
//! `scanner.rs` to keep it under the module size cap; [`crate::scanner`] re-exports the entry
//! points so callers keep importing them from there.

use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::scanner::{
    EmbedMode, FileResult, FileStatus, NullObserver, Retrieval, ScanCancel, ScanError, ScanObserver, ScanReport,
    ScanSource, scan_with_observer_with_sink,
};
use crate::scanner_drive::{DriveOutcome, ScanDrive, drive_scan};
use crate::scanner_file::scan_pool;
use crate::scanner_filter::IndexFilter;
use crate::scanner_flush::{
    REQUEUE_PER_INCREMENTAL, derive_scope, flush_code_removals_if_any, flush_vector_lanes, maintain_lance_if_open,
};
use crate::scanner_lanes::{LANE_BM25_STATS, LANE_CODE_REMOVALS, LANE_RESOLVE, run_optional_lane};
use crate::store::Store;

/// Incremental scan: process only the given absolute paths. Used by the watcher
/// where the debouncer already told us which files changed.
///
/// Paths outside `root`, inside `.basemind/`, or not matching the include globs are
/// silently dropped (the watcher pre-filters but we re-check defensively).
/// Removed files (path no longer exists) are purged from the index. A directory path is expanded
/// into the files under it on disk and the keys the index holds under it, so a renamed or moved
/// directory reported as one path re-indexes its new location and prunes its old one.
pub fn scan_paths(
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_with_cancel(root, store, config, paths, embed, &ScanCancel::new(), retrieval)
}

/// [`scan_paths`] with a cooperative [`ScanCancel`] token. Unlike [`scan_with_cancel`](crate::scanner::scan_with_cancel), the removal
/// purge still runs on a tripped token — it is derived from path *existence* (the watcher told us
/// the file is gone), not from scan completeness — but the resolve pass and the optional lanes are
/// skipped and the report comes back with `cancelled == true`.
pub fn scan_paths_with_cancel(
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_with_observer(root, store, config, paths, embed, cancel, &mut NullObserver, retrieval)
}

/// [`scan_paths_with_cancel`] reporting each file's outcome to `observer`. The incremental
/// counterpart of [`crate::scanner::scan_with_observer`]; the same drive loop, so the same O(chunk) bound holds
/// even when a watcher hands over a very large touched set.
#[allow(clippy::too_many_arguments)]
pub fn scan_paths_with_observer(
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_with_observer_with_sink(
        &crate::events::Sink::process_default(),
        root,
        store,
        config,
        paths,
        embed,
        cancel,
        observer,
        retrieval,
    )
}

/// [`scan_paths_with_observer`] reporting to the engine's `events` sink instead of the process
/// default.
#[allow(clippy::too_many_arguments)]
pub fn scan_paths_with_observer_with_sink(
    events: &crate::events::Sink,
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_inner(
        root, store, config, paths, embed, cancel, observer, false, false, retrieval, events,
    )
}

/// [`scan_paths_with_observer`] for paths a person or an agent named (`basemind rescan <paths>`,
/// `index_rescan paths`), as opposed to paths a watcher saw change. They were named because
/// something is thought to be wrong with them, so a named file that reads as unchanged has its
/// blob validated: that is what makes "rescan this path" the fix for a damaged blob. A watcher
/// batch does not pay that read, decompress and decode per file; a branch switch names thousands.
#[allow(clippy::too_many_arguments)]
pub fn scan_named_paths_with_observer(
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_inner(
        root,
        store,
        config,
        paths,
        embed,
        cancel,
        observer,
        true,
        false,
        retrieval,
        &crate::events::Sink::process_default(),
    )
}

/// [`scan_named_paths_with_observer`] reporting to the engine's `events` sink instead of the
/// process default.
#[allow(clippy::too_many_arguments)]
pub fn scan_named_paths_with_observer_with_sink(
    events: &crate::events::Sink,
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_inner(
        root, store, config, paths, embed, cancel, observer, true, false, retrieval, events,
    )
}

/// [`scan_paths_with_observer_with_sink`] that runs the resolve lane over every named path even when
/// its content is unchanged: the refresh a component install owes (`resolver-python` installed after
/// a scan fell back from it), which the content-addressed resolve cache cannot see — the bytes and
/// [`crate::intel::model::RESOLVE_EPOCH`] are the same, only which engine answers changed. The
/// caller drops the cached facts of those contents first; this pass is what recomputes them.
///
/// Only the named files are visited, as in any incremental pass, so a tree of unchanged bytes costs
/// one stat each and no walk; the rest of the workspace is untouched.
#[allow(clippy::too_many_arguments)]
pub fn scan_paths_forcing_resolve_with_sink(
    events: &crate::events::Sink,
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    retrieval: Retrieval,
) -> Result<ScanReport, ScanError> {
    scan_paths_inner(
        root, store, config, paths, embed, cancel, observer, false, true, retrieval, events,
    )
}

/// Whether a named pass left the index exactly as it found it.
fn changed_nothing(
    stats: &crate::scanner::ScanStats,
    removed: &[String],
    doc_removed: &[String],
    other: &[String],
) -> bool {
    if stats.updated > 0 || !removed.is_empty() || !other.is_empty() {
        return false;
    }
    #[cfg(feature = "documents")]
    {
        // `docs_indexed` covers the degraded and text-fallback subsets. An extraction failure is
        // gated too: a document that timed out or hit the worker limit writes a tombstone that
        // only a file-map flush persists, and `doc_timeouts` is one arm of `extract_failed`.
        stats.docs_indexed == 0 && stats.extract_failed == 0 && doc_removed.is_empty()
    }
    #[cfg(not(feature = "documents"))]
    {
        let _ = doc_removed;
        true
    }
}

/// Whether this pass ends before the resolve lane: it touched nothing and it was not asked to
/// re-resolve anyway. A forced pass ([`scan_paths_forcing_resolve_with_sink`]) goes on even when no
/// byte changed, because a component install is exactly the case where the content is the same and
/// the facts are not.
fn ends_unchanged(
    force_resolve: bool,
    stats: &crate::scanner::ScanStats,
    removed: &[String],
    doc_removed: &[String],
    other: &[String],
) -> bool {
    !force_resolve && changed_nothing(stats, removed, doc_removed, other)
}

/// End a pass that touched nothing before the resolve, degraded, vector, BM25 and lance lanes: those
/// lanes are what made an unchanged named file cost seconds and scale with the corpus rather than
/// with the path. No file map is written and no generation is sealed, so there is nothing to
/// publish. The rows pass it opened is closed without a flush, which is safe precisely because it
/// staged nothing, and the dirty mark it set is cleared when no earlier pass owed a resolve.
fn finish_unchanged_pass(
    store: &mut Store,
    config: &Config,
    bm25_pass: crate::scanner_flush::Bm25PassOpt,
    stats: crate::scanner::ScanStats,
    resolve_was_owed: bool,
    cancelled: bool,
) -> Result<ScanReport, ScanError> {
    if let Some(db) = store.index_db.as_ref() {
        if let Err(error) = db.end_empty_rows_pass() {
            tracing::warn!(%error, "rows pass: could not record the empty pass ended");
        }
        if !resolve_was_owed && let Err(error) = db.set_resolve_dirty(false) {
            tracing::warn!(%error, "resolve pass: could not clear the owed mark");
        }
    }
    crate::scanner_flush::finish_bm25_pass(store, config, bm25_pass, false);
    crate::scanner_integrity::finish_index_writes(store);
    Ok(ScanReport {
        stats,
        cancelled,
        file_map_bytes_written: 0,
        ..ScanReport::default()
    })
}

#[allow(clippy::too_many_arguments)]
fn scan_paths_inner(
    root: &Path,
    store: &mut Store,
    config: &Config,
    paths: &[PathBuf],
    embed: EmbedMode,
    cancel: &ScanCancel,
    observer: &mut dyn ScanObserver,
    verify_named: bool,
    force_resolve: bool,
    retrieval: Retrieval,
    events: &crate::events::Sink,
) -> Result<ScanReport, ScanError> {
    crate::intel::resolve::configure_engines(&config.code_intel);
    // The pass may stop itself at the footprint hard ceiling; that must not trip the caller's token. ~keep
    let cancel = &cancel.child();
    #[cfg(feature = "code-intel-lua")]
    crate::intel::resolve_lua::configure(config.code_intel.lua_resolver);
    let source = ScanSource::WorkingTree;
    #[cfg(any(unix, windows))] // Blobs written without an fsync; free inside a hosting process. ~keep
    let _hosting = crate::scan_evidence::HostingMarker::begin();
    crate::scanner_integrity::claim_writer(store, &source)?;
    // A changed manifest or lockfile re-resolves the dependency documentation, which a full pass does.
    if crate::scanner_integrity::needs_full_rebuild(store)? || crate::deps_docs::manifest_touched(root, config, paths) {
        return scan_with_observer_with_sink(events, root, store, config, source, embed, cancel, observer, retrieval);
    }
    store.retry_vector_store();
    let mut filter = IndexFilter::new(root, config, retrieval)?;
    apply_component_tag(&mut filter, store, config);
    filter.set_events(events.clone());
    if verify_named {
        filter.verify_blobs();
    }
    // Named and watched paths alike: a watcher reports a renamed or moved directory as one path.
    let expanded =
        crate::scanner_named::expand_named_dirs(root, &store.index, store.key_order(), config, filter.filters(), paths);
    let paths = expanded.as_slice();

    let mut rels: Vec<String> = Vec::with_capacity(paths.len());
    let mut removed: Vec<String> = Vec::new();
    // Touched paths that are not (or no longer) indexed: kept only if a resolver consulted them.
    let mut other: Vec<String> = Vec::new();
    let mut doc_removed: Vec<String> = Vec::new();
    for abs in paths {
        let rel = match abs.strip_prefix(root) {
            Ok(p) => {
                let lossy = p.to_string_lossy();
                #[cfg(windows)]
                {
                    lossy.replace('\\', "/")
                }
                #[cfg(not(windows))]
                {
                    lossy.into_owned()
                }
            }
            Err(_) => continue,
        };
        if rel.is_empty() || rel.starts_with(crate::config::BASEMIND_DIR) {
            continue;
        }
        if !abs.exists() {
            if store.lookup(&rel).is_some() {
                removed.push(rel);
                continue;
            }
            other.push(rel.clone());
            #[cfg(feature = "documents")]
            if store.lookup_doc(&rel).is_some() || store.has_doc_tombstone(&rel) {
                doc_removed.push(rel);
            }
            continue;
        }
        if !filter.is_indexable(abs) {
            // Exists but a full scan would no longer index it (newly excluded / gitignored, now a
            // symlink or non-regular file): an entry left from an earlier scan is stale.
            other.push(rel.clone());
            if store.lookup(&rel).is_some() {
                removed.push(rel.clone());
            }
            #[cfg(feature = "documents")]
            if store.lookup_doc(&rel).is_some() || store.has_doc_tombstone(&rel) {
                doc_removed.push(rel);
            }
            continue;
        }
        rels.push(rel);
    }
    rels.sort();
    rels.dedup();

    #[cfg(feature = "documents")]
    let nothing_removed = removed.is_empty() && doc_removed.is_empty();
    #[cfg(not(feature = "documents"))]
    let nothing_removed = removed.is_empty();
    // A rebuilt external index is not code and no resolver probes it, so it is named before the
    // probed-only filter drops it.
    let external_touched =
        crate::intel::external_index::touches_configured_index(root, &config.code_intel.external_indexes, &other);
    let other = store.index_db.as_ref().map_or_else(Vec::new, |db| {
        crate::intel::resolve_pass::probed_only(&db.view(), other)
    });
    if rels.is_empty() && nothing_removed && other.is_empty() && !external_touched {
        return Ok(ScanReport::default());
    }

    let scope = derive_scope(root, &source);
    let mut report = ScanReport::default();
    let file_map_before = store.file_map_bytes_written();
    // The contents these paths hold now: once the pass has replaced or dropped them, a content no
    // other path holds leaves its grep bloom row too (a long-lived watcher never runs the full sweep).
    let mut retired: Vec<String> = rels
        .iter()
        .chain(&removed)
        .filter_map(|rel| store.lookup(rel).map(|entry| entry.hash_hex.clone()))
        .collect();
    // Before `begin_rows`: its purge of unlisted rows deletes forward rows too. ~keep
    let bm25_pass = crate::scanner_flush::begin_bm25_pass_if_any(store, config, false);
    crate::scanner_integrity::begin_rows(store)?;
    // Owed from here until the pass below completes, unless a pass the scan owed earlier is
    // still outstanding: that one this batch does not settle. The mark names this batch's paths,
    // so a batch a client rescan stops leaves the next whole-tree scan a scoped pass over them
    // rather than the wholesale one.
    let resolve_was_owed = store.index_db.as_ref().is_none_or(|db| db.resolve_dirty());
    if let Some(db) = store.index_db.as_ref()
        && let Err(error) = db.owe_resolve_paths(rels.iter().chain(&removed).chain(&other).map(String::as_str))
    {
        tracing::warn!(%error, "resolve pass: could not mark the pass owed");
    }
    let drive = ScanDrive {
        root,
        filters: filter.filters(),
        source: &source,
        config,
        scope: &scope,
        embed,
        cancel,
        warmer: None,
    };
    let DriveOutcome {
        doc_batches,
        code_batches,
        seen,
        doc_seen,
    } = drive_scan(&drive, &rels, store, &mut report.stats, observer)?;

    // A path that still exists but ended up neither kept as code nor as a document (its language
    // was disabled, it grew past the size cap, turned binary, ...) is dropped exactly as a full
    // scan drops it: judged by the same `seen` sets.
    // Skipped on a cancelled pass: the paths the drive never reached are absent from the sets.
    if !cancel.is_cancelled() {
        for rel in &rels {
            if !seen.contains(rel) && store.lookup(rel).is_some() {
                removed.push(rel.clone());
                #[cfg(feature = "documents")]
                if doc_seen.contains(rel) {
                    report.stats.tier_migrated += 1;
                }
            }
            if !doc_seen.contains(rel) && store.lookup_doc(rel).is_some() {
                doc_removed.push(rel.clone());
                if seen.contains(rel) {
                    report.stats.tier_migrated += 1;
                }
            }
        }
    }
    removed.sort();
    removed.dedup();
    doc_removed.sort();
    doc_removed.dedup();

    if ends_unchanged(force_resolve, &report.stats, &removed, &doc_removed, &other) {
        return finish_unchanged_pass(
            store,
            config,
            bm25_pass,
            report.stats,
            resolve_was_owed,
            cancel.is_cancelled(),
        );
    }

    retired.extend(
        removed
            .iter()
            .filter_map(|rel| Some(store.lookup(rel)?.hash_hex.clone())),
    );
    let (purged, purge_failure) = crate::scanner_integrity::purge_files(store, &removed);
    for rel in purged {
        observer.on_file(FileResult::bare(rel.clone(), FileStatus::Removed));
        report.stats.removed += 1;
    }

    for rel in &doc_removed {
        observer.on_file(FileResult::bare(rel.clone(), FileStatus::Removed));
        report.stats.removed += 1;
    }

    crate::scanner_integrity::drop_unheld_grep_bloom_rows(store, &retired);

    if purge_failure.is_some() {
        store.flush_delta()?;
    } else {
        if !cancel.is_cancelled() && report.stats.updated + report.stats.removed > 0 {
            crate::index_provenance::record_scan(store, root, config, &source);
        }
        store.flush_ending_rows_pass_delta()?;
    }
    store.write_status_sidecar();
    if let Some(error) = purge_failure {
        return Err(error);
    }

    // Cancelled: the removals above already ran (path-existence-derived, safe on a partial pass) ~keep
    // and the code map is durable; skip the resolve pass and the removal lanes. The batch flushes ~keep
    // still run — the completed files' entries are already recorded, and dropping their rows ~keep
    // would leave them tracked-but-rowless (blob-sourced, no inference; bounded). ~keep
    if cancel.is_cancelled() {
        report.cancelled = true;
        flush_vector_lanes(
            store,
            config,
            filter.filters(),
            &scope,
            doc_batches,
            code_batches,
            REQUEUE_PER_INCREMENTAL,
        )?;
        report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
        return Ok(report);
    }

    crate::intel::resolve::configure_starlark_resolver(config.code_intel.starlark_resolver);
    let precise = config.code_intel.precise_resolution;
    #[cfg(feature = "code-intel-php")]
    crate::intel::resolve::configure_php_resolver(config.code_intel.php_resolver);
    crate::intel::python_resolver::configure(config.code_intel.python_resolver);
    crate::intel::resolve::configure_proto_resolver(config.code_intel.proto_resolver);
    let pool = scan_pool(config.resources.scan_threads)?;
    let resolve_pools = std::sync::Arc::clone(&filter.filters().pools);
    let mut resolved = false;
    // The changed, removed and probed paths: what the resolve lane rebuilds and the only files
    // whose degraded reason a scoped pass can have changed.
    let covered: Vec<String> = rels.iter().chain(&removed).chain(&other).cloned().collect();
    let touch = crate::scanner_resolve_scope::ResolveTouch {
        force_resolve,
        code_updated: report.stats.updated,
        removed: removed.len(),
        other: other.len(),
        external_touched,
        probed_rels: store.index_db.as_ref().is_some_and(|db| {
            let view = db.view();
            rels.iter()
                .any(|rel| crate::index::view::IndexView::is_probed(&view, rel))
        }),
    };
    let skip_resolve = touch.skips_resolve();
    if skip_resolve {
        tracing::debug!(
            documents = report.stats.docs_indexed,
            "resolve pass: skipped, the batch changed no code file and nothing a resolver probed"
        );
        if !resolve_was_owed
            && let Some(db) = store.index_db.as_ref()
            && let Err(error) = db.set_resolve_dirty(false)
        {
            tracing::warn!(%error, "resolve pass: could not clear the owed mark");
        }
    } else {
        // One pass, one failure record: the watcher reuses this store for the next batch. ~keep
        if let Some(resolver) = store.module_resolver() {
            resolver.begin_pass();
        }
        run_optional_lane(LANE_RESOLVE, || {
            let complete = pool.install(crate::spans::carry(|| {
                // The resolve pass builds its admission gate on this pool worker. ~keep
                let _scope = crate::engine::pools::enter(&resolve_pools);
                let complete = crate::intel::resolve_state::run_watcher_pass(
                    root,
                    store,
                    precise,
                    &covered,
                    resolve_was_owed,
                    || {
                        crate::intel::resolve_pass::resolve_pass_incremental(
                            root,
                            store,
                            &crate::intel::resolve_pass::PathDelta {
                                changed: &rels,
                                removed: &removed,
                                other: &other,
                            },
                            precise,
                            config.resources.max_footprint_mb,
                            &config.code_intel,
                            events,
                            cancel,
                        )
                    },
                );
                // The pass re-resolved the changed files, so a rebuilt index is read again, not reused.
                let indexes_applied = !external_touched
                    || crate::intel::resolve_pass::apply_external_indexes(
                        root,
                        store,
                        precise,
                        config.resources.max_footprint_mb,
                        &config.code_intel,
                        events,
                        cancel,
                        false,
                    );
                complete && indexes_applied
            }));
            resolved = complete;
            if complete
                && !resolve_was_owed
                && let Some(db) = store.index_db.as_ref()
                && let Err(error) = db.set_resolve_dirty(false)
            {
                tracing::warn!(%error, "resolve pass: could not clear the owed mark");
            }
        });
    }
    // Only a pass that ran its resolve lane can say what degraded: an unfinished or skipped pass
    // keeps the summary the last completed one recorded rather than clearing it.
    if resolved {
        let resolution_degraded = crate::intel::degraded::merge_component(
            crate::intel::degraded::sweep_paths(store, &covered),
            store.module_resolver().and_then(|resolver| resolver.failure()),
        );
        report.resolution_degraded = resolution_degraded.clone();
        store.write_status_resolution(resolution_degraded.as_ref());
    }

    flush_vector_lanes(
        store,
        config,
        filter.filters(),
        &scope,
        doc_batches,
        code_batches,
        REQUEUE_PER_INCREMENTAL,
    )?;
    run_optional_lane(LANE_CODE_REMOVALS, || {
        flush_code_removals_if_any(store, config, filter.filters(), &removed);
    });
    #[cfg(all(feature = "documents", feature = "intelligence"))]
    crate::scanner_integrity::remove_docs_and_flush(store, config, filter.filters(), &scope, &doc_removed)?;
    #[cfg(not(all(feature = "documents", feature = "intelligence")))]
    crate::scanner_docs_component::purge_entries(store, &doc_removed);
    run_optional_lane(LANE_BM25_STATS, || {
        crate::scanner_flush::finish_bm25_pass(store, config, bm25_pass, false)
    });
    run_optional_lane(crate::scanner_lanes::LANE_LANCE_MAINTENANCE, || {
        maintain_lance_if_open(store, filter.filters())
    });
    crate::scanner_integrity::finish_index_writes(store);
    report.file_map_bytes_written = store.file_map_bytes_written() - file_map_before;
    Ok(report)
}

/// Fold an installed documents helper's `<component>@<version>` tag into the pass's document digest.
fn apply_component_tag(filter: &mut IndexFilter, store: &Store, config: &Config) {
    if let Some(tag) = store.document_extractor().and_then(|extractor| extractor.engine_tag()) {
        filter.filters.doc_digest =
            crate::config::rules::mark_component(std::mem::take(&mut filter.filters.doc_digest), &tag);
        filter.filters.doc_guard_digest =
            crate::config::rules::doc_guard_digest(&config.documents, &filter.filters.doc_digest);
    }
}

#[cfg(test)]
#[path = "scanner_file_map_tests.rs"]
mod file_map_tests;

#[cfg(test)]
#[path = "scanner_owed_resolve_tests.rs"]
mod owed_resolve_tests;
