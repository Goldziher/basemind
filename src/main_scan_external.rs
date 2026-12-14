//! `basemind scan --external-indexes`: run the indexers the operator configured before the scan, so
//! the scan reads the indexes they just wrote (issue #809).
//!
//! The runner is the only place basemind starts a language indexer, and only on this explicit flag:
//! never from the daemon, a plain scan or a repository's own `basemind.toml`.

use anyhow::{Result, bail};
use basemind::intel::external_index::runner::{self, RunFailure};

/// Run every configured indexer and print one line each. A failed indexer is reported and does not stop
/// the others or the scan: the index it leaves, if any, is read under the usual freshness rules.
pub(super) fn run_external_indexers(
    out: &mut impl std::io::Write,
    root: &std::path::Path,
    config: &basemind::config::ExternalIndexesConfig,
) -> Result<()> {
    if let Some(reason) = runner::refusal(config) {
        bail!("`scan --external-indexes` cannot run an indexer: {reason}");
    }
    let head = basemind::git::Repo::discover(root)
        .ok()
        .and_then(|repo| repo.resolve_rev("HEAD").ok());
    let reports = runner::run_all(root, runner::plan(root, config), head.as_deref());
    for report in reports {
        match report.outcome {
            Ok(ran) => writeln!(out, "indexed {} with {} ({} bytes)", report.rel, ran.program, ran.bytes)?,
            Err(RunFailure::Skipped(reason)) => writeln!(out, "skipped {}: {reason}", report.rel)?,
            Err(failure) => writeln!(out, "failed {}: {failure}", report.rel)?,
        }
    }
    Ok(())
}
