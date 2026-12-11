//! `basemind comms stop` and `comms stop --all`: ask a daemon to stop, wait for it to go, and
//! reclaim its generation if it has stopped answering.
//!
//! Both commands end in [`singleton::reclaim_holder`], the same steps a takeover uses, so a daemon
//! is only ever signalled after the exit window, after it was asked once more and stayed silent,
//! and only as the process its generation's `daemon.pid` names at that moment.

use std::time::Duration;

use anyhow::{Context, Result};
use basemind::comms::client::{ClientHello, CommsClient, CommsClientError};
use basemind::comms::singleton::{
    self, CommsPaths, Liveness, ReclaimRules, Reclaimed, StopOutcome, foreign_daemon_message,
};
use basemind::daemon_lock::{self, DaemonKind, DaemonRecord};

/// Hard bound on the `Stop` RPC itself — connect plus request. A daemon wedged before its accept
/// loop never completes the connect, which used to hang `basemind comms stop` indefinitely: the
/// documented recovery path blocked on the very daemon it was meant to reclaim.
const STOP_RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a daemon has to leave after a `Stop` before it is asked again. Generous relative to a
/// drain that is actually progressing (the daemon's own drain grace is 10s), so a busy-but-healthy
/// daemon is never signalled out from under an in-flight request.
const STOP_GRACE: Duration = Duration::from_secs(12);
/// How long the `Stop` sent after [`STOP_GRACE`] waits for an answer: longer than a liveness
/// probe, because a daemon still serving can be slow and must not be taken for a silent one.
const STOP_REPROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a silent daemon gets on SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(3);

/// What the first `Stop` established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    /// The daemon took the request.
    Accepted,
    /// Nothing answered in time.
    Unanswered,
}

impl Asked {
    fn rules(self) -> ReclaimRules {
        ReclaimRules {
            exit: STOP_GRACE,
            term_grace: TERM_GRACE,
            probe_timeout: STOP_REPROBE_TIMEOUT,
        }
    }
}

/// What a stop that could not be delivered means: a record of another pid namespace or machine
/// names why, and any other error is passed through. The message itself lives in the library so
/// the auto-spawn refusal names the same reason.
///
/// A stop is always attempted before this is reported: a Unix socket at
/// `<comms dir>/g1/comms.sock` is not scoped to a network namespace, so a daemon sharing the comms
/// directory on this kernel can be asked to stop even when its pid is invisible here.
fn stop_failure(paths: &CommsPaths, error: anyhow::Error) -> anyhow::Error {
    stop_failure_judged(
        paths,
        error,
        basemind::boot_identity::host().as_deref(),
        basemind::boot_identity::namespace(),
    )
}

/// [`stop_failure`] judged with the reader's host and namespace made explicit so a test can reach
/// both foreign paths.
fn stop_failure_judged(
    paths: &CommsPaths,
    error: anyhow::Error,
    this_host: Option<&str>,
    this_namespace: Option<u64>,
) -> anyhow::Error {
    match daemon_lock::recorded_daemon(&paths.comms_dir) {
        Some(record) if record.is_foreign_with(this_host, this_namespace) => {
            anyhow::anyhow!("stop: {}", foreign_daemon_message(&paths.comms_dir, record.pid))
        }
        _ => error,
    }
}

/// `basemind comms stop`: stop this comms directory's daemon.
pub(crate) fn cmd_comms_stop(json: bool) -> Result<()> {
    let paths = singleton::resolve_paths().context("resolve comms paths")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    let (asked, reclaimed) = runtime.block_on(async {
        let asked = ask_to_stop(&paths).await.map_err(|error| stop_failure(&paths, error))?;
        anyhow::Ok((asked, singleton::reclaim_holder(&paths, None, asked.rules()).await))
    })?;
    let forced = match reclaimed {
        Reclaimed::Gone { forced } => forced,
        left => anyhow::bail!("stop: {}", why_left_running(&paths, &left)),
    };
    let accepted = asked == Asked::Accepted;
    let workers = stop_embed_workers();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "stopped": accepted,
                "force_terminated": u8::from(forced),
                "embed_workers_terminated": workers,
            })
        );
    } else if forced {
        println!("comms daemon did not answer; terminated it by pid");
    } else if accepted {
        println!("comms daemon stopping");
    } else {
        println!("no live comms daemon for {}", paths.comms_dir.display());
    }
    Ok(())
}

/// Terminate the embedding workers of this data home, which a daemon's stop leaves running: each is
/// detached, so nothing else ends it. Only a pid recorded by the holder of a live worker lock is
/// signalled, and the forced kill is sent only while that lock is still held under the same pid.
/// Returns how many are gone.
fn stop_embed_workers() -> usize {
    let workspaces = basemind::data_root::DataRoot::current().workspaces_dir();
    basemind::cli::embed_worker::running_worker_pids(&workspaces)
        .into_iter()
        .filter(|pid| {
            singleton::force_terminate(*pid, TERM_GRACE, &|| {
                basemind::cli::embed_worker::running_worker_pids(&workspaces).contains(pid)
            })
        })
        .count()
}

/// Send the first `Stop`, through a full client so that a healthy daemon sees an ordinary request.
///
/// The whole RPC is bounded and its failure is not always fatal. A daemon that cannot answer is
/// precisely the one an operator is trying to stop: a daemon wedged before its accept loop never
/// completes `connect`, which used to hang the command indefinitely. A daemon that answered with a refusal made an informed decision —
/// `daemon_busy` means persistent clients are still attached — so that is reported and nothing
/// more is done.
async fn ask_to_stop(paths: &CommsPaths) -> Result<Asked> {
    let rpc = tokio::time::timeout(STOP_RPC_TIMEOUT, async {
        CommsClient::connect(paths, ClientHello::anonymous())
            .await?
            .stop()
            .await
    })
    .await;
    match rpc {
        Ok(Ok(())) => Ok(Asked::Accepted),
        // A daemon from another build fails the handshake before `Stop` is ever sent, yet stopping
        // it is what the takeover errors tell the operator to do. Ask without the handshake; its
        // answer is honoured the same way.
        Ok(Err(error)) if is_proto_skew(&error) => stop_without_handshake(&paths.socket_path),
        Ok(Err(error)) => Err(anyhow::anyhow!("stop: {error}")),
        Err(_) => {
            tracing::warn!(
                timeout_secs = STOP_RPC_TIMEOUT.as_secs(),
                "comms: daemon did not answer the stop RPC in time"
            );
            Ok(Asked::Unanswered)
        }
    }
}

/// Ask a daemon that refused the handshake to stop, by the takeover rules: its refusal is final.
/// The answer is awaited for the full [`STOP_RPC_TIMEOUT`]: a daemon slow to answer is still
/// serving sessions.
fn stop_without_handshake(socket_path: &std::path::Path) -> Result<Asked> {
    match singleton::request_stop_within(socket_path, STOP_RPC_TIMEOUT) {
        StopOutcome::Accepted => Ok(Asked::Accepted),
        StopOutcome::Refused { code, message } => Err(anyhow::anyhow!("stop: daemon refused [{code}]: {message}")),
        StopOutcome::Unreachable => after_unanswered_stop(singleton::probe_liveness(socket_path)),
    }
}

/// What a `Stop` nobody answered means, given what a `Ping` then established. Only a daemon that
/// was asked and stayed silent goes on to be reclaimed; one that answers, or that could not be
/// asked, is left running.
fn after_unanswered_stop(ping: Liveness) -> Result<Asked> {
    match ping {
        Liveness::Silent => Ok(Asked::Unanswered),
        Liveness::Answers => Err(anyhow::anyhow!(
            "stop: the daemon did not answer the stop request within {}s but still answers pings, \
             so it was left running; retry, or terminate its process yourself if it is stuck",
            STOP_RPC_TIMEOUT.as_secs()
        )),
        Liveness::Unknown => Err(anyhow::anyhow!(
            "stop: the daemon did not answer the stop request within {}s and could not be pinged, so \
             whether it is running is not known and it was left alone; retry",
            STOP_RPC_TIMEOUT.as_secs()
        )),
    }
}

/// Why a daemon was left running, and what the operator can do about it.
fn why_left_running(paths: &CommsPaths, left: &Reclaimed) -> String {
    let dir = paths.comms_dir.display();
    match left {
        Reclaimed::Answers {
            stop: StopOutcome::Refused { code, message },
        } => format!("the daemon for {dir} is still running and refused to stop [{code}]: {message}"),
        Reclaimed::Answers { .. } => format!(
            "the daemon for {dir} was asked to stop and is still running after {}s, but it still answers, so it \
             was not signalled; retry, or terminate its process yourself if it is stuck (`basemind comms \
             doctor` lists it)",
            STOP_GRACE.as_secs()
        ),
        Reclaimed::Unidentified => {
            if let Some(record) = daemon_lock::recorded_daemon(&paths.comms_dir)
                && record.is_foreign()
            {
                return foreign_daemon_message(&paths.comms_dir, record.pid);
            }
            format!(
                "something still holds the daemon lock or socket in {dir} and answers nothing, but {} does not \
                 name a live comms daemon that holds the lock, so nothing was signalled; find the process \
                 (`lsof {}` shows the lock's holder, `basemind comms doctor` the registered daemons), terminate \
                 it yourself, then retry",
                paths.comms_dir.join("daemon.pid").display(),
                paths.comms_dir.join("daemon.lock").display(),
            )
        }
        Reclaimed::Survived { pid } => format!("the daemon for {dir} (pid {pid}) is still running after SIGKILL"),
        Reclaimed::Unknown => format!(
            "the daemon for {dir} did not answer the stop request and could not be pinged, so whether it is \
             running is not known and nothing was signalled; retry"
        ),
        Reclaimed::Gone { .. } => format!("the daemon for {dir} is gone"),
    }
}

/// Whether the handshake failed because the daemon speaks another protocol version. A daemon
/// answers a mismatched `Hello` with a `proto_skew` error, which reaches the client as a broker
/// error; `ProtoSkew` is the client's own check of a `Welcome` and covers a daemon that sent one.
fn is_proto_skew(error: &CommsClientError) -> bool {
    match error {
        CommsClientError::ProtoSkew { .. } => true,
        CommsClientError::Broker { code, .. } => code == "proto_skew",
        _ => false,
    }
}

/// Split the registered comms daemons into those a record names as foreign (another pid namespace
/// or machine) and those this process can address by socket. A foreign record is reported, never
/// signalled: its pid belongs to a process this one cannot judge.
fn partition_daemons(
    records: Vec<DaemonRecord>,
    this_host: Option<&str>,
    this_namespace: Option<u64>,
) -> (Vec<DaemonRecord>, Vec<DaemonRecord>) {
    records
        .into_iter()
        .partition(|record| record.is_foreign_with(this_host, this_namespace))
}

/// `basemind comms stop --all`: ask every live comms daemon of this protocol generation on this
/// machine to drain, addressing each by its own socket, and reclaim the ones that have stopped
/// answering. Daemons of other generations are out of reach by design: their own version's
/// `comms stop --all` stops them. Uses the low-level [`singleton::request_stop_within`] rather than
/// a `CommsClient` (which could respawn the very daemon it meant to stop), with the stop command's
/// own timeout: a daemon slow to answer is serving, and a liveness probe's patience would write it
/// off as unreachable.
///
/// A daemon that answered `daemon_busy` made an informed decision to protect the persistent
/// clients attached to it, and is reported, never reclaimed. One that answered nothing goes
/// through [`singleton::reclaim_holder`] like a single `stop`. The command fails
/// when any daemon is still running afterwards, whether it refused or could not be reclaimed, and
/// names each with its reason, as a single `stop` does for its one daemon.
pub(crate) fn cmd_comms_stop_all(json: bool) -> Result<()> {
    // Comms-only: this addresses each holder over the comms stop protocol, which another daemon
    // family in the registry does not speak.
    let (foreign, daemons) = partition_daemons(
        daemon_lock::live_daemons_of(DaemonKind::Comms),
        basemind::boot_identity::host().as_deref(),
        basemind::boot_identity::namespace(),
    );
    // One thread per daemon, so that eight slow daemons take one exit window and not eight.
    let outcomes: Vec<Result<Reclaimed, (String, String)>> = std::thread::scope(|scope| {
        let workers: Vec<_> = daemons
            .iter()
            .map(|record| scope.spawn(|| stop_one(&record.dir)))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or(Ok(Reclaimed::Unidentified)))
            .collect()
    });

    let mut stopped = 0usize;
    let mut forced = 0usize;
    let mut refused = Vec::new();
    let mut left: Vec<(u32, String)> = foreign
        .iter()
        .map(|record| (record.pid, foreign_daemon_message(&record.dir, record.pid)))
        .collect();
    for (record, outcome) in daemons.iter().zip(outcomes) {
        match outcome {
            Ok(Reclaimed::Gone { forced: by_pid }) => {
                stopped += 1;
                forced += usize::from(by_pid);
            }
            Ok(other) => {
                let paths = paths_of(&record.dir);
                left.push((record.pid, why_left_running(&paths, &other)));
            }
            Err((code, message)) => refused.push((record.pid, code, message)),
        }
    }

    if json {
        println!(
            "{}",
            serde_json::json!({
                "stopped": stopped,
                "force_terminated": forced,
                "refused": refused
                    .iter()
                    .map(|(pid, code, message)| serde_json::json!({
                        "pid": pid,
                        "code": code,
                        "message": message,
                    }))
                    .collect::<Vec<_>>(),
                "foreign": foreign
                    .iter()
                    .map(|record| serde_json::json!({ "pid": record.pid, "dir": record.dir }))
                    .collect::<Vec<_>>(),
                "left_running": left
                    .iter()
                    .map(|(pid, reason)| serde_json::json!({ "pid": pid, "reason": reason }))
                    .collect::<Vec<_>>(),
            })
        );
    } else if daemons.is_empty() && foreign.is_empty() {
        println!("no live basemind daemons to stop");
    } else {
        if daemons.is_empty() {
            println!("no live basemind daemons this process can stop");
        } else {
            println!("asked {} daemon(s) to stop", daemons.len());
        }
        if forced > 0 {
            println!("  force-terminated {forced} daemon(s) that did not answer the stop request");
        }
        for (pid, code, message) in &refused {
            println!("  pid={pid} refused [{code}]: {message}");
            println!("    left running — stopping it would disconnect the clients it is serving");
        }
        for (pid, reason) in &left {
            println!("  pid={pid} left running: {reason}");
        }
    }
    let still_running: Vec<String> = refused
        .iter()
        .map(|(pid, code, message)| format!("pid={pid} refused [{code}]: {message}"))
        .chain(left.iter().map(|(pid, reason)| format!("pid={pid}: {reason}")))
        .collect();
    anyhow::ensure!(
        still_running.is_empty(),
        "{} daemon(s) are still running: {}",
        still_running.len(),
        still_running.join("; ")
    );
    Ok(())
}

fn paths_of(dir: &std::path::Path) -> CommsPaths {
    CommsPaths {
        comms_dir: dir.to_path_buf(),
        socket_path: singleton::comms_socket_path(dir),
    }
}

/// Stop the daemon that owns `dir`. `Err` carries the code and message of a refusal to honour.
fn stop_one(dir: &std::path::Path) -> Result<Reclaimed, (String, String)> {
    let paths = paths_of(dir);
    let asked = match singleton::request_stop_within(&paths.socket_path, STOP_RPC_TIMEOUT) {
        StopOutcome::Accepted => Asked::Accepted,
        StopOutcome::Refused { code, message } => return Err((code, message)),
        StopOutcome::Unreachable => Asked::Unanswered,
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return Ok(Reclaimed::Unidentified);
    };
    Ok(runtime.block_on(singleton::reclaim_holder(&paths, None, asked.rules())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs on every platform. A daemon goes on to be reclaimed, and so possibly signalled, only
    /// when it was pinged and stayed silent.
    #[test]
    fn only_a_daemon_that_was_pinged_and_stayed_silent_goes_on_to_be_reclaimed() {
        assert_eq!(
            after_unanswered_stop(Liveness::Silent).expect("reclaim"),
            Asked::Unanswered
        );
        let answers = after_unanswered_stop(Liveness::Answers).expect_err("left running");
        assert!(answers.to_string().contains("still answers pings"), "{answers}");
        let unknown = after_unanswered_stop(Liveness::Unknown).expect_err("left alone");
        assert!(unknown.to_string().contains("could not be pinged"), "{unknown}");
    }

    #[test]
    fn a_daemon_that_could_not_be_asked_is_reported_as_left_alone() {
        let paths = paths_of(std::path::Path::new("comms/g1"));
        let why = why_left_running(&paths, &Reclaimed::Unknown);
        assert!(why.contains("nothing was signalled"), "{why}");
    }

    /// A daemon of another pid namespace is never reported as stopped: its pid names a process this
    /// one cannot see, so the operator is told where to run the command instead.
    #[test]
    fn a_foreign_daemon_is_reported_as_another_namespaces_to_stop() {
        let why = foreign_daemon_message(std::path::Path::new("/data/comms"), 42);
        assert!(why.contains("another pid namespace"), "{why}");
        assert!(why.contains("pid 42"), "{why}");
        assert!(why.contains("run `basemind comms stop`"), "{why}");
    }

    fn record(pid: u32, host: Option<&str>, pid_namespace: Option<u64>) -> DaemonRecord {
        DaemonRecord {
            pid,
            kind: DaemonKind::Comms,
            dir: std::path::PathBuf::from("/data/comms"),
            version: "9.9.9".to_string(),
            blob_schema: None,
            started_unix: 0,
            process_start: None,
            boot: None,
            host: host.map(str::to_string),
            pid_namespace,
        }
    }

    /// `comms stop --all` addresses only records its own process can judge. A record of another
    /// host or pid namespace is partitioned out and reported with its reason, while a record
    /// without either identity is judged locally exactly as before.
    #[test]
    fn stop_all_partitions_foreign_records_from_the_daemons_it_addresses() {
        let (foreign, daemons) = partition_daemons(
            vec![
                record(1, Some("host:elsewhere"), Some(7)),
                record(2, Some("host:here"), Some(8)),
                record(3, Some("host:here"), Some(7)),
                record(4, None, None),
            ],
            Some("host:here"),
            Some(7),
        );
        assert_eq!(
            foreign.iter().map(|record| record.pid).collect::<Vec<_>>(),
            [1, 2],
            "another host, or another namespace on this host"
        );
        assert_eq!(
            daemons.iter().map(|record| record.pid).collect::<Vec<_>>(),
            [3, 4],
            "a local record and an older one with no identity are addressed"
        );
    }

    /// A stop is attempted before a foreign record is reported: only a stop that could not be
    /// delivered names the other host or namespace, and a local daemon's error passes through.
    #[test]
    fn a_failed_stop_names_a_foreign_record_and_passes_other_errors_through() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = paths_of(dir.path());
        let write = |record: &DaemonRecord| {
            std::fs::write(
                dir.path().join("daemon.pid"),
                serde_json::to_vec(record).expect("encode record"),
            )
            .expect("write pidfile");
        };

        write(&record(7, Some("host:elsewhere"), Some(7)));
        let why = stop_failure_judged(
            &paths,
            anyhow::anyhow!("connection refused"),
            Some("host:here"),
            Some(7),
        );
        assert!(
            why.to_string().contains("another pid namespace or on another host"),
            "{why}"
        );

        write(&record(8, Some("host:here"), Some(7)));
        let why = stop_failure_judged(
            &paths,
            anyhow::anyhow!("connection refused"),
            Some("host:here"),
            Some(7),
        );
        assert_eq!(
            why.to_string(),
            "connection refused",
            "a local daemon's error is reported as it came"
        );
    }
}
