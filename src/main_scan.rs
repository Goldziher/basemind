//! `basemind scan`: index the working tree, the git staging area or one revision, and report it as
//! lines on stdout or, with `--json`, as the response `index_rescan` gives. `basemind rescan`
//! (`main_rescan`) reports the same way through [`ScanOutput`].

use super::*;

/// How `scan` and `rescan` report: a line per file and a summary on stdout, or with `--json`
/// nothing on stdout but one JSON object once the scan ends.
#[derive(Clone, Copy, Debug)]
pub(super) struct ScanOutput {
    pub(super) verbosity: Verbosity,
    pub(super) no_color: bool,
    pub(super) json: bool,
}

impl ScanOutput {
    /// Where the human lines go: stdout, or nowhere under `--json`.
    pub(super) fn human(self) -> Box<dyn std::io::Write> {
        if self.json {
            Box::new(std::io::sink())
        } else {
            Box::new(render::stdout(self.no_color))
        }
    }

    /// Run `scan` with an observer that prints each file's line, or under `--json` one that prints
    /// nothing.
    pub(super) fn observed<R>(self, scan: impl FnOnce(&mut dyn basemind::scanner::ScanObserver) -> R) -> R {
        if self.json {
            return scan(&mut basemind::scanner::NullObserver);
        }
        let mut observer = render::ScanLineObserver::new(self.no_color, self.verbosity);
        let report = scan(&mut observer);
        observer.finish();
        report
    }

    /// Report a finished scan of `root` begun at `started`: the summary lines on `out`, or the JSON
    /// answer on stdout. `embeddings` is what a working-tree scan left owed and where it went, and
    /// `history` the git-history build it handed to the background.
    pub(super) fn summary(
        self,
        out: &mut impl std::io::Write,
        root: &std::path::Path,
        report: &basemind::scanner::ScanReport,
        started: std::time::Instant,
        embeddings: Option<EmbeddingsHandOff>,
        history: Option<HistoryHandOff>,
    ) -> Result<()> {
        record_scan_metrics(report);
        if self.json {
            let mut value = basemind::cli::rescan::scan_json(report, started.elapsed(), root)?;
            insert_embeddings(&mut value, embeddings);
            insert_history(&mut value, history);
            return basemind::cli::render::render_json(&value, &mut std::io::stdout().lock());
        }
        render::render_summary(out, &report.stats, self.verbosity);
        render::render_resolution_degraded(out, report.resolution_degraded.as_ref(), self.verbosity);
        render::render_phase_timings(out, &report.phase_peaks, self.verbosity);
        render_embeddings(out, embeddings, self.verbosity);
        render_history(out, history, self.verbosity);
        Ok(())
    }

    /// Report a rescan of `root` that had nothing to do: the line on `out`, or under `--json` the
    /// answer `index_rescan` gives for that case.
    pub(super) fn nothing_to_rescan(
        self,
        out: &mut impl std::io::Write,
        root: &std::path::Path,
        started: std::time::Instant,
    ) -> Result<()> {
        if self.json {
            let value = basemind::cli::rescan::nothing_to_rescan_json(started.elapsed(), root)?;
            return basemind::cli::render::render_json(&value, &mut std::io::stdout().lock());
        }
        let _ = writeln!(
            out,
            "rescan: nothing to do, the named paths are not on disk and not indexed"
        );
        Ok(())
    }

    /// Report the counts the daemon returned for a forwarded `scan` or `rescan` (`what`) of `root`:
    /// the summary line on `out`, or the JSON answer on stdout. `embeddings` as for
    /// [`summary`](Self::summary).
    #[cfg(all(feature = "comms", any(unix, windows)))]
    pub(super) fn forwarded(
        self,
        out: &mut impl std::io::Write,
        what: &str,
        root: &std::path::Path,
        report: &basemind::cli::rescan::RescanReport,
        embeddings: Option<EmbeddingsHandOff>,
    ) -> Result<()> {
        if self.json {
            let mut value = basemind::cli::rescan::forwarded_json(report, root)?;
            insert_embeddings(&mut value, embeddings);
            return basemind::cli::render::render_json(&value, &mut std::io::stdout().lock());
        }
        super::main_rescan::print_forwarded(out, what, report);
        render_embeddings(out, embeddings, self.verbosity);
        Ok(())
    }
}

/// Report a finished scan's phase times and file counts to the metrics facade.
fn record_scan_metrics(report: &basemind::scanner::ScanReport) {
    for peak in &report.phase_peaks {
        basemind::metrics::record_scan_phase(peak.phase, std::time::Duration::from_millis(peak.millis));
    }
    let stats = &report.stats;
    basemind::metrics::record_scan_counts(
        stats.scanned,
        stats.skipped_unchanged,
        stats.updated,
        stats.read_failed + stats.extract_failed,
    );
}

/// What a working-tree scan left owed for the embedding pass, and where it was handed.
pub(super) type EmbeddingsHandOff = (
    basemind::cli::embed_worker::Pending,
    basemind::cli::embed_worker::Background,
);

/// Add the `embeddings` object to a scan's JSON answer when the scan left vectors owed; with none
/// owed the answer stays exactly the `index_rescan` response.
fn insert_embeddings(value: &mut serde_json::Value, embeddings: Option<EmbeddingsHandOff>) {
    let owed = embeddings.filter(|(pending, _)| pending.any());
    if let (Some((pending, background)), Some(object)) = (owed, value.as_object_mut()) {
        object.insert(
            "embeddings".to_string(),
            basemind::cli::embed_worker::json(pending, background),
        );
    }
}

/// The `embeddings: pending …` line, unless nothing is owed or `--quiet` is set.
fn render_embeddings(out: &mut impl std::io::Write, embeddings: Option<EmbeddingsHandOff>, verbosity: Verbosity) {
    let line =
        embeddings.and_then(|(pending, background)| basemind::cli::embed_worker::summary_line(pending, background));
    if let Some(line) = line.filter(|_| !matches!(verbosity, Verbosity::Quiet)) {
        let _ = writeln!(out, "{line}");
    }
}

/// A git-history build of this many commits a working-tree scan handed to the background worker,
/// and the worker that takes it.
pub(super) type HistoryHandOff = (usize, basemind::cli::embed_worker::Background);

/// Add the `git_history` object to a scan's JSON answer when the scan handed a build off; with
/// none the answer stays exactly the `index_rescan` response.
fn insert_history(value: &mut serde_json::Value, history: Option<HistoryHandOff>) {
    if let (Some((commits, background)), Some(object)) = (history, value.as_object_mut()) {
        object.insert(
            "git_history".to_string(),
            basemind::cli::embed_worker::history::json(commits, background),
        );
    }
}

/// The `git-history: building in the background …` line, unless no build was handed off or
/// `--quiet` is set.
fn render_history(out: &mut impl std::io::Write, history: Option<HistoryHandOff>, verbosity: Verbosity) {
    if let Some((commits, background)) = history.filter(|_| !matches!(verbosity, Verbosity::Quiet)) {
        let _ = writeln!(
            out,
            "{}",
            basemind::cli::embed_worker::history::summary_line(commits, background)
        );
    }
}

/// Hand what the working-tree scan of `root` left owed to the background worker: the vectors, and
/// a git-history build when `history_owed`.
pub(super) fn hand_off_embeddings(
    root: &std::path::Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    store: &Store,
    config: &Config,
    history_owed: bool,
) -> EmbeddingsHandOff {
    let pending = basemind::cli::embed_worker::Pending::of(store, config);
    (
        pending,
        basemind::cli::embed_worker::start_with_ids(root, workspace_id, group_id, pending.any() || history_owed),
    )
}

/// The repo-global git-history index a scan of a workspace keeps, open, and the repository it
/// indexes.
pub(super) struct HistorySync {
    index: basemind::git_history::GitHistoryIndex,
    repo: basemind::git::Repo,
    basemind_dir: std::path::PathBuf,
}

impl HistorySync {
    /// Open the git-history index of `root` for the sync after a scan, emptied first when
    /// `force_rebuild`. `None` when the CLI or the configuration turns the index off, `root` is no
    /// git repository, or the index cannot be opened.
    pub(super) fn open(root: &std::path::Path, cli_enabled: bool, force_rebuild: bool) -> Option<Self> {
        if !cli_enabled || !basemind::git_history::index_enabled() {
            return None;
        }
        let repo = basemind::git::Repo::discover(root).ok()?;
        let basemind_dir = basemind::git_history::shared_history_basemind_dir(root);
        let index = basemind::git_history::GitHistoryIndex::open(&basemind_dir)
            .inspect_err(|error| tracing::warn!(?error, "git-history index unavailable; skipping"))
            .ok()?;
        if force_rebuild && let Err(error) = index.clear() {
            tracing::warn!(?error, "git-history index clear failed");
        }
        Some(Self {
            index,
            repo,
            basemind_dir,
        })
    }

    /// Record a from-scratch build as owed to the background worker, and return the commits it
    /// stores, when the sync owes one and the worker may run. `None` leaves the sync to [`run`](Self::run).
    pub(super) fn defer(&self) -> Option<usize> {
        if !basemind::cli::embed_worker::background_enabled() {
            return None;
        }
        let commits = basemind::cli::embed_worker::history::owed(&self.index, &self.repo)?;
        basemind::git_history::progress::record_owed(&self.basemind_dir, commits);
        Some(commits)
    }

    /// The hand-off of the build [`defer`](Self::defer) recorded, `None` (the record withdrawn)
    /// when no worker takes it.
    pub(super) fn handed_to(
        &self,
        commits: usize,
        background: basemind::cli::embed_worker::Background,
    ) -> Option<HistoryHandOff> {
        basemind::cli::embed_worker::history::taken(&self.basemind_dir, background).then_some((commits, background))
    }

    /// Sync the index with HEAD in this process, reporting the outcome on `out`.
    pub(super) fn run(self, out: &mut impl std::io::Write) {
        use basemind::git_history::builder::RebuildOutcome;
        let summary = match basemind::git_history::builder::sync(&self.index, &self.repo, &self.basemind_dir) {
            Ok(RebuildOutcome::Fresh) => "git-history index: up to date".to_string(),
            Ok(RebuildOutcome::Skipped { reason }) => format!("git-history index: not updated ({reason})"),
            Ok(RebuildOutcome::Incremental { added }) => format!("git-history index: +{added} commits"),
            Ok(RebuildOutcome::FullRebuild { reason, commits }) => {
                format!("git-history index: rebuilt {commits} commits ({reason})")
            }
            Err(error) => {
                tracing::warn!(?error, "git-history index sync failed");
                return;
            }
        };
        let _ = writeln!(out, "{summary}");
    }
}

/// Build / refresh the repo-global git-history index after a scan (a separate phase from the core
/// file scan). Best-effort: a non-git dir, a disabled toggle, or any failure leaves the index
/// untouched and the history tools fall back to the live walk — never fails the scan.
pub(super) fn sync_git_history_after_scan(
    root: &std::path::Path,
    cli_enabled: bool,
    force_rebuild: bool,
    out: &mut impl std::io::Write,
) {
    if let Some(history) = HistorySync::open(root, cli_enabled, force_rebuild) {
        history.run(out);
    }
}

/// The retrieval a CLI pass writes through: the host's store when an installed component owns the
/// workspace's vectors (ADR-0065), this build's otherwise.
pub(crate) fn store_retrieval(
    root: &std::path::Path,
    store: &basemind::store::Store,
) -> basemind::scan_retrieval::Retrieval {
    #[cfg(any(feature = "memory", feature = "documents", feature = "code-search"))]
    {
        basemind::retrieval_wiring::backend_for(root, &store.identity.group)
    }
    #[cfg(not(any(feature = "memory", feature = "documents", feature = "code-search")))]
    {
        let _ = (root, store);
        basemind::retrieval_wiring::backend()
    }
}

/// Run a full scan, reporting each file as `output` says as the scan absorbs it. `embed` says
/// whether the scan embeds as it goes or leaves the vectors to the background pass.
///
/// The observer owns its own stdout stream, so it never collides with the caller's `out` and the
/// CLI never holds a per-file result for the whole repo just to print one line each. The caller
/// renders the summary from `report.stats` afterwards.
pub(super) fn scan_streaming(
    output: ScanOutput,
    source: basemind::scanner::ScanSource,
    root: &std::path::Path,
    store: &mut Store,
    config: &basemind::config::Config,
    cancel: &basemind::scanner::ScanCancel,
    embed: basemind::scanner::EmbedMode,
) -> std::result::Result<basemind::scanner::ScanReport, basemind::scanner::ScanError> {
    // The pass releases the embedding engine it loaded when the scan ends, so the model is not held
    // through the git-history sync and until exit.
    #[cfg(feature = "intelligence")]
    let _embed_pass = basemind::embeddings::begin_embed_pass();
    // The store this pass writes through: the host's when an installed component owns the
    // workspace's vectors, this build's otherwise (ADR-0065). The CLI is a writer like the daemon,
    // and a pass that skipped this would fill a store the searches never read.
    let retrieval = store_retrieval(root, store);
    let report = output.observed(|observer| {
        basemind::scanner::scan_with_observer(root, store, config, source, embed, cancel, observer, retrieval)
    })?;
    basemind::metrics::record_store_size(&store.basemind_dir);
    Ok(report)
}

/// Turn an interrupted scan into the exit-`130` error after printing what did land. The scan stops
/// at a file boundary with its completed batches committed and the stale purge skipped, so the
/// index is consistent but incomplete — the message says to rerun.
/// Fail a scan whose `[components] on_missing = "fail"` signed up for a component that could not
/// answer. The pass committed what it could; the message names the fix.
pub(super) fn required_component(report: &basemind::scanner::ScanReport) -> Result<()> {
    match &report.component_failure {
        Some(reason) => Err(anyhow::anyhow!(
            "a required component could not answer resolution: {reason}. Apply that fix, or set \
             [components] on_missing = \"fallback\" to use the built-in engine"
        )),
        None => Ok(()),
    }
}

pub(super) fn interrupted(
    out: &mut impl std::io::Write,
    report: &basemind::scanner::ScanReport,
    verbosity: Verbosity,
    what: &str,
) -> Result<()> {
    render::render_summary(out, &report.stats, verbosity);
    render::render_resolution_degraded(out, report.resolution_degraded.as_ref(), verbosity);
    Err(basemind::cli::exit::CliExit::interrupted(format!(
        "{what} interrupted: files already indexed are committed and the index is consistent but incomplete; \
         rerun to finish"
    )))
}

/// The exit for a pass the operator's workspace index cap stopped (ADR-0061): the completed files
/// are kept and the next pass with a higher cap reuses them, so the message names the setting.
pub(super) fn capped(
    out: &mut impl std::io::Write,
    report: &basemind::scanner::ScanReport,
    verbosity: Verbosity,
) -> Result<()> {
    render::render_summary(out, &report.stats, verbosity);
    Err(basemind::cli::exit::CliExit::capped(
        "scan stopped at the workspace index byte cap: files already indexed are committed but the \
         index is incomplete; raise BASEMIND_WORKSPACE_MAX_INDEX_MB (or the cap in settings.toml) and rerun",
    ))
}

pub(super) fn cmd_scan(
    root: &std::path::Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    args: &ScanArgs,
    matches: &clap::ArgMatches,
    output: ScanOutput,
) -> Result<()> {
    // ~keep Installed first: from here on Ctrl-C asks the scan to stop cleanly instead of killing the process.
    let cancel = basemind::cli::interrupt::install();
    let started = std::time::Instant::now();
    let identity = super::resolve_identity(root, workspace_id, group_id)?;
    let cache_dir = basemind::store::workspace_cache_dir_of(&identity.workspace);
    let root = &guard_workspace_root(root, Some(&cache_dir))?;
    let verbosity = output.verbosity;
    let mut out = output.human();
    if args.external_indexes {
        let config = load_or_default_with(root, Some(args.documents.clone()))?;
        super::main_scan_external::run_external_indexers(&mut out, root, &config.code_intel.external_indexes)?;
    }
    #[cfg(all(feature = "comms", any(unix, windows)))]
    {
        let view_flag = if args.staged {
            Some("--staged")
        } else {
            args.rev.as_ref().map(|_| "--rev")
        };
        match view_flag {
            Some(flag) => main_scan_forward::refuse_view_scan_under_daemon(&identity, flag)?,
            None if main_scan_forward::forward_scan(
                root,
                workspace_id,
                group_id,
                args,
                matches,
                &cancel,
                output,
                &identity,
            )? =>
            {
                return Ok(());
            }
            None => {}
        }
    }
    #[cfg(not(all(feature = "comms", any(unix, windows))))]
    let _ = matches;
    bootstrap_grammars(&mut out, verbosity)?;
    let config = load_or_default_with(root, Some(args.documents.clone()))?;
    #[cfg(feature = "intelligence")]
    bound_scan_ort_threads(&config);

    if args.staged {
        let repo = std::sync::Arc::new(
            basemind::git::Repo::discover(root).context("`--staged` requires being inside a git repository")?,
        );
        let mut store = open_store_for_write(
            root,
            &identity,
            basemind::store::VIEW_STAGED,
            "staged",
            LockHolder::Scan,
        )?;
        render::render_scan_header(&mut out, "staged index", verbosity);
        let report = scan_streaming(
            output,
            basemind::scanner::ScanSource::Staged(repo.clone()),
            root,
            &mut store,
            &config,
            &cancel,
            basemind::scanner::EmbedMode::Inline,
        )
        .context("scan staged")?;
        if report.cancelled {
            return interrupted(&mut out, &report, verbosity, "scan --staged");
        }
        if report.cap_hit {
            return capped(&mut out, &report, verbosity);
        }
        return output.summary(&mut out, root, &report, started, None, None);
    }
    if let Some(rev_spec) = &args.rev {
        let repo = basemind::git::Repo::discover(root).context("`--rev` requires being inside a git repository")?;
        let sha = repo.resolve_rev(rev_spec).context("resolve rev")?;
        let short = &sha[..7.min(sha.len())];
        let view = basemind::store::view_name_for_rev(short);
        let mut store =
            Store::open_revision_with_lock(root, &view, identity, basemind::store::SharedLock::default(), &sha)
                .map_err(|err| writer_open_error(err, "rev"))?;
        render::render_scan_header(&mut out, &format!("rev {short}"), verbosity);
        let report = scan_streaming(
            output,
            basemind::scanner::ScanSource::Rev {
                repo: std::sync::Arc::new(repo),
                sha: sha.clone(),
            },
            root,
            &mut store,
            &config,
            &cancel,
            basemind::scanner::EmbedMode::Inline,
        )
        .context("scan rev")?;
        if report.cancelled {
            return interrupted(&mut out, &report, verbosity, "scan --rev");
        }
        if report.cap_hit {
            return capped(&mut out, &report, verbosity);
        }
        return output.summary(&mut out, root, &report, started, None, None);
    }

    if let Some(notice) = writer_collision_notice(&identity) {
        return Err(basemind::cli::exit::CliExit::busy(notice));
    }
    let mut store = open_store_for_write(root, &identity, basemind::store::VIEW_WORKING, "scan", LockHolder::Scan)?;
    // The working tree is scanned without embedding: the code map, the documents' text and the
    // keyword lane are written without the model, and the vectors are paid by the background pass
    // the scan hands off to below (`basemind::cli::embed_worker`).
    let report = scan_streaming(
        output,
        basemind::scanner::ScanSource::WorkingTree,
        root,
        &mut store,
        &config,
        &cancel,
        basemind::scanner::EmbedMode::Deferred,
    )
    .context("scan")?;
    if report.cancelled {
        return interrupted(&mut out, &report, verbosity, "scan");
    }
    if report.cap_hit {
        return capped(&mut out, &report, verbosity);
    }
    required_component(&report)?;
    // A from-scratch git-history build is minutes on a deep history: it goes to the background
    // worker with the vectors, and only an append runs before the scan returns.
    let history = HistorySync::open(root, !args.no_git_history, args.rebuild_git_history);
    let deferred = history.as_ref().and_then(HistorySync::defer);
    // Started while this process still holds the store lock: the worker waits for it to go.
    let embeddings = hand_off_embeddings(root, workspace_id, group_id, &store, &config, deferred.is_some());
    let history_hand_off = history
        .as_ref()
        .zip(deferred)
        .and_then(|(history, commits)| history.handed_to(commits, embeddings.1));
    // A failed write of the summary (stdout closed under `--json`) must not skip the maintenance
    // below, which the index just written is owed; it is returned once that has run.
    let summary = output.summary(&mut out, root, &report, started, Some(embeddings), history_hand_off);
    render::render_deps_unavailable(&mut out, &report.deps_unavailable, verbosity);
    // This process exits next: flushed, the rows open as tables instead of a journal the next
    // writer (usually the daemon) replays into memtables and holds in its heap until they fill.
    if let Some(db) = store.index_db.as_ref() {
        db.reclaim_journal();
    }
    reclaim_after_scan(&mut out, &report.stats, std::mem::take(&mut store.reset_stale_schema));
    // Handed off, the index is closed here so the worker can open it once this process lets go of
    // the store lock.
    if let Some(history) = history.filter(|_| history_hand_off.is_none()) {
        history.run(&mut out);
    }
    summary
}

/// Give a one-shot scan's ONNX sessions the cores of its scan pool (`[resources] scan_threads`, else
/// rayon's default), unless `[resources] embed_threads` names a count; see
/// [`basemind::embeddings::ort_intra_threads`].
#[cfg(feature = "intelligence")]
fn bound_scan_ort_threads(config: &basemind::config::Config) {
    let resources = &config.resources;
    let cores = match resources.scan_threads {
        0 => rayon::current_num_threads(),
        n => n,
    };
    let threads = basemind::embeddings::ort_intra_threads(
        basemind::embeddings::EmbedProcess::OneShotScan,
        resources.effective_embed_threads(config.documents.embed_max_threads),
        cores,
    );
    tracing::debug!(threads, cores, "ONNX intra-op threads for this scan");
    basemind::embeddings::bound_ort_memory(threads);
}

/// Reap what a migrating, re-extracting or schema-resetting pass orphaned. Gated on the pass having displaced anything,
/// so an ordinary no-op or edit-only scan never pays for the cross-workspace reference count.
pub(super) fn reclaim_after_scan(
    out: &mut impl std::io::Write,
    stats: &basemind::scanner::ScanStats,
    schema_reset: bool,
) {
    if !stats.displaced_artifacts() && !schema_reset {
        return;
    }
    match basemind::store_gc::reclaim_displaced_blobs(&basemind::data_root::DataRoot::current()) {
        Ok(report) => render::render_cleanup(out, &report),
        Err(error) => tracing::warn!(%error, "post-scan blob cleanup failed; the daemon's next sweep will retry"),
    }
}

#[cfg(test)]
mod required_component_tests {
    use super::required_component;

    #[test]
    fn a_required_component_failure_names_its_reason_and_the_opt_out() {
        let report = basemind::scanner::ScanReport {
            component_failure: Some(
                "component `resolver-python` is not installed; run `basemind component install resolver-python`"
                    .to_owned(),
            ),
            ..Default::default()
        };
        let message = required_component(&report)
            .expect_err("a required component failed")
            .to_string();
        assert!(message.contains("`resolver-python`"), "{message}");
        assert!(
            message.contains("basemind component install resolver-python"),
            "{message}"
        );
        assert!(message.contains("on_missing = \"fallback\""), "{message}");
    }

    #[test]
    fn a_scan_without_a_component_failure_passes() {
        assert!(required_component(&basemind::scanner::ScanReport::default()).is_ok());
    }
}
