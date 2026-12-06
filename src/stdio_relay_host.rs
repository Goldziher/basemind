//! The host half of the stdio relay: newline-framed reads that never end the session on a bad line.
//!
//! A line that is not valid UTF-8 or not JSON, or that is longer than [`MAX_HOST_LINE_BYTES`], is
//! answered here with the JSON-RPC error it deserves and the next line is read; only end of input
//! or a real I/O error ends the reader.

use std::io;

use serde::de::IgnoredAny;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};

/// The longest host line relayed, the line limit of the daemon's transport. A longer one is
/// discarded as it is read, so it is never held whole.
const MAX_HOST_LINE_BYTES: usize = 16 * 1024 * 1024;
/// How much of an over-long line is kept to read its request id from.
const OVERSIZED_PREFIX_BYTES: usize = 8 * 1024;
/// JSON-RPC code for text that is not JSON.
const PARSE_ERROR_CODE: i64 = -32700;
/// JSON-RPC code for a request that cannot be served as sent.
const INVALID_REQUEST_CODE: i64 = -32600;

/// One host line, or the reply owed for one that cannot be relayed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HostFrame {
    /// A UTF-8 JSON line without its newline, to relay.
    Line(String),
    /// The JSON-RPC error line to write to the host in place of relaying a bad line.
    Rejected(String),
}

/// Newline-framed reader over the host's stdin.
pub(crate) struct HostLines<R> {
    reader: BufReader<R>,
    /// The line read so far; kept across calls so a read that loses a `select!` loses nothing.
    line: Vec<u8>,
    /// Whether the current line passed [`MAX_HOST_LINE_BYTES`]; the rest of it is dropped.
    oversized: bool,
}

impl<R: AsyncRead + Unpin> HostLines<R> {
    pub(crate) fn new(input: R) -> Self {
        Self {
            reader: BufReader::new(input),
            line: Vec::new(),
            oversized: false,
        }
    }

    /// The next frame, or `None` at end of input. Cancel-safe: dropping the future keeps what was
    /// read of the current line. Blank lines are skipped.
    pub(crate) async fn next_frame(&mut self) -> io::Result<Option<HostFrame>> {
        loop {
            let available = self.reader.fill_buf().await?;
            if available.is_empty() {
                let unterminated = !self.line.is_empty() || self.oversized;
                return Ok(unterminated.then(|| self.finish_line()).filter(|frame| !is_blank(frame)));
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let taken = newline.unwrap_or(available.len());
            let chunk = available[..taken].to_vec();
            self.reader.consume(newline.map_or(taken, |at| at + 1));
            self.append(&chunk);
            if newline.is_some() {
                let frame = self.finish_line();
                if !is_blank(&frame) {
                    return Ok(Some(frame));
                }
            }
        }
    }

    fn append(&mut self, chunk: &[u8]) {
        if self.oversized {
            return;
        }
        self.line.extend_from_slice(chunk);
        if self.line.len() > MAX_HOST_LINE_BYTES {
            self.oversized = true;
            self.line.truncate(OVERSIZED_PREFIX_BYTES);
        }
    }

    /// The frame for the line read so far, which is then forgotten.
    fn finish_line(&mut self) -> HostFrame {
        let oversized = std::mem::take(&mut self.oversized);
        let mut line = std::mem::take(&mut self.line);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if oversized {
            return HostFrame::Rejected(error_line(
                INVALID_REQUEST_CODE,
                "Invalid Request: line too long",
                id_in_prefix(&line),
            ));
        }
        match String::from_utf8(line) {
            Ok(text) if text.trim().is_empty() || serde_json::from_str::<IgnoredAny>(&text).is_ok() => {
                HostFrame::Line(text)
            }
            _ => HostFrame::Rejected(error_line(PARSE_ERROR_CODE, "Parse error", Value::Null)),
        }
    }
}

/// Whether `frame` is an empty line, which carries nothing and is not relayed.
fn is_blank(frame: &HostFrame) -> bool {
    matches!(frame, HostFrame::Line(text) if text.trim().is_empty())
}

fn error_line(code: i64, message: &str, id: Value) -> String {
    serde_json::json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

/// The request id near the start of an over-long line, or `null` when it is not in `prefix`.
fn id_in_prefix(prefix: &[u8]) -> Value {
    let key = b"\"id\"";
    let Some(at) = prefix.windows(key.len()).position(|window| window == key) else {
        return Value::Null;
    };
    let rest = prefix[at + key.len()..].trim_ascii_start();
    let Some(rest) = rest.strip_prefix(b":") else {
        return Value::Null;
    };
    serde_json::Deserializer::from_slice(rest.trim_ascii_start())
        .into_iter::<Value>()
        .next()
        .and_then(Result::ok)
        .filter(|id| id.is_string() || id.is_number())
        .unwrap_or(Value::Null)
}

#[cfg(test)]
#[path = "stdio_relay_host_tests.rs"]
mod tests;
