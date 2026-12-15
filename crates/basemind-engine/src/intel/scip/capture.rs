//! Running a read-only helper program and capturing its output, for the compiler-index adapters
//! ([`super::hiedb`], [`super::indexstore`]).
//!
//! The helper (`sqlite3`, `c-index-test`) is started directly, never through a shell, with stdin closed
//! and stderr discarded, under a wall-clock limit and an output cap. A helper that outlives the limit is
//! killed and reaped.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use thiserror::Error;

const POLL: Duration = Duration::from_millis(20);

/// Why a helper's output could not be captured.
#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("could not start `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("`{program}` did not finish within {secs} s and was killed")]
    Timeout { program: String, secs: u64 },
    #[error("`{program}` exited with {status}")]
    Failed { program: String, status: String },
    #[error("`{program}` wrote more than {max} bytes")]
    TooLarge { program: String, max: u64 },
    #[error("`{program}` wrote output that is not UTF-8")]
    NotUtf8 { program: String },
}

/// Run `program args` and return its standard output as text.
pub fn capture(program: &str, args: &[String], timeout: Duration, max_bytes: u64) -> Result<String, CaptureError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|source| CaptureError::Spawn {
            program: program.to_string(),
            source,
        })?;
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stdout) = stdout {
            // One byte over the cap tells a capped read from one that ended exactly on it. The rest is
            // drained so a chatty helper is never blocked on a full pipe.
            let _ = stdout
                .by_ref()
                .take(max_bytes.saturating_add(1))
                .read_to_end(&mut bytes);
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        }
        bytes
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(CaptureError::Timeout {
                    program: program.to_string(),
                    secs: timeout.as_secs(),
                });
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(CaptureError::Spawn {
                    program: program.to_string(),
                    source,
                });
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    if bytes.len() as u64 > max_bytes {
        return Err(CaptureError::TooLarge {
            program: program.to_string(),
            max: max_bytes,
        });
    }
    if !status.success() {
        return Err(CaptureError::Failed {
            program: program.to_string(),
            status: status.to_string(),
        });
    }
    String::from_utf8(bytes).map_err(|_| CaptureError::NotUtf8 {
        program: program.to_string(),
    })
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
