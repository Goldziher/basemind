//! Safe plumbing for `basemind rescan`.
//!
//! Two concerns live here, both about not racing the machine daemon (the sole index writer):
//!
//! * [`resolve_paths`] turns user spellings (`./a.rs`, an absolute path, `src//b.rs`) into the
//!   repo-relative keys the index uses, and refuses anything that cannot be a rescan target —
//!   escaping the repo or naming the repo root. A path neither on disk nor indexed has nothing to
//!   rescan and is left out, so a list of only such paths resolves to nothing.
//! * `rescan_via_daemon` ships the scan to the daemon when one is running. The CLI never runs an
//!   unlocked in-process scan next to a live daemon.
//!
//! [`scan_json`] (and `forwarded_json` for a scan the daemon ran) is what `scan --json` and
//! `rescan --json` print: the response `index_rescan` gives.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};

use super::exit::CliExit;
use crate::engine::ops::index::RescanStats;
use crate::engine::types::index::RescanResponse;

/// Normalize and validate `raw` rescan targets against `root`, returning absolute paths. Every
/// problem is reported in one exit-`2` error.
pub fn resolve_paths(root: &Path, raw: &[String]) -> Result<Vec<PathBuf>> {
    crate::engine::scan::resolve_rescan_paths(root, raw).map_err(CliExit::usage)
}

/// The `--json` answer of a `basemind scan` or `basemind rescan` of `root` this process ran: the
/// `index_rescan` response for `report`, taking `elapsed`.
pub fn scan_json(report: &crate::scanner::ScanReport, elapsed: Duration, root: &Path) -> Result<serde_json::Value> {
    response_json(RescanStats::from(report), elapsed.as_millis(), root)
}

/// The `--json` answer of a `basemind rescan` of `root` that had nothing to do (every named path is
/// gone and was never indexed): the `index_rescan` response of that case, all counts 0.
pub fn nothing_to_rescan_json(elapsed: Duration, root: &Path) -> Result<serde_json::Value> {
    response_json(RescanStats::default(), elapsed.as_millis(), root)
}

/// The `--json` answer of a `basemind scan` or `basemind rescan` of `root` the daemon ran: the
/// `index_rescan` response for its counts. The daemon reports no per-file skip breakdown, so those
/// counts read 0, as they do when `index_rescan` is forwarded.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub fn forwarded_json(report: &RescanReport, root: &Path) -> Result<serde_json::Value> {
    let stats = RescanStats {
        scanned: report.scanned,
        updated: report.updated,
        docs_indexed: report.docs_indexed,
        docs_degraded: report.docs_degraded,
        docs_text_fallback: report.docs_text_fallback,
        doc_timeouts: report.doc_timeouts,
        removed: report.removed,
        escalated_to_full: report.escalated_to_full.clone(),
        ..RescanStats::default()
    };
    response_json(stats, u128::from(report.elapsed_ms), root)
}

fn response_json(stats: RescanStats, elapsed_ms: u128, root: &Path) -> Result<serde_json::Value> {
    let response = RescanResponse::new(stats, elapsed_ms, root.display().to_string());
    serde_json::to_value(response).context("serialize the scan report")
}

/// Counts the daemon reports for a forwarded rescan.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub use crate::comms::client::RescanReport;

/// Whether a comms daemon is accepting connections for the current comms dir. Cheap (one `stat`
/// when there is no daemon); never spawns one.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub fn daemon_is_up() -> bool {
    crate::comms::singleton::daemon_is_up()
}

/// Without the `comms` feature there is no daemon to defer to.
#[cfg(not(all(feature = "comms", any(unix, windows))))]
pub fn daemon_is_up() -> bool {
    false
}

/// Whether the daemon that is up shares this build's release minor, and so may be handed a rescan.
/// A daemon of another minor writes another index, so a scan handed to it would land where this build
/// never reads; the caller scans in process instead. Asks the daemon its version, never starts one.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub fn daemon_takes_rescans() -> bool {
    use crate::comms::client::{ClientHello, CommsClient};

    if !daemon_is_up() {
        return false;
    }
    let Ok(paths) = crate::comms::singleton::resolve_paths() else {
        return false;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    runtime.block_on(async {
        let connected = CommsClient::connect_with_respawn(&paths, ClientHello::anonymous(), |_| {
            Err(std::io::Error::other("a rescan does not start a daemon"))
        })
        .await;
        let Ok(mut client) = connected else {
            return false;
        };
        match client.status().await {
            Ok(status) => crate::comms::singleton::shares_release_minor(&status.version, env!("CARGO_PKG_VERSION")),
            Err(_) => false,
        }
    })
}

/// Without the `comms` feature there is no daemon to defer to.
#[cfg(not(all(feature = "comms", any(unix, windows))))]
pub fn daemon_takes_rescans() -> bool {
    false
}

/// Forward a rescan of `paths` (`None` = the whole working tree) to the running daemon and wait for
/// its counts. The caller has already established that a daemon is up via [`daemon_is_up`]; a
/// failure here is a real error, never a cue to scan locally.
#[cfg(all(feature = "comms", any(unix, windows)))]
pub fn rescan_via_daemon(
    root: &Path,
    workspace_id: Option<&str>,
    group_id: Option<&str>,
    paths: Option<Vec<PathBuf>>,
    full: bool,
) -> Result<RescanReport> {
    use crate::comms::client::{ClientHello, CommsClient};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    runtime.block_on(async {
        let mut client = CommsClient::ensure_and_connect(ClientHello::anonymous())
            .await
            .map_err(|e| CliExit::unavailable(format!("connect to the basemind daemon: {e}")))?;
        // Paths given on the command line were named, not watched: their blobs are validated.
        client
            .rescan_as_identity(
                root.to_path_buf(),
                workspace_id.map(str::to_string),
                group_id.map(str::to_string),
                paths,
                full,
                true,
                true,
            )
            .await
            .map_err(|e| anyhow::anyhow!("daemon rescan failed: {e}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        std::fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").expect("write");
        dir
    }

    #[test]
    fn the_scan_report_is_the_index_rescan_response() {
        let stats = crate::scanner::ScanStats {
            scanned: 4,
            updated: 2,
            skipped_unchanged: 1,
            skipped_no_lang: 1,
            removed: 3,
            docs_indexed: 5,
            ..crate::scanner::ScanStats::default()
        };
        let report = crate::scanner::ScanReport {
            stats,
            ..crate::scanner::ScanReport::default()
        };
        let value = scan_json(&report, Duration::from_millis(42), Path::new("/repo")).expect("json");
        assert_eq!(
            value,
            serde_json::json!({
                "scanned": 4,
                "updated": 2,
                "docs_indexed": 5,
                "docs_degraded": 0,
                "docs_text_fallback": 0,
                "doc_timeouts": 0,
                "removed": 3,
                "skipped_unchanged": 1,
                "skipped_no_lang": 1,
                "extract_failed": 0,
                "elapsed_ms": 42,
                "root": "/repo",
            })
        );
    }

    #[test]
    fn a_rescan_with_nothing_to_do_prints_the_default_index_rescan_response() {
        let value = nothing_to_rescan_json(Duration::from_millis(7), Path::new("/repo")).expect("json");
        let default = serde_json::to_value(RescanResponse::new(RescanStats::default(), 7, "/repo".to_string()))
            .expect("serialize");
        assert_eq!(value, default);
        assert_eq!(value["scanned"], 0);
        assert_eq!(value["root"], "/repo");
    }

    #[test]
    fn the_scan_response_lists_each_phase_with_its_time_and_peak() {
        let report = crate::scanner::ScanReport {
            phase_peaks: vec![crate::scan_phase_peaks::PhasePeak {
                phase: "extract",
                peak_bytes: 2048,
                millis: 17,
            }],
            ..crate::scanner::ScanReport::default()
        };
        let value = scan_json(&report, Duration::from_millis(42), Path::new("/repo")).expect("json");
        assert_eq!(
            value["phases"],
            serde_json::json!([{"phase": "extract", "millis": 17, "peak_bytes": 2048}])
        );
    }

    #[test]
    fn should_normalize_dot_relative_and_absolute_spellings() {
        let dir = tree();
        let abs = dir.path().join("src/a.rs").display().to_string();
        let got = resolve_paths(dir.path(), &["./src//a.rs".to_string(), abs]).expect("valid");
        assert_eq!(got, vec![dir.path().join("src/a.rs"); 2]);
    }

    #[test]
    fn should_reject_escaping_and_root_paths_with_the_usage_code() {
        let dir = tree();
        for bad in ["../outside.rs", ".", "/etc/passwd"] {
            let error = resolve_paths(dir.path(), &[bad.to_string()]).expect_err(bad);
            assert_eq!(
                super::super::exit::exit_code_for(&error),
                super::super::exit::USAGE,
                "{bad}"
            );
        }
    }

    /// An existing file in another directory: its key is `/…` on POSIX and `D:/…` on Windows, and
    /// either form must be refused rather than joined onto the root and rescanned as found.
    #[test]
    fn should_reject_an_existing_absolute_path_outside_the_repository() {
        let dir = tree();
        let outside = tempfile::tempdir().expect("tempdir");
        let file = outside.path().join("elsewhere.rs");
        std::fs::write(&file, "fn x() {}\n").expect("write");
        let error = resolve_paths(dir.path(), &[file.display().to_string()]).expect_err("outside");
        assert!(error.to_string().contains("outside the repository"), "{error}");
    }

    #[test]
    fn should_leave_out_a_path_that_is_neither_on_disk_nor_indexed() {
        let dir = tree();
        let resolved = resolve_paths(dir.path(), &["src/typo.rs".to_string()]).expect("a missing path is a no-op");
        assert!(resolved.is_empty(), "{resolved:?}");
    }
}
