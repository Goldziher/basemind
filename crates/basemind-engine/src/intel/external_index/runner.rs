//! Planning and running the configured indexers for `basemind scan --external-indexes` (issue #809).
//!
//! One plan row per `[[code_intel.external_indexes.index]]` entry. An entry with a `command` runs that
//! program with its `args`; an entry without one runs its family's preset
//! ([`super::toolchain::FAMILIES`]) when the preset writes exactly the file the entry names. Nothing is
//! planned unless `enabled` and `run_indexers` are both on; those keys, and `command` and `args`, are
//! read only from the operator's settings (see [`crate::config::trust`]).
//!
//! The runner never reads the environment: the caller passes the `HEAD` commit it records in the
//! index's sidecar ([`super::staleness`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::prepare;
use super::run::{IndexerCommand, RunError, run_indexer};
use super::staleness::{Sidecar, write_sidecar};
use super::toolchain::{FAMILIES, Family};
use crate::config::{ExternalIndexEntry, ExternalIndexFormat, ExternalIndexesConfig};

const BYTES_PER_MB: u64 = 1024 * 1024;
/// Appended to the index path to name the indexer's log.
const LOG_SUFFIX: &str = ".basemind.log";

/// What the runner will do for one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Run(Planned),
    /// The entry cannot be run, with the reason and what to do about it.
    Skip {
        rel: String,
        reason: String,
    },
}

/// One command to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    pub rel: String,
    pub command: IndexerCommand,
    pub log: PathBuf,
}

/// What became of one planned entry.
#[derive(Debug)]
pub struct RunReport {
    pub rel: String,
    pub outcome: Result<Ran, RunFailure>,
}

/// A run that produced its index.
#[derive(Debug, PartialEq, Eq)]
pub struct Ran {
    pub program: String,
    pub bytes: u64,
}

/// A run that did not.
#[derive(Debug)]
pub enum RunFailure {
    Skipped(String),
    Failed(RunError),
}

impl std::fmt::Display for RunFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Skipped(reason) => f.write_str(reason),
            Self::Failed(error) => write!(f, "{error}"),
        }
    }
}

/// Why nothing can run, when the configuration does not allow it.
pub fn refusal(config: &ExternalIndexesConfig) -> Option<&'static str> {
    if !config.enabled {
        Some("[code_intel.external_indexes] enabled is off")
    } else if !config.run_indexers {
        Some("[code_intel.external_indexes] run_indexers is off (set it in your settings, not in basemind.toml)")
    } else if config.index.is_empty() {
        Some("no [[code_intel.external_indexes.index]] entry is configured")
    } else {
        None
    }
}

fn project_name(root: &Path) -> String {
    root.file_name()
        .map_or_else(|| "project".to_string(), |name| name.to_string_lossy().into_owned())
}

/// The preset family an entry without a command runs.
fn preset(entry: &ExternalIndexEntry) -> Option<&'static Family> {
    let by_language = |family: &&Family| {
        entry
            .languages
            .iter()
            .any(|language| family.languages.contains(&language.as_str()))
    };
    match entry.format {
        ExternalIndexFormat::Hiedb => FAMILIES.iter().find(|family| family.name == "haskell"),
        ExternalIndexFormat::Indexstore => FAMILIES.iter().find(|family| family.name == "swift"),
        ExternalIndexFormat::Scip => FAMILIES.iter().find(by_language),
    }
}

/// A preset's arguments, adjusted to what the repository holds (see [`super::prepare`]).
fn preset_args(root: &Path, family: &Family, args: Vec<String>) -> Vec<String> {
    match family.name {
        "clang" => prepare::clang_args(root),
        "ruby" => prepare::ruby_args(root),
        _ => args,
    }
}

fn skip(entry: &ExternalIndexEntry, reason: impl Into<String>) -> Plan {
    Plan::Skip {
        rel: entry.path.clone(),
        reason: reason.into(),
    }
}

fn plan_entry(root: &Path, config: &ExternalIndexesConfig, entry: &ExternalIndexEntry) -> Plan {
    if entry.path.contains(['*', '?', '[']) {
        return skip(entry, "its path is a glob; name the file the indexer writes to run it");
    }
    let (program, args) = match entry.command.as_deref() {
        Some(program) => (program.to_string(), entry.args.clone()),
        None => {
            let Some(family) = preset(entry) else {
                return skip(entry, "it has no `command` and its `languages` name no indexer preset");
            };
            if family.output != entry.path {
                return skip(
                    entry,
                    format!(
                        "the `{}` preset writes `{}`, not `{}`; set `command` to run it for this path",
                        family.name, family.output, entry.path
                    ),
                );
            }
            let (program, args) = family.command(&project_name(root));
            (program, preset_args(root, family, args))
        }
    };
    let output = root.join(&entry.path);
    let mut log = output.clone().into_os_string();
    log.push(LOG_SUFFIX);
    Plan::Run(Planned {
        rel: entry.path.clone(),
        command: IndexerCommand {
            program,
            args,
            output,
            directory: entry.format == ExternalIndexFormat::Indexstore,
            max_bytes: entry.max_mb.saturating_mul(BYTES_PER_MB),
            timeout: Duration::from_secs(config.indexer_timeout_secs),
        },
        log: PathBuf::from(log),
    })
}

/// The plan for every configured entry; empty when the configuration does not allow running (see [`refusal`]).
pub fn plan(root: &Path, config: &ExternalIndexesConfig) -> Vec<Plan> {
    if refusal(config).is_some() {
        return Vec::new();
    }
    config
        .index
        .iter()
        .map(|entry| plan_entry(root, config, entry))
        .collect()
}

/// Run every planned command in turn, in `root`. On success the commit `head` is recorded in the index's
/// sidecar so a later scan can tell how far behind `HEAD` it is.
pub fn run_all(root: &Path, plans: Vec<Plan>, head: Option<&str>) -> Vec<RunReport> {
    plans
        .into_iter()
        .map(|plan| match plan {
            Plan::Skip { rel, reason } => RunReport {
                rel,
                outcome: Err(RunFailure::Skipped(reason)),
            },
            Plan::Run(planned) => {
                let outcome = run_one(root, &planned, head);
                RunReport {
                    rel: planned.rel,
                    outcome,
                }
            }
        })
        .collect()
}

fn run_one(root: &Path, planned: &Planned, head: Option<&str>) -> Result<Ran, RunFailure> {
    let bytes = run_indexer(root, &planned.command, &planned.log).map_err(RunFailure::Failed)?;
    if let Some(head) = head {
        let sidecar = Sidecar {
            head: head.to_string(),
            tool: planned.command.program.clone(),
        };
        if let Err(error) = write_sidecar(&planned.command.output, &sidecar) {
            tracing::warn!(index = %planned.rel, %error, "could not record the commit the index was built from");
        }
    }
    Ok(Ran {
        program: planned.command.program.clone(),
        bytes,
    })
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
