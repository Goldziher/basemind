//! `index_status` and `index_rescan`: the index's health and identity, and re-indexing it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use crate::engine::error::EngineError;
use crate::engine::timing::elapsed_us;
use crate::engine::types::files::SizedFile;
use crate::engine::types::index::{
    IndexRescanParams, IndexStatusParams, LargeFiles, PartialScanStatus, RescanResponse, ScanPhase, StatusResponse,
    WatchStatus, WorkspaceCapStatus,
};
use crate::engine::workspace::Workspace;
use crate::scanner::{EmbedMode, ScanReport, ScanStats};

/// The counts a [`RescanResponse`] reports, from a scan into the workspace's own store or one a
/// writer in another process ran for it (which reports no per-file skip breakdown, so those read 0).
#[derive(Debug, Default, Clone)]
pub struct RescanStats {
    pub scanned: usize,
    pub updated: usize,
    pub docs_indexed: usize,
    pub docs_degraded: usize,
    pub docs_text_fallback: usize,
    pub doc_timeouts: usize,
    pub removed: usize,
    pub skipped_unchanged: usize,
    pub skipped_no_lang: usize,
    pub extract_failed: usize,
    /// Per-phase wall time and peak memory; empty when the scan ran elsewhere and did not report them.
    pub phases: Vec<ScanPhase>,
    /// Why a rescan of named paths covered the whole tree, when it did.
    pub escalated_to_full: Option<String>,
}

impl From<&ScanStats> for RescanStats {
    fn from(stats: &ScanStats) -> Self {
        Self {
            scanned: stats.scanned,
            updated: stats.updated,
            docs_indexed: stats.docs_indexed,
            docs_degraded: stats.docs_degraded,
            docs_text_fallback: stats.docs_text_fallback,
            doc_timeouts: stats.doc_timeouts,
            removed: stats.removed,
            skipped_unchanged: stats.skipped_unchanged,
            skipped_no_lang: stats.skipped_no_lang,
            extract_failed: stats.extract_failed,
            phases: Vec::new(),
            escalated_to_full: stats.escalated_to_full.map(|reason| reason.explain().to_owned()),
        }
    }
}

impl From<&ScanReport> for RescanStats {
    fn from(report: &ScanReport) -> Self {
        Self {
            phases: report.phase_peaks.iter().map(ScanPhase::from).collect(),
            ..Self::from(&report.stats)
        }
    }
}

impl RescanResponse {
    /// The answer for a scan of `root` that counted `stats` in `elapsed_ms`: what `index_rescan`
    /// returns, and what `basemind scan --json` and `basemind rescan --json` print.
    pub fn new(stats: RescanStats, elapsed_ms: u128, root: String) -> Self {
        Self {
            scanned: stats.scanned,
            updated: stats.updated,
            docs_indexed: stats.docs_indexed,
            docs_degraded: stats.docs_degraded,
            docs_text_fallback: stats.docs_text_fallback,
            doc_timeouts: stats.doc_timeouts,
            removed: stats.removed,
            skipped_unchanged: stats.skipped_unchanged,
            skipped_no_lang: stats.skipped_no_lang,
            extract_failed: stats.extract_failed,
            elapsed_ms,
            root,
            phases: stats.phases,
            not_indexed: Vec::new(),
            escalated_to_full: stats.escalated_to_full,
        }
    }
}

/// Lines from which `index_status` counts a code file as too long to read whole: past a few
/// thousand lines one read spends most of an agent's context, so `code_outline` and a line range
/// serve better (#127).
pub(crate) const LARGE_FILE_LINES: u32 = 2000;

/// Large files `index_status` names; `find_files` with `min_lines` lists the rest.
const LARGE_FILES_LISTED: usize = 5;

/// Most-imported files `index_status` names; `basemind overview` lists more.
const MOST_IMPORTED_LISTED: usize = 5;

/// The code files of at least [`LARGE_FILE_LINES`] lines: their count and the
/// [`LARGE_FILES_LISTED`] longest, largest first and ties by path.
fn large_files<'a>(
    files: impl IntoIterator<Item = (&'a crate::path::RelPath, &'a crate::store::FileEntry)>,
) -> LargeFiles {
    let mut large: Vec<(&crate::path::RelPath, &crate::store::FileEntry)> = files
        .into_iter()
        .filter(|(_, entry)| entry.lines >= LARGE_FILE_LINES)
        .collect();
    let count = large.len();
    large.sort_unstable_by(|a, b| b.1.lines.cmp(&a.1.lines).then_with(|| a.0.cmp(b.0)));
    let largest = large
        .into_iter()
        .take(LARGE_FILES_LISTED)
        .map(|(path, entry)| SizedFile {
            path: path.clone(),
            lines: entry.lines,
            bytes: entry.size_bytes,
        })
        .collect();
    LargeFiles {
        threshold_lines: LARGE_FILE_LINES,
        count,
        largest,
    }
}

/// Where `index_rescan` reports progress, for a host that shows it (an MCP progress token).
pub trait RescanProgress {
    /// The targets were accepted and the scan starts.
    fn started(&mut self) {}
    /// The scan finished, having looked at `scanned` files.
    fn finished(&mut self, _scanned: usize) {}
}

/// A rescan that reports no progress: the library's [`Workspace::rescan_own`] shape.
struct NoRescanProgress;

impl RescanProgress for NoRescanProgress {}

/// The installed document-extraction isolation, as `index_status` reports it.
fn document_isolation() -> Option<String> {
    Some(crate::config::engine::with(|engine| {
        engine.doc_isolation.mode.as_str().to_owned()
    }))
}

impl Workspace {
    /// `index_status`: index health for the workspace's view — file counts, per-language breakdown,
    /// on-disk blob count, and the lifecycle flags a client needs to tell "still indexing" apart from
    /// "nothing indexed" — plus repository identity.
    ///
    /// A store held by a writer is a report, not an error: another task or process writing the index
    /// means a rebuild is in flight, which is exactly what `rebuild_in_progress` tells the caller.
    pub fn index_status(&self, _p: IndexStatusParams) -> Result<StatusResponse, EngineError> {
        let body = std::time::Instant::now();
        let queued_scan = self.scan_queue.queued();
        let indexing = self.initial_scan_active.load(Ordering::Relaxed);
        let index_build_ms = {
            let ms = self.initial_scan_ms.load(Ordering::Relaxed);
            (ms > 0).then_some(ms)
        };
        let warming = self.cache_warming.load(Ordering::Relaxed);
        let history_syncing = self.history_syncing.load(Ordering::Relaxed);
        let warm_ms = {
            let ms = self.cache_warm_ms.load(Ordering::Relaxed);
            (ms > 0).then_some(ms)
        };
        let notice = self.lifecycle_notice();
        let watches = watch_status(&self.watch_health, crate::watch_health::max_user_watches);
        let watch_degraded = self.watch_health.is_degraded();
        let cache_dir = self.cache_dir();
        let scan_progress = crate::scan_evidence::live_progress(&cache_dir);
        let embeddings = crate::embed_progress::status(&cache_dir, crate::embed_progress::now_unix_ms());
        let git_history_build = crate::git_history::progress::status(
            &crate::git_history::shared_history_basemind_dir(&self.root),
            crate::embed_progress::now_unix_ms(),
        );
        let identity = self.repo_identity();
        let submodules = self.repo.as_ref().map(|r| r.submodule_paths()).unwrap_or_default();
        let Ok(store) = self.try_store_read() else {
            return Ok(StatusResponse {
                file_count: 0,
                blob_count: count_fm_blobs(),
                note: Some(
                    "a rebuild is in progress (another basemind process holds the store \
                     lock); index counts are unavailable until it completes"
                        .to_string(),
                ),
                rescan_needed: false,
                rebuild_in_progress: true,
                partial: false,
                queued_scan,
                degraded: None,
                resolution_degraded: None,
                external_indexes: Vec::new(),
                components: None,
                indexing,
                index_build_ms,
                warming,
                warm_ms,
                history_syncing,
                notice,
                watches,
                watch_degraded,
                scan_progress,
                embeddings,
                git_history_build,
                total_size_bytes: 0,
                languages: BTreeMap::new(),
                listed: BTreeMap::new(),
                roles: BTreeMap::new(),
                large_files: None,
                most_imported: Vec::new(),
                cache_dir: self.cache_dir().display().to_string(),
                workspace_id: self.identity.workspace.to_string(),
                workspace_caps: workspace_cap_status(&self.cache_dir()),
                partial_scan: None,
                group_id: self.identity.group.to_string(),
                last_root: self.last_root(),
                grammar_dir: grammar_dir(),
                schema_version: crate::extract::SCHEMA_VER,
                root: self.root.display().to_string(),
                submodules,
                deps_unavailable: Vec::new(),
                config_stamp: self.config_stamp(),
                branch: identity.branch,
                head_sha: identity.head_sha,
                head_short_sha: identity.head_short_sha,
                elapsed_us: elapsed_us(body),
                admission: None,
                document_isolation: document_isolation(),
                outline_cache: None,
                provenance: None,
            });
        };
        let mut by_lang_ref: BTreeMap<&str, usize> = BTreeMap::new();
        let mut total_size: u64 = 0;
        for entry in store.index.files.values() {
            *by_lang_ref.entry(entry.language.as_str()).or_insert(0) += 1;
            total_size = total_size.saturating_add(entry.size_bytes);
        }
        let large_files = large_files(&store.index.files);
        // No graph (no index view in this session) is no list, not a failed status.
        let most_imported = crate::engine::import_graph::import_graph_held(self, &store)
            .map(|graph| crate::engine::ops::overview::most_imported(&graph, MOST_IMPORTED_LISTED).0)
            .unwrap_or_default();
        let by_lang: BTreeMap<String, usize> = by_lang_ref.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        let file_count = store.index.files.len();
        let last_scan = crate::store::read_status_sidecar(&store.basemind_dir);
        let blob_count = status_blob_count(
            file_count,
            last_scan.as_ref().map(|status| status.blob_count),
            count_fm_blobs,
        );
        let rescan_needed = store.rescan_owed();
        let note = index_note(rescan_needed, file_count, blob_count);
        let cache_dir_path = self.cache_dir();
        Ok(StatusResponse {
            file_count,
            blob_count,
            note,
            rescan_needed,
            rebuild_in_progress: false,
            partial: last_scan.as_ref().is_some_and(|status| status.partial),
            queued_scan,
            degraded: last_scan
                .as_ref()
                .and_then(crate::store::StatusSidecar::degraded_summary),
            resolution_degraded: last_scan.as_ref().and_then(|status| status.resolution_degraded.clone()),
            external_indexes: crate::intel::external_index::record::coverage(
                &self.root,
                &self.config.code_intel.external_indexes,
                store.index_db.as_ref(),
            ),
            components: None,
            indexing,
            index_build_ms,
            warming,
            warm_ms,
            history_syncing,
            notice,
            watches,
            watch_degraded,
            scan_progress,
            embeddings,
            git_history_build,
            total_size_bytes: total_size,
            languages: by_lang,
            listed: listed_by_kind(&store.index.listed),
            roles: files_by_role(
                &crate::config::PathRoles::from_scan(&self.config.scan),
                store.index.files.keys(),
            ),
            large_files: Some(large_files),
            most_imported,
            cache_dir: self.cache_dir().display().to_string(),
            workspace_id: self.identity.workspace.to_string(),
            group_id: self.identity.group.to_string(),
            last_root: self.last_root(),
            workspace_caps: workspace_cap_status(&cache_dir_path),
            partial_scan: partial_scan_status(last_scan.as_ref()),
            grammar_dir: grammar_dir(),
            schema_version: crate::extract::SCHEMA_VER,
            root: self.root.display().to_string(),
            submodules,
            deps_unavailable: crate::deps_docs::read_unavailable(&store.basemind_dir),
            config_stamp: self.config_stamp(),
            branch: identity.branch,
            head_sha: identity.head_sha,
            head_short_sha: identity.head_short_sha,
            elapsed_us: elapsed_us(body),
            admission: None,
            document_isolation: document_isolation(),
            outline_cache: Some(self.cache.load().outline_status()),
            provenance: store.index.provenance.clone().map(Box::new),
        })
    }

    /// `index_rescan`: re-index `paths`, or the whole working tree when none is given, reporting to
    /// `progress`. `scan` runs the scan of the resolved targets (`None` for the whole working tree)
    /// wherever this workspace's writer is: [`rescan_own_store`](Self::rescan_own_store) when this
    /// process holds it.
    pub fn index_rescan(
        &self,
        p: IndexRescanParams,
        progress: &mut dyn RescanProgress,
        scan: impl FnOnce(&Self, Option<Vec<PathBuf>>) -> Result<RescanStats, EngineError>,
    ) -> Result<RescanResponse, EngineError> {
        let started = std::time::Instant::now();
        let scoped_paths = match p.paths {
            None => None,
            Some(requested) if requested.is_empty() => {
                return Err(EngineError::invalid_argument(
                    "`index_rescan`: `paths` is empty. Name the files or directories to re-index, or omit `paths` \
                     to rescan everything.",
                ));
            }
            Some(requested) => {
                let resolved = crate::engine::scan::resolve_rescan_paths(&self.root, &requested).map_err(|e| {
                    EngineError::invalid_argument(format!(
                        "`index_rescan`: {e}\nName files or directories inside the repository; locate one with `find_files`."
                    ))
                })?;
                // Every path named is gone and was never indexed: nothing to do. An empty list must
                // not reach the scan, where it would read as "the whole tree".
                if resolved.is_empty() {
                    let root = self.root.display().to_string();
                    return Ok(RescanResponse::new(
                        RescanStats::default(),
                        started.elapsed().as_millis(),
                        root,
                    ));
                }
                Some(resolved)
            }
        };
        let root = self.root.display().to_string();
        progress.started();
        let whole_tree = scoped_paths.is_none();
        let named = scoped_paths.clone().unwrap_or_default();
        let stats = scan(self, scoped_paths)?;
        if whole_tree {
            self.watch_health.note_rescanned();
        }
        progress.finished(stats.scanned);
        let mut response = RescanResponse::new(stats, started.elapsed().as_millis(), root);
        response.not_indexed = self.skipped_among(&named);
        Ok(response)
    }

    /// The files of `named` that a scan skips, each with the rule that does.
    fn skipped_among(&self, named: &[PathBuf]) -> Vec<String> {
        named
            .iter()
            .filter_map(|abs| {
                let text = abs.strip_prefix(&self.root).ok()?.to_string_lossy().replace('\\', "/");
                let rel = crate::path::RelPath::from(text);
                let reason = crate::engine::skip_reason::skip_reason(&self.root, &self.config, &rel)?;
                Some(format!("{rel}: it {reason}"))
            })
            .collect()
    }

    /// `index_rescan` in this workspace's own store, reporting no progress: the shape
    /// [`Workspace::call`](Self::call) runs. A host that streams progress calls
    /// [`index_rescan`](Self::index_rescan) with its own [`RescanProgress`].
    pub fn rescan_own(&self, p: IndexRescanParams) -> Result<RescanResponse, EngineError> {
        self.index_rescan(p, &mut NoRescanProgress, Self::rescan_own_store)
    }

    /// The scan of [`index_rescan`](Self::index_rescan) in this workspace's own store: an embedding
    /// pass, with the named targets' blobs validated.
    pub fn rescan_own_store(&self, scoped_paths: Option<Vec<PathBuf>>) -> Result<RescanStats, EngineError> {
        let report = self.rescan(scoped_paths, EmbedMode::Inline, true)?;
        Ok(RescanStats::from(&report))
    }

    /// The root the workspace's identity was last opened at, from its marker.
    fn last_root(&self) -> Option<String> {
        crate::store::read_workspace_marker(&self.cache_dir()).map(|marker| marker.root.display().to_string())
    }

    fn config_stamp(&self) -> String {
        crate::config::daemon::ConfigStamp::of(&self.root).to_string()
    }

    fn repo_identity(&self) -> RepoIdentity {
        let info = self.repo.as_ref().and_then(|repo| repo.info().ok());
        RepoIdentity {
            branch: info.as_ref().and_then(|info| info.branch.clone()),
            head_sha: info.as_ref().and_then(|info| info.head_sha.clone()),
            head_short_sha: info.and_then(|info| info.head_short_sha),
        }
    }
}

/// Branch and HEAD of the served repository; all `None` outside a git repository.
struct RepoIdentity {
    branch: Option<String>,
    head_sha: Option<String>,
    head_short_sha: Option<String>,
}

/// How many list-only files the index holds of each kind.
fn listed_by_kind(
    listed: &ahash::AHashMap<crate::path::RelPath, crate::config::list_only::ListedEntry>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for entry in listed.values() {
        *counts.entry(entry.kind.as_str().to_string()).or_insert(0) += 1;
    }
    counts
}

/// How many of `paths` carry each role; a path with two roles counts under both, and a path with
/// none under neither.
fn files_by_role<'a>(
    roles: &crate::config::PathRoles,
    paths: impl IntoIterator<Item = &'a crate::path::RelPath>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for path in paths {
        let Some(path) = path.as_str() else { continue };
        for role in roles.roles_of(path) {
            *counts.entry(role.as_str().to_string()).or_insert(0) += 1;
        }
    }
    counts
}

/// Where the tree-sitter grammars are cached; shared with every other user of the language pack.
fn grammar_dir() -> Option<String> {
    crate::lang::grammar_cache_dir().map(|dir| dir.display().to_string())
}

/// The `watches` block of `index_status`: absent until the watcher published per-directory watches.
/// `limit` reads the current watch limit.
fn watch_status(health: &crate::watch_health::WatchHealth, limit: impl FnOnce() -> Option<u64>) -> Option<WatchStatus> {
    let (held, unwatched) = (health.held(), health.unwatched());
    if held == 0 && unwatched == 0 {
        return None;
    }
    let limit = limit();
    Some(WatchStatus {
        held,
        unwatched,
        limit,
        note: (unwatched > 0).then(|| crate::watch_health::exhaustion_note(unwatched, limit)),
    })
}

/// Count content-addressed blobs in the GLOBAL blob store by tallying `.fm.msgpack` files
/// (one combined L1 + L2 filemap per indexed content hash; the `.doc` sibling shares the same
/// stem so it is not double-counted). A single directory read — cheaper than
/// [`crate::store_gc::cache_stats`], which also unions every view index — so it is safe to call
/// from the `status` path.
///
/// Since the blob store went machine-global this counts blobs across EVERY workspace, so the
/// `status` divergence heuristic (empty index yet blobs on disk) can over-report on a shared
/// machine — advisory only, as before.
///
/// Returns `0` when the blobs directory is absent or unreadable; the count is advisory.
fn count_fm_blobs() -> usize {
    crate::store::count_fm_blobs(&crate::store::global_blobs_dir())
}

/// The blob count `status` reports. A populated index answers from the last scan's record, so the
/// call does not read the whole global blob namespace (every workspace on the machine); only an
/// empty index, whose divergence note needs the count, or a workspace with no record walks it.
fn status_blob_count(file_count: usize, recorded: Option<usize>, walk: impl FnOnce() -> usize) -> usize {
    match recorded {
        Some(count) if file_count > 0 => count,
        _ => walk(),
    }
}

/// The `status` note: that a rescan is owed (see [`crate::store::Store::rescan_owed`]), else the
/// divergence note below.
///
/// The divergence note (bug #10): when the current view's index is empty
/// but content-addressed blobs are present on disk, the index was lost/wiped over live
/// blobs and a rescan would rebuild it. A legitimately unscanned repo (no blobs either)
/// gets no note.
fn index_note(rescan_owed: bool, file_count: usize, blob_count: usize) -> Option<String> {
    if rescan_owed {
        return Some(crate::store::RESCAN_OWED.to_string());
    }
    blob_divergence_note(file_count, blob_count)
}

fn blob_divergence_note(file_count: usize, blob_count: usize) -> Option<String> {
    if file_count == 0 && blob_count > 0 {
        Some(format!(
            "index for this view is empty but {blob_count} blob file(s) exist on disk; \
             the view index was lost or wiped — run `basemind scan` to rebuild it"
        ))
    } else {
        None
    }
}

/// The workspace's bytes against the operator's workspace caps, measured from its cache dir. `None`
/// when no cap is set, so an uncapped status report is byte-for-byte what it was (ADR-0061).
fn workspace_cap_status(cache_dir: &std::path::Path) -> Option<WorkspaceCapStatus> {
    workspace_cap_status_with(cache_dir, crate::store_gc_workspace_cap::WorkspaceCaps::current())
}

/// [`workspace_cap_status`] with explicit caps, so a test needs no process-wide setting.
fn workspace_cap_status_with(
    cache_dir: &std::path::Path,
    caps: crate::store_gc_workspace_cap::WorkspaceCaps,
) -> Option<WorkspaceCapStatus> {
    if !caps.is_set() {
        return None;
    }
    let usage = crate::store_gc_workspace_cap::workspace_usage(cache_dir).ok()?;
    Some(WorkspaceCapStatus {
        index_bytes: usage.index_bytes,
        index_cap_bytes: caps.index_bytes,
        vector_bytes: usage.vector_bytes,
        vector_cap_bytes: caps.vector_bytes,
        over_cap: caps.exceeded_by(usage),
    })
}

/// The partial-scan block of the status sidecar: why the last full pass stopped and how many files
/// it left out. `None` for a scan that finished.
fn partial_scan_status(status: Option<&crate::store::StatusSidecar>) -> Option<PartialScanStatus> {
    let status = status.filter(|status| status.partial);
    let done = status.and_then(|status| status.progress_done).unwrap_or(0);
    let total = status.and_then(|status| status.progress_total).unwrap_or(0);
    status.map(|status| PartialScanStatus {
        reason: status.partial_reason.clone().unwrap_or_default(),
        done,
        total,
        omitted: total.saturating_sub(done),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_status_does_not_walk_the_blob_namespace_when_the_index_is_populated() {
        let walked = std::cell::Cell::new(0);
        let walk = || {
            walked.set(walked.get() + 1);
            99
        };
        assert_eq!(status_blob_count(5, Some(7), walk), 7);
        assert_eq!(walked.get(), 0, "a populated index answers from the scan's record");
        assert_eq!(
            status_blob_count(0, Some(7), walk),
            99,
            "an empty index needs the divergence count"
        );
        assert_eq!(
            status_blob_count(5, None, walk),
            99,
            "no record, no answer but the walk"
        );
        assert_eq!(walked.get(), 2);
    }

    #[test]
    fn watch_status_is_absent_until_the_watcher_publishes() {
        let health = crate::watch_health::WatchHealth::default();
        assert_eq!(watch_status(&health, || Some(8192)), None);
    }

    #[test]
    fn watch_status_reports_held_watches_without_a_note_under_the_limit() {
        let health = crate::watch_health::WatchHealth::default();
        health.record(12, 0);
        assert_eq!(
            watch_status(&health, || Some(8192)),
            Some(WatchStatus {
                held: 12,
                unwatched: 0,
                limit: Some(8192),
                note: None,
            })
        );
    }

    #[test]
    fn watch_status_reports_exhaustion_with_the_sysctl_and_the_limit() {
        let health = crate::watch_health::WatchHealth::default();
        health.record(8192, 40);
        assert_eq!(
            watch_status(&health, || Some(8192)),
            Some(WatchStatus {
                held: 8192,
                unwatched: 40,
                limit: Some(8192),
                note: Some(crate::watch_health::exhaustion_note(40, Some(8192))),
            })
        );
        let json = serde_json::to_value(watch_status(&health, || None)).expect("serialize");
        assert_eq!(json["unwatched"], 40);
        assert!(json.get("limit").is_none(), "{json}");
        assert!(
            json["note"]
                .as_str()
                .is_some_and(|note| note.contains("fs.inotify.max_user_watches (currently unknown)")),
            "{json}"
        );
    }

    #[test]
    fn status_note_absent_when_index_and_blobs_agree() {
        assert_eq!(blob_divergence_note(42, 100), None, "populated index: no note");
    }

    #[test]
    fn status_note_absent_for_unscanned_empty_repo() {
        assert_eq!(
            blob_divergence_note(0, 0),
            None,
            "empty index with no blobs is a legitimately unscanned repo, not a lost index"
        );
    }

    #[test]
    fn status_note_says_a_rescan_is_owed_before_anything_else() {
        let note = index_note(true, 0, 7).expect("an owed rescan always has a note");
        assert!(
            note.contains("basemind scan") && note.contains("index_rescan"),
            "{note}"
        );
        assert_eq!(index_note(false, 42, 100), None);
        assert!(index_note(false, 0, 7).is_some_and(|note| note.contains("7 blob file")));
    }

    #[test]
    fn status_note_present_when_index_empty_but_blobs_exist() {
        let note = blob_divergence_note(0, 7);
        assert!(
            note.is_some(),
            "lost-index-over-live-blobs must surface a note (bug #10)"
        );
        let note = note.unwrap();
        assert!(note.contains("7 blob file"), "note reports the blob count");
        assert!(note.contains("scan"), "note suggests a rescan");
    }

    #[test]
    fn listed_files_are_counted_per_kind() {
        use crate::config::list_only::{ListKind, ListedEntry};
        let listed: ahash::AHashMap<crate::path::RelPath, ListedEntry> = [
            ("a/Cargo.lock", ListKind::Lockfile),
            ("b/Cargo.lock", ListKind::Lockfile),
            ("c.zip", ListKind::Archive),
        ]
        .into_iter()
        .map(|(path, kind)| {
            (
                crate::path::RelPath::from(path),
                ListedEntry {
                    kind,
                    size_bytes: 1,
                    mtime: 0,
                },
            )
        })
        .collect();
        let counts = listed_by_kind(&listed);
        assert_eq!(
            counts.into_iter().collect::<Vec<_>>(),
            [("archive".to_string(), 1), ("lockfile".to_string(), 2)]
        );
        assert!(listed_by_kind(&ahash::AHashMap::new()).is_empty());
    }

    #[test]
    fn files_are_counted_per_role_and_plain_code_under_none() {
        let roles = crate::config::PathRoles::from_scan(&crate::config::Config::with_defaults().scan);
        let paths: Vec<crate::path::RelPath> = [
            "src/lib.rs",
            "deploy/main.tf",
            "deploy/Dockerfile",
            "tests/a.rs",
            "tests/net/main.tf",
            "api/user.pb.go",
        ]
        .into_iter()
        .map(crate::path::RelPath::from)
        .collect();
        let counts = files_by_role(&roles, &paths);
        assert_eq!(
            counts.into_iter().collect::<Vec<_>>(),
            [
                ("generated".to_string(), 1),
                ("infra".to_string(), 3),
                ("test".to_string(), 2),
            ]
        );
        assert!(files_by_role(&roles, &Vec::<crate::path::RelPath>::new()).is_empty());
    }

    fn entry(lines: u32, bytes: u64) -> crate::store::FileEntry {
        crate::store::FileEntry {
            hash_hex: String::new(),
            language: "rust".to_string(),
            size_bytes: bytes,
            mtime: 0,
            extract_epoch: 0,
            content_key: None,
            lines,
            git_oid: None,
            chunk_stamp: None,
        }
    }

    #[test]
    fn large_files_counts_from_the_threshold_and_names_the_longest_first() {
        let sizes = [
            ("a.rs", 1999),
            ("b.rs", 2000),
            ("c.rs", 9000),
            ("d.rs", 3000),
            ("e.rs", 3000),
            ("f.rs", 2500),
            ("g.rs", 2100),
            ("h.rs", 2050),
        ];
        let files: Vec<(crate::path::RelPath, crate::store::FileEntry)> = sizes
            .iter()
            .map(|(path, lines)| (crate::path::RelPath::from(*path), entry(*lines, u64::from(*lines) * 10)))
            .collect();
        let large = large_files(files.iter().map(|(path, entry)| (path, entry)));
        assert_eq!(large.threshold_lines, 2000);
        assert_eq!(large.count, 7, "1999 lines is under the threshold, 2000 is at it");
        let named: Vec<(String, u32, u64)> = large
            .largest
            .iter()
            .map(|file| (file.path.to_string(), file.lines, file.bytes))
            .collect();
        assert_eq!(
            named,
            [
                ("c.rs".to_string(), 9000, 90_000),
                ("d.rs".to_string(), 3000, 30_000),
                ("e.rs".to_string(), 3000, 30_000),
                ("f.rs".to_string(), 2500, 25_000),
                ("g.rs".to_string(), 2100, 21_000),
            ]
        );
    }

    fn unscanned_workspace(root: &std::path::Path) -> Workspace {
        crate::store::init_isolated_cache();
        let store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
        Workspace::new(
            store,
            root.to_path_buf(),
            std::sync::Arc::new(crate::config::Config::with_defaults()),
            None,
            std::sync::Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
            None,
            crate::engine::workspace::OpenOptions {
                background: false,
                read_only: false,
                forwards_writes: false,
                lazy_cache: false,
                history_sync: None,
                memory_owner: |_| "owner".to_string(),
            },
        )
    }

    #[test]
    fn status_reports_the_running_scans_counts_and_drops_them_once_it_ends() {
        use crate::scan_evidence::{PHASE_EXTRACT, ScanBreadcrumb};

        let dir = tempfile::tempdir().expect("tempdir");
        let ws = unscanned_workspace(dir.path());
        let status = ws.index_status(IndexStatusParams {}).expect("status");
        assert_eq!(status.scan_progress, None, "no scan runs");

        let cache_dir = crate::store::workspace_cache_dir(dir.path());
        let mut breadcrumb = ScanBreadcrumb::begin_in(&cache_dir, dir.path()).expect("breadcrumb written");
        breadcrumb.advance(PHASE_EXTRACT, Some(10));
        breadcrumb.files_done(4);
        let progress = ws
            .index_status(IndexStatusParams {})
            .expect("status")
            .scan_progress
            .expect("the running scan is reported");
        assert_eq!(
            (progress.phase.as_str(), progress.files_done, progress.files_total),
            (PHASE_EXTRACT, 4, Some(10))
        );

        drop(breadcrumb);
        let status = ws.index_status(IndexStatusParams {}).expect("status");
        assert_eq!(status.scan_progress, None, "a finished scan is not reported");
    }

    #[test]
    fn status_reports_the_embedding_pass_and_drops_it_once_the_vectors_are_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = unscanned_workspace(dir.path());
        assert_eq!(
            ws.index_status(IndexStatusParams {}).expect("status").embeddings,
            None,
            "no document owes vectors"
        );

        let cache_dir = crate::store::workspace_cache_dir(dir.path());
        crate::embed_progress::record_owed(&cache_dir, 7);
        let embeddings = ws
            .index_status(IndexStatusParams {})
            .expect("status")
            .embeddings
            .expect("the owed vectors are reported");
        assert_eq!((embeddings.done, embeddings.total, embeddings.eta_secs), (0, 7, None));

        crate::embed_progress::clear(&cache_dir);
        assert_eq!(ws.index_status(IndexStatusParams {}).expect("status").embeddings, None);
    }

    #[test]
    fn status_reports_a_handed_off_history_build_and_drops_it_once_it_is_built() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = unscanned_workspace(dir.path());
        let status = |ws: &Workspace| ws.index_status(IndexStatusParams {}).expect("status").git_history_build;
        assert_eq!(status(&ws), None, "no build is owed");

        let history_dir = crate::git_history::shared_history_basemind_dir(dir.path());
        crate::git_history::progress::record_owed(&history_dir, 9);
        let build = status(&ws).expect("the owed build is reported");
        assert_eq!((build.done, build.total, build.eta_secs), (0, 9, None));

        crate::git_history::progress::clear(&history_dir);
        assert_eq!(status(&ws), None);
    }

    struct Quiet;
    impl RescanProgress for Quiet {}

    /// A watcher that exited leaves the index stale: `index_status` says so and reads carry the
    /// `watch_degraded` notice until a whole-tree rescan; a rescan of named paths does not clear it.
    #[test]
    fn a_stopped_watcher_degrades_status_and_reads_until_a_whole_tree_rescan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = unscanned_workspace(dir.path());
        let degraded = |ws: &Workspace| ws.index_status(IndexStatusParams {}).expect("status").watch_degraded;
        let notice = |ws: &Workspace| ws.watch_degraded_notice().map(|notice| notice.state);

        ws.watch_health.begin();
        assert!(!degraded(&ws), "a running watcher is not degraded");
        assert_eq!(notice(&ws), None);

        ws.watch_health.clear();
        assert!(degraded(&ws), "the watcher exited");
        assert_eq!(notice(&ws), Some("watch_degraded".to_string()));

        let scan = |_: &Workspace, _: Option<Vec<std::path::PathBuf>>| -> Result<RescanStats, EngineError> {
            Ok(RescanStats::default())
        };
        std::fs::write(dir.path().join("a.rs"), "pub fn a() {}\n").expect("a.rs");
        ws.index_rescan(
            IndexRescanParams {
                paths: Some(vec!["a.rs".to_string()]),
            },
            &mut Quiet,
            scan,
        )
        .expect("scoped rescan");
        assert!(
            degraded(&ws),
            "a rescan of one file does not make the whole index current"
        );

        ws.index_rescan(IndexRescanParams::default(), &mut Quiet, scan)
            .expect("whole-tree rescan");
        assert!(!degraded(&ws), "a whole-tree rescan clears the degradation");
        assert_eq!(notice(&ws), None);
    }

    /// Drift the janitor found marks the workspace degraded without the watcher having exited.
    #[test]
    fn drift_found_by_the_janitor_degrades_status_until_a_rescan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = unscanned_workspace(dir.path());
        ws.watch_health.note_drift();
        assert!(ws.index_status(IndexStatusParams {}).expect("status").watch_degraded);
        assert_eq!(
            ws.watch_degraded_notice().map(|notice| notice.state),
            Some("watch_degraded".to_string())
        );
        ws.index_rescan(IndexRescanParams::default(), &mut Quiet, |_, _| {
            Ok(RescanStats::default())
        })
        .expect("rescan");
        assert!(!ws.index_status(IndexStatusParams {}).expect("status").watch_degraded);
    }

    /// `rescanning` and a progress block are claims that a scan is running: with no pass holding the
    /// workspace's rescan mark and no live scan breadcrumb, status carries neither.
    #[test]
    fn status_reports_rescanning_only_while_a_pass_holds_the_rescan_mark() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = unscanned_workspace(dir.path());
        let state = |ws: &Workspace| {
            let status = ws.index_status(IndexStatusParams {}).expect("status");
            (status.notice.map(|notice| notice.state), status.scan_progress)
        };

        let mark = ws.mark_rescan();
        assert_eq!(state(&ws).0, Some("rescanning".to_string()), "a pass holds the mark");

        drop(mark);
        let (notice, progress) = state(&ws);
        assert_ne!(notice.as_deref(), Some("rescanning"), "no pass holds the mark");
        assert_eq!(progress, None, "no scan runs, so there is nothing to report");
    }

    /// The byte-cap block is absent when no cap is set, so an uncapped report is unchanged
    /// (ADR-0061); with a cap it reports the measured bytes, the cap and whether it is exceeded.
    #[test]
    fn workspace_cap_status_is_absent_without_a_cap_and_names_the_cap_with_one() {
        use crate::store_gc_workspace_cap::WorkspaceCaps;

        let dir = tempfile::tempdir().expect("tempdir");
        let cache = dir.path().join("workspace");
        std::fs::create_dir_all(cache.join(crate::store::VIEWS_DIR).join("working")).expect("views");
        std::fs::write(
            cache
                .join(crate::store::VIEWS_DIR)
                .join("working")
                .join("index.msgpack"),
            vec![1u8; 4096],
        )
        .expect("index");

        assert_eq!(workspace_cap_status_with(&cache, WorkspaceCaps::NONE), None);

        let caps = WorkspaceCaps {
            index_bytes: Some(2048),
            vector_bytes: Some(4096),
        };
        let status = workspace_cap_status_with(&cache, caps).expect("a cap is reported");
        assert!(status.index_bytes >= 4096, "{status:?}");
        assert_eq!(status.index_cap_bytes, Some(2048));
        assert_eq!(status.vector_cap_bytes, Some(4096));
        assert!(status.over_cap, "4096 index bytes are past a 2048-byte cap");
    }

    #[test]
    fn partial_scan_status_counts_the_files_a_cut_scan_left_out() {
        let sidecar = crate::store::StatusSidecar {
            schema_ver: crate::store::STATUS_SIDECAR_SCHEMA_VER,
            file_count: 2,
            blob_count: 2,
            scanned_unix: 0,
            resolve_complete: false,
            partial: true,
            partial_reason: Some("workspace index cap of 6144 bytes".to_string()),
            progress_done: Some(2),
            progress_total: Some(5),
            resolution_degraded: None,
        };
        let status = partial_scan_status(Some(&sidecar)).expect("a partial scan is reported");
        assert_eq!(status.done, 2);
        assert_eq!(status.total, 5);
        assert_eq!(status.omitted, 3, "the files left out of the code map");
        assert!(status.reason.contains("workspace index cap"));

        let complete = crate::store::StatusSidecar {
            partial: false,
            resolve_complete: true,
            ..sidecar
        };
        assert_eq!(partial_scan_status(Some(&complete)), None);
        assert_eq!(partial_scan_status(None), None);
    }
}
