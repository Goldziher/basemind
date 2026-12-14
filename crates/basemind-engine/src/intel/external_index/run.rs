//! The opt-in indexer runner behind `basemind scan --external-indexes` (issue #809).
//!
//! The runner is never started by the daemon or by a plain scan. The caller passes an
//! [`IndexerCommand`] the operator configured; the runner starts it directly (never through a shell)
//! in the repository root, under a wall-clock limit, with stdout and stderr appended to a log file,
//! and afterwards checks that the output path is a regular file inside its size cap. A process that
//! outlives the limit is killed and reaped.
//!
//! Not done here: a memory ceiling for the child. `RLIMIT_AS` is refused by macOS and the document
//! worker's job-object approach is Windows-only, so the limit is wall-clock only; the output size cap
//! still bounds what the ingest stage reads.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use thiserror::Error;

const POLL: Duration = Duration::from_millis(25);

/// What to run and where its index lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexerCommand {
    pub program: String,
    pub args: Vec<String>,
    /// The index the command writes, absolute: a regular file, or with `directory` a directory.
    pub output: PathBuf,
    /// Whether `output` is a directory (an index store) rather than a file.
    pub directory: bool,
    /// The output's size cap, in bytes.
    pub max_bytes: u64,
    pub timeout: Duration,
}

/// Why a run did not produce a usable index.
#[derive(Debug, Error)]
pub enum RunError {
    #[error("could not open the indexer log {path}: {source}")]
    Log {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not start `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("`{program}` did not finish within {secs} s and was killed")]
    Timeout { program: String, secs: u64 },
    #[error("`{program}` exited with {status}; see {log}")]
    Failed {
        program: String,
        status: String,
        log: PathBuf,
    },
    #[error("`{program}` finished but its output {output} is not a regular file or directory as expected")]
    NoOutput { program: String, output: PathBuf },
    #[error("`{program}` wrote {size} bytes to {output}, over the {max} byte cap")]
    TooLarge {
        program: String,
        output: PathBuf,
        size: u64,
        max: u64,
    },
}

/// Run `command` in `root`, logging to `log`. Returns the output's size in bytes (zero for a directory).
pub fn run_indexer(root: &Path, command: &IndexerCommand, log: &Path) -> Result<u64, RunError> {
    let open = || {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|source| RunError::Log {
                path: log.to_path_buf(),
                source,
            })
    };
    let (stdout, stderr) = (open()?, open()?);
    let mut child = Command::new(&command.program)
        .args(&command.args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|source| RunError::Spawn {
            program: command.program.clone(),
            source,
        })?;
    let deadline = Instant::now() + command.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Timeout {
                    program: command.program.clone(),
                    secs: command.timeout.as_secs(),
                });
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(RunError::Spawn {
                    program: command.program.clone(),
                    source,
                });
            }
        }
    };
    if !status.success() {
        return Err(RunError::Failed {
            program: command.program.clone(),
            status: status.to_string(),
            log: log.to_path_buf(),
        });
    }
    check_output(command)
}

fn check_output(command: &IndexerCommand) -> Result<u64, RunError> {
    let meta = std::fs::symlink_metadata(&command.output).ok().filter(|meta| {
        if command.directory {
            meta.is_dir()
        } else {
            meta.is_file()
        }
    });
    let Some(meta) = meta else {
        return Err(RunError::NoOutput {
            program: command.program.clone(),
            output: command.output.clone(),
        });
    };
    if !command.directory && meta.len() > command.max_bytes {
        return Err(RunError::TooLarge {
            program: command.program.clone(),
            output: command.output.clone(),
            size: meta.len(),
            max: command.max_bytes,
        });
    }
    Ok(if command.directory { 0 } else { meta.len() })
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
