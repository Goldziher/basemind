//! `basemind scan --external-indexes`: run the indexers the operator configured before the scan, so
//! the scan reads the indexes they just wrote (issue #809).
//!
//! The runner is the only place basemind starts a language indexer, and only on this explicit flag:
//! never from the daemon, a plain scan or a repository's own `basemind.toml`.

use anyhow::{Result, bail};
use basemind::intel::external_index::prepare;
use basemind::intel::external_index::runner::{self, Plan, RunFailure};
use std::path::PathBuf;

/// The compilation database `scip-clang` reads: written with a CMake configure step when the project
/// has none and can make one, and otherwise the entry is skipped with what to do about it. The
/// command is rebuilt from the database found, so a database under `build/` is the one it reads.
fn with_compdb(root: &std::path::Path, path_dirs: &[PathBuf], plan: Plan) -> Plan {
    let Plan::Run(planned) = plan else {
        return plan;
    };
    if planned.command.program != "scip-clang" || !prepare::is_preset_clang_args(&planned.command.args) {
        return Plan::Run(planned);
    }
    match prepare::generate_compdb(root, path_dirs, planned.command.timeout) {
        Ok(_) => {
            let mut planned = planned;
            planned.command.args = prepare::clang_args(root);
            Plan::Run(planned)
        }
        Err(error) => Plan::Skip {
            rel: planned.rel,
            reason: error.to_string(),
        },
    }
}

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
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let plans = runner::plan(root, config)
        .into_iter()
        .map(|plan| with_compdb(root, &path_dirs, plan))
        .collect();
    let reports = runner::run_all(root, plans, head.as_deref());
    for report in reports {
        match report.outcome {
            Ok(ran) => writeln!(out, "indexed {} with {} ({} bytes)", report.rel, ran.program, ran.bytes)?,
            Err(RunFailure::Skipped(reason)) => writeln!(out, "skipped {}: {reason}", report.rel)?,
            Err(failure) => writeln!(out, "failed {}: {failure}", report.rel)?,
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "main_scan_external_tests.rs"]
mod tests;
