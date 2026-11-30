//! The file exporter: OTLP JSON Lines, one export request per line. A request is written in one
//! call and flushed, so a reader never sees a partial line from a completed batch. The file is
//! capped; past the cap a request is dropped and its spans are counted.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use super::config::FileTarget;
use super::wire::Node;

/// Room kept under the cap for the file's last record.
const RESERVED_BYTES: u64 = 4096;

pub(super) struct FileSink {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    written: u64,
    dropped: u64,
    failed: bool,
}

impl FileSink {
    /// Open `target` for appending; a file that cannot be opened is reported once by the caller
    /// and every request to it is then dropped.
    pub(super) fn open(target: &FileTarget) -> (Self, Option<String>) {
        let opened = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target.path)
            .and_then(|file| file.metadata().map(|meta| (file, meta.len())));
        let (file, written, problem) = match opened {
            Ok((file, written)) => (Some(file), written, None),
            Err(error) => (
                None,
                0,
                Some(format!("cannot open the OTLP file {}: {error}", target.path.display())),
            ),
        };
        let sink = Self {
            path: target.path.clone(),
            max_bytes: target.max_bytes,
            file,
            written,
            dropped: 0,
            failed: false,
        };
        (sink, problem)
    }

    /// Append `request` as one line, or drop it, counting `items` (spans) as dropped, when it would
    /// pass the cap. Returns the first write error, once.
    pub(super) fn write(&mut self, request: &Node, items: u64) -> Option<String> {
        let mut line = request.to_json().to_string().into_bytes();
        line.push(b'\n');
        let fits = self
            .written
            .checked_add(line.len() as u64)
            .is_some_and(|total| total <= self.max_bytes.saturating_sub(RESERVED_BYTES));
        let Some(file) = self.file.as_mut().filter(|_| fits) else {
            self.dropped = self.dropped.saturating_add(items);
            return None;
        };
        match file.write_all(&line).and_then(|()| file.flush()) {
            Ok(()) => {
                self.written += line.len() as u64;
                None
            }
            Err(error) => {
                self.dropped = self.dropped.saturating_add(items);
                self.report(format!("cannot write the OTLP file {}: {error}", self.path.display()))
            }
        }
    }

    /// Spans this sink dropped.
    pub(super) fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Append the closing record, past the cap if need be.
    pub(super) fn finish(&mut self, record: &Node) -> Option<String> {
        let mut line = record.to_json().to_string().into_bytes();
        line.push(b'\n');
        let file = self.file.as_mut()?;
        match file.write_all(&line).and_then(|()| file.flush()) {
            Ok(()) => None,
            Err(error) => self.report(format!("cannot write the OTLP file {}: {error}", self.path.display())),
        }
    }

    fn report(&mut self, message: String) -> Option<String> {
        if self.failed {
            return None;
        }
        self.failed = true;
        Some(message)
    }
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;
