//! `basemind scan` next to a running daemon (ADR-0024 rule 5): the daemon is the workspace's writer,
//! so a working-tree scan is handed to it as a full `Rescan` instead of colliding with its lock.
//!
//! The scan is forwarded when this generation's daemon answers and the workspace writer lock is
//! free (the daemon can host it) or held by that daemon. Nothing here starts a daemon. With no
//! daemon, or a lock held by any other process, the direct scan runs as before and reports the
//! holder. A flag the `Rescan` request cannot carry is refused rather than dropped.

use super::*;

/// `scan` flags the forwarded request honours. `--no-git-history` is honoured by not asking the
/// daemon to sync the history index afterwards; the rest are global flags no scan forwards.
const FORWARDED_OR_GLOBAL: [&str; 9] = [
    "no_git_history",
    "root",
    "quiet",
    "verbose",
    "no_color",
    "json",
    "view",
    "workspace_id",
    "group_id",
];

/// The `scan` flags set on the command line that a forwarded scan cannot honour, as `--name`, and
/// the environment variables standing in for such flags.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Unforwardable {
    pub(super) flags: Vec<String>,
    pub(super) env: Vec<String>,
}

/// Sort the `scan` arguments the user set into the [`Unforwardable`] ones, by where each value came
/// from. A default is not a choice, and a `BASEMIND_DOCUMENTS_*` / `BASEMIND_LLM_*` variable is
/// reported apart because the daemon reads its own environment, not this shell's.
pub(super) fn unforwardable(matches: &clap::ArgMatches) -> Unforwardable {
    let command = Cli::command();
    let Some(scan) = command.find_subcommand("scan") else {
        return Unforwardable::default();
    };
    let mut found = Unforwardable::default();
    for arg in scan.get_arguments() {
        let id = arg.get_id().as_str();
        if FORWARDED_OR_GLOBAL.contains(&id) {
            continue;
        }
        match matches.value_source(id) {
            Some(clap::parser::ValueSource::CommandLine) => {
                found.flags.push(format!("--{}", arg.get_long().unwrap_or(id)));
            }
            Some(clap::parser::ValueSource::EnvVariable) => {
                if let Some(name) = arg.get_env() {
                    found.env.push(name.to_string_lossy().into_owned());
                }
            }
            _ => {}
        }
    }
    found
}

/// The message refusing a forwarded scan the user gave flags it cannot carry.
fn refusal(pid: u32, flags: &[String]) -> String {
    format!(
        "the basemind daemon (pid {pid}) is running, so `basemind scan` is forwarded to it, and the \
         forwarded scan cannot apply {}. Drop {}, put document options in basemind.toml, or stop the daemon \
         (`basemind comms stop`) and scan directly.",
        flags.join(", "),
        if flags.len() == 1 { "it" } else { "them" }
    )
}

/// What a `scan` does about this generation's daemon.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub(super) enum Route {
    /// No daemon of this generation can take the scan: scan directly.
    Direct,
    /// The daemon at `pid` hosts the workspace, or can: it holds the writer lock (`holds_lock`) or
    /// the lock is free.
    Daemon {
        client: Box<basemind::comms::client::CommsClient>,
        pid: u32,
        holds_lock: bool,
    },
}

/// Find out whether this generation's daemon can take a scan of `root`. Never starts a daemon,
/// never takes over one, and never fails: a daemon that cannot be reached or asked is no daemon.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub(super) async fn route(identity: &basemind::workspace_id::StoreIdentity) -> Route {
    use basemind::comms::client::{ClientHello, CommsClient};

    if !basemind::cli::rescan::daemon_is_up() {
        return Route::Direct;
    }
    let Ok(paths) = basemind::comms::singleton::resolve_paths() else {
        return Route::Direct;
    };
    let connected = CommsClient::connect_with_respawn(&paths, ClientHello::anonymous(), |_| {
        Err(std::io::Error::other("a scan does not start a daemon"))
    })
    .await;
    let mut client = match connected {
        Ok(client) => client,
        Err(error) => {
            tracing::debug!(%error, "scan: the daemon did not take a connection; scanning directly");
            return Route::Direct;
        }
    };
    let pid = match client.status().await {
        Ok(status) if !shares_release_minor(&status.version, env!("CARGO_PKG_VERSION")) => {
            tracing::debug!(
                daemon_version = %status.version,
                "scan: the daemon is of another release minor and writes another index; scanning directly"
            );
            return Route::Direct;
        }
        Ok(status) => status.pid,
        Err(error) => {
            tracing::debug!(%error, "scan: the daemon did not report its pid; scanning directly");
            return Route::Direct;
        }
    };
    let holds_lock = match identify_writer(&basemind::store::workspace_cache_dir_of(&identity.workspace)).await {
        basemind::store::WriterProbe::Free => false,
        basemind::store::WriterProbe::Held { holder: Some(meta) } if meta.pid == pid => true,
        basemind::store::WriterProbe::Held { .. } => return Route::Direct,
    };
    Route::Daemon {
        client: Box::new(client),
        pid,
        holds_lock,
    }
}

/// Whether two package versions name the same release minor (`MAJOR.MINOR`). Each release minor
/// keeps its index in a directory of its own, so a daemon of another one is not this build's
/// writer: a scan handed to it would land in an index this build never reads.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn shares_release_minor(daemon: &str, ours: &str) -> bool {
    fn minor(version: &str) -> Option<(&str, &str)> {
        let mut parts = version.split('.');
        Some((parts.next()?, parts.next()?))
    }
    minor(daemon).is_some() && minor(daemon) == minor(ours)
}

/// How long [`identify_writer`] waits for a lock holder to name itself.
#[cfg(all(feature = "comms", any(unix, windows)))]
const HOLDER_META_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Probe the writer lock of `basemind_dir`, waiting up to [`HOLDER_META_WAIT`] for a holder that
/// has not named itself yet. A writer wins the lock first and then writes the `.lock.meta` sidecar,
/// so a probe in between finds the lock held by nobody in particular; on a loaded machine that
/// window is long enough to mistake the daemon starting a rescan for a foreign writer.
#[cfg(all(feature = "comms", any(unix, windows)))]
async fn identify_writer(basemind_dir: &std::path::Path) -> basemind::store::WriterProbe {
    let deadline = tokio::time::Instant::now() + HOLDER_META_WAIT;
    loop {
        let probe = basemind::store::probe_writer_lock(basemind_dir);
        if !matches!(probe, basemind::store::WriterProbe::Held { holder: None })
            || tokio::time::Instant::now() >= deadline
        {
            return probe;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Refuse `--staged` / `--rev` (`flag`) while this generation's daemon holds the workspace: those
/// views are written under the same lock, and the daemon scans the working tree only.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub(super) fn refuse_view_scan_under_daemon(
    identity: &basemind::workspace_id::StoreIdentity,
    flag: &str,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    if let Route::Daemon {
        pid, holds_lock: true, ..
    } = runtime.block_on(route(identity))
    {
        return Err(basemind::cli::exit::CliExit::busy(format!(
            "the basemind daemon (pid {pid}) holds this workspace's index, and `{flag}` cannot be forwarded to it: \
             the daemon scans the working tree only. Stop the daemon (`basemind comms stop`) and rerun."
        )));
    }
    Ok(())
}

/// Forward a working-tree scan to the daemon when [`route`] finds one, reporting its counts as
/// `output` says. `Ok(false)` means scan directly. Exit codes: `2` for a flag the daemon cannot
/// apply, `3` when the daemon is stopping, `130` on Ctrl-C (the daemon finishes the scan it was
/// given), `1` for a failed scan.
#[cfg(all(feature = "comms", any(unix, windows)))]
#[allow(
    clippy::too_many_arguments,
    reason = "the forwarded scan's inputs: root, the caller's ids, its flags and the routing identity"
)]
pub(super) fn forward_scan(
    root: &std::path::Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    args: &ScanArgs,
    matches: &clap::ArgMatches,
    cancel: &basemind::scanner::ScanCancel,
    output: ScanOutput,
    identity: &basemind::workspace_id::StoreIdentity,
) -> Result<bool> {
    use std::io::Write as _;

    use basemind::git_history::proto::{GitHistoryOp, GitHistoryReply};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    let span = basemind::spans::op_in_view_of("scan_forward", &identity.workspace, basemind::store::VIEW_WORKING);
    let forwarded = async {
        let Route::Daemon { mut client, pid, .. } = route(identity).await else {
            return Ok(false);
        };
        let unforwardable = unforwardable(matches);
        if !unforwardable.flags.is_empty() {
            return Err(basemind::cli::exit::CliExit::usage(refusal(pid, &unforwardable.flags)));
        }
        if !unforwardable.env.is_empty() {
            tracing::warn!(
                vars = %unforwardable.env.join(", "),
                "scan is forwarded to the daemon, which reads its own environment and basemind.toml, not these"
            );
        }
        // Without embedding, as a direct scan: the vectors are the background pass's, handed to
        // the daemon below.
        let report = tokio::select! {
            report = client.rescan_as_identity(
                root.to_path_buf(),
                workspace_id.map(str::to_string),
                group_id.map(str::to_string),
                None,
                true,
                false,
                true,
            ) => report,
            () = until_cancelled(cancel) => {
                return Err(basemind::cli::exit::CliExit::interrupted(
                    "scan interrupted: the daemon finishes the scan it was given in the background",
                ));
            }
        }
        .map_err(|error| forwarded_failure(pid, error))?;
        let mut out = output.human();
        output.forwarded(
            &mut out,
            "scan",
            root,
            &report,
            Some(daemon_hand_off(root, workspace_id, group_id, args, identity)),
        )?;
        if !args.no_git_history && basemind::git_history::index_enabled() && basemind::git::Repo::discover(root).is_ok()
        {
            match client.git_history(root.to_path_buf(), GitHistoryOp::Sync).await {
                Ok(GitHistoryReply::Synced(outcome)) => {
                    let _ = writeln!(out, "git-history index: {}", synced(&outcome));
                }
                Ok(_) => tracing::warn!("git-history sync: unexpected daemon reply"),
                Err(error) => tracing::warn!(%error, "git-history sync via the daemon failed"),
            }
        }
        Ok(true)
    };
    runtime.block_on(tracing::Instrument::instrument(forwarded, span))
}

/// Hand what the daemon's scan of `root` left owed to the background worker, which forwards the
/// embedding pass to the daemon. The daemon writes the store, so the embed policy is read from the
/// file map without opening the index.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn daemon_hand_off(
    root: &std::path::Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    args: &ScanArgs,
    identity: &basemind::workspace_id::StoreIdentity,
) -> super::main_scan::EmbeddingsHandOff {
    let config = load_or_default_with(root, Some(args.documents.clone()))
        .unwrap_or_else(|_| basemind::config::default_for_root(root));
    let cache_dir = basemind::store::workspace_cache_dir_of(&identity.workspace);
    let pending =
        match Store::open_read_only_no_index_with_identity(root, basemind::store::VIEW_WORKING, identity.clone()) {
            Ok(store) => basemind::cli::embed_worker::Pending::of(&store, &config),
            Err(error) => {
                tracing::debug!(%error, "scan: the file map is unreadable; the embed policy is taken as unchanged");
                basemind::cli::embed_worker::Pending {
                    documents: basemind::embed_progress::read(&cache_dir)
                        .map_or(0, |record| record.total.saturating_sub(record.done)),
                    ..basemind::cli::embed_worker::Pending::default()
                }
            }
        };
    (
        pending,
        basemind::cli::embed_worker::hand_off_with_ids(root, workspace_id, group_id, pending),
    )
}

/// Resolve once `cancel` trips (Ctrl-C).
#[cfg(all(feature = "comms", any(unix, windows)))]
async fn until_cancelled(cancel: &basemind::scanner::ScanCancel) {
    while !cancel.is_cancelled() {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// The CLI error for a forwarded scan the daemon did not complete. A daemon that is draining
/// refused or cut the scan short; that is a retry, not a failure.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn forwarded_failure(pid: u32, error: basemind::comms::client::CommsClientError) -> anyhow::Error {
    use basemind::comms::client::CommsClientError;

    match error {
        CommsClientError::Broker { code, message } if code == "rescan_draining" || code == "rescan_cancelled" => {
            basemind::cli::exit::CliExit::busy(format!(
                "the basemind daemon (pid {pid}) is stopping and did not complete the scan ({message}); rerun \
                 `basemind scan`"
            ))
        }
        other => anyhow::anyhow!("daemon scan failed: {other}"),
    }
}

/// The summary line for a history sync, worded as the direct scan words it.
#[cfg(all(feature = "comms", any(unix, windows)))]
fn synced(outcome: &basemind::git_history::proto::SyncOutcome) -> String {
    use basemind::git_history::proto::SyncOutcome;

    match outcome {
        SyncOutcome::Fresh => "up to date".to_string(),
        SyncOutcome::Incremental { added } => format!("+{added} commits"),
        SyncOutcome::FullRebuild { reason, commits } => format!("rebuilt {commits} commits ({reason})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_matches(argv: &[&str]) -> clap::ArgMatches {
        let matches = Cli::command()
            .try_get_matches_from(argv.iter().copied())
            .expect("parse");
        matches.subcommand_matches("scan").expect("scan").clone()
    }

    #[cfg(all(feature = "comms", any(unix, windows)))]
    #[test]
    fn a_daemon_shares_this_builds_index_only_within_one_release_minor() {
        for (daemon, ours, expected) in [
            ("0.35.0", "0.35.2", true),
            ("0.35.0-rc.1", "0.35.0", true),
            ("0.34.0", "0.35.0", false),
            ("1.35.0", "0.35.0", false),
            ("", "0.35.0", false),
            ("garbage", "garbage", false),
        ] {
            assert_eq!(shares_release_minor(daemon, ours), expected, "{daemon} against {ours}");
        }
    }

    #[test]
    fn only_flags_given_on_the_command_line_that_a_rescan_cannot_carry_are_unforwardable() {
        let plain = scan_matches(&["basemind", "--quiet", "scan", "--no-git-history"]);
        assert_eq!(unforwardable(&plain).flags, Vec::<String>::new());

        let given = scan_matches(&[
            "basemind",
            "scan",
            "--rebuild-git-history",
            "--documents-enabled",
            "false",
        ]);
        assert_eq!(
            unforwardable(&given).flags,
            ["--rebuild-git-history", "--documents-enabled"]
        );
    }

    #[test]
    fn the_refusal_names_every_flag_and_the_way_out() {
        let message = refusal(7, &["--rebuild-git-history".to_string()]);
        assert!(message.contains("pid 7"), "{message}");
        assert!(message.contains("--rebuild-git-history"), "{message}");
        assert!(message.contains("basemind comms stop"), "{message}");
    }

    /// Hold the writer lock of `dir` the way a writer does, before it names itself.
    #[cfg(all(feature = "comms", any(unix, windows)))]
    fn hold_writer_lock(dir: &std::path::Path) -> std::fs::File {
        use fs2::FileExt;

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(basemind::store::LOCK_FILE))
            .expect("lock file");
        lock.try_lock_exclusive().expect("lock");
        lock
    }

    #[cfg(all(feature = "comms", any(unix, windows)))]
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[cfg(all(feature = "comms", any(unix, windows)))]
    #[test]
    fn a_holder_that_names_itself_after_winning_the_lock_is_identified() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _lock = hold_writer_lock(dir.path());
        let meta = dir.path().join(basemind::store::LOCK_META_FILE);
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            std::fs::write(meta, br#"{"command":"basemind rescan","pid":4242,"acquired_unix":0}"#).expect("meta");
        });
        let probe = block_on(identify_writer(dir.path()));
        writer.join().expect("writer");
        assert!(
            matches!(&probe, basemind::store::WriterProbe::Held { holder: Some(meta) } if meta.pid == 4242),
            "{probe:?}"
        );
    }

    #[cfg(all(feature = "comms", any(unix, windows)))]
    #[test]
    fn a_holder_that_never_names_itself_stays_unidentified() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _lock = hold_writer_lock(dir.path());
        let started = std::time::Instant::now();
        let probe = block_on(identify_writer(dir.path()));
        assert!(
            matches!(probe, basemind::store::WriterProbe::Held { holder: None }),
            "{probe:?}"
        );
        assert!(started.elapsed() >= HOLDER_META_WAIT);
    }
}
