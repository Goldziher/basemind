//! The extraction worker: the wire protocol between a scanning process and the child that parses
//! its documents, and the child's side of it (`[documents] isolate = "process"`, see
//! [`super::doc_pool`] for the parent's).
//!
//! A worker serves one request at a time over its stdin and stdout. A request names a file and
//! carries the extraction settings; the response is the document the extractor produced, chunked but
//! not embedded ([`Extracted`]), or the reason it failed. Both travel as one frame: a little-endian
//! `u32` byte count, then a MessagePack map. The worker never embeds: the embedder, its models and
//! the vectors stay in the scanning process.
//!
//! The worker exits when its stdin closes, so one whose parent died does not outlive it.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use super::ExtractError;
use super::doc::{DocConfig, Extracted, extract_unembedded};
use super::doc_sandbox::{self, Enforcement};
use super::doc_sandbox_policy::SandboxSpec;
use super::doc_worker_limits::{AppliedLimits, WorkerLimits};

/// The hidden `basemind` subcommand that runs [`serve`].
pub const WORKER_SUBCOMMAND: &str = "extract-worker";

/// Largest frame either side accepts. A document is capped far below this by `[documents]
/// max_file_bytes`; the bound stops a misbehaving peer from making the other allocate without limit.
const MAX_FRAME_BYTES: u64 = 1 << 30;

/// One extraction, as the parent sends it.
#[derive(Serialize)]
pub(crate) struct RequestRef<'a> {
    pub path: &'a Path,
    pub mime_type: Option<&'a str>,
    pub config: &'a DocConfig,
    /// The ceilings this worker applies to itself before reading the document.
    pub limits: WorkerLimits,
    /// The sandbox this worker builds around itself before reading the document.
    pub sandbox: &'a SandboxSpec,
}

/// One extraction, as the worker reads it.
#[derive(Deserialize)]
pub(crate) struct Request {
    path: PathBuf,
    mime_type: Option<String>,
    config: DocConfig,
    limits: WorkerLimits,
    sandbox: SandboxSpec,
}

/// What a worker answers.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Response {
    /// The first frame of a worker's life: the ceilings it really applied to itself, read back from
    /// the platform. The parent classifies a death against these, so a ceiling the platform refused
    /// (macOS and a finite `RLIMIT_AS`) can never turn a parser abort into a memory-limit kill.
    Ready {
        /// The ceilings the worker is really running under.
        applied: WorkerLimits,
        /// The sandbox layers the worker really applied, and a notice for each it could not.
        sandbox: Enforcement,
    },
    /// The document, chunked, without vectors.
    Extracted(Box<Extracted>),
    /// The extraction failed in the worker.
    Failed(Failure),
}

/// Why an extraction failed inside a worker: [`ExtractError`] without the variants that cannot occur
/// for a document.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Failure {
    /// The extractor reported an error.
    Document(String),
    /// The extraction overran its budget in the worker.
    Timeout { secs: u64 },
    /// The worker's own abandoned-thread cap deferred the document.
    Deferred(String),
}

impl From<ExtractError> for Failure {
    fn from(error: ExtractError) -> Self {
        match error {
            ExtractError::DocTimeout(budget) => Self::Timeout { secs: budget.as_secs() },
            ExtractError::DocDeferred(reason) => Self::Deferred(reason),
            other => Self::Document(other.to_string()),
        }
    }
}

impl From<Failure> for ExtractError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Document(message) => Self::Document(message),
            Failure::Timeout { secs } => Self::DocTimeout(Duration::from_secs(secs)),
            Failure::Deferred(reason) => Self::DocDeferred(reason),
        }
    }
}

/// `value` as the payload of one frame.
pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, rmp_serde::encode::Error> {
    rmp_serde::to_vec_named(value)
}

/// The value one frame's `payload` holds.
pub(crate) fn decode<'a, T: Deserialize<'a>>(payload: &'a [u8]) -> Result<T, rmp_serde::decode::Error> {
    rmp_serde::from_slice(payload)
}

/// Write `payload` as one frame and flush it.
pub(crate) fn write_frame(out: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .ok()
        .filter(|len| u64::from(*len) <= MAX_FRAME_BYTES)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame is larger than the protocol allows"))?;
    out.write_all(&len.to_le_bytes())?;
    out.write_all(payload)?;
    out.flush()
}

/// Read one frame. `Ok(None)` when the peer closed the stream before a frame began; a frame cut
/// short, or one announcing more than the protocol allows, is an error.
pub(crate) fn read_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    match input.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let len = u64::from(u32::from_le_bytes(header));
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes exceeds the {MAX_FRAME_BYTES} byte limit"),
        ));
    }
    // Grown as bytes arrive, so a header that lies about its length allocates only what was sent.
    let mut payload = Vec::new();
    input.by_ref().take(len).read_to_end(&mut payload)?;
    if u64::try_from(payload.len()) != Ok(len) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the stream ended inside a frame",
        ));
    }
    Ok(Some(payload))
}

/// Serve extraction requests from `input` to `output` until `input` closes. This is the body of the
/// hidden `extract-worker` command.
pub fn serve(input: impl Read, output: impl Write) -> anyhow::Result<()> {
    let mut input = io::BufReader::new(input);
    let mut output = io::BufWriter::new(output);
    let mut applied: Option<AppliedLimits> = None;
    // Set when `worker_sandbox = "require"` could not be met: the worker then answers every request
    // with this reason and parses nothing.
    let mut refusal: Option<String> = None;
    while let Some(frame) = read_frame(&mut input).context("read an extraction request")? {
        let request: Request = decode(&frame).context("decode an extraction request")?;
        // The limits are the same on every request from a pool; apply them once, before the worker
        // reads anything it was asked to parse, and tell the parent which ones the platform really
        // accepted. The guard lives for the whole loop, because a Windows job object releases its
        // ceilings when its handle closes.
        if applied.is_none() {
            let guard = AppliedLimits::apply(request.limits);
            let sandbox = doc_sandbox::apply(&request.sandbox).unwrap_or_else(|reason| {
                refusal = Some(reason);
                Enforcement::default()
            });
            let ready = encode(&Response::Ready {
                applied: guard.applied(),
                sandbox,
            })
            .context("encode the limits the worker applied")?;
            write_frame(&mut output, &ready).context("write the limits the worker applied")?;
            applied = Some(guard);
        }
        let response = match &refusal {
            Some(reason) => Response::Failed(Failure::Document(reason.clone())),
            None => {
                inject_fault(&request.path);
                match extract_unembedded(&request.path, request.mime_type.as_deref(), &request.config) {
                    Ok(extracted) => Response::Extracted(Box::new(extracted)),
                    Err(error) => Response::Failed(error.into()),
                }
            }
        };
        let payload = encode(&response).context("encode an extraction response")?;
        write_frame(&mut output, &payload).context("write an extraction response")?;
    }
    Ok(())
}

/// Fault-injection seam, compiled only under the dev-only `test-support` feature so production
/// builds carry neither the variable nor the branch.
///
/// Value is a comma-separated list of `"<file name>"` or `"<file name>:<kind>"`; a request for a file
/// of a listed name makes the worker, before it extracts anything:
/// - `abort` (the default): kill its own process, standing in for a segfault in a native parser;
/// - `hang`: never answer, standing in for a parser that never returns;
/// - `cpu_limit`: raise `SIGXCPU`, the signal `RLIMIT_CPU` sends when a worker reaches its ceiling;
/// - `memory_limit`: allocate until the address-space ceiling refuses, then abort, standing in for a
///   parser that exhausts the worker's memory limit;
/// - `probe_socket`: try to listen on a local TCP port and abort if the sandbox let it, then extract;
/// - `probe_write`: try to write a file in the system temporary directory, outside the worker's
///   scratch directory, and abort if the sandbox let it, then extract.
#[cfg(feature = "test-support")]
pub const TEST_FAULT_ENV: &str = "BASEMIND_TEST_FAULT_DOC_WORKER";

#[cfg(feature = "test-support")]
fn inject_fault(path: &Path) {
    let Ok(spec) = std::env::var(TEST_FAULT_ENV) else {
        return;
    };
    let Some(file) = path.file_name().and_then(|file| file.to_str()) else {
        return;
    };
    let kind = spec
        .split(',')
        .map(|entry| entry.split_once(':').unwrap_or((entry, "abort")))
        .find_map(|(name, kind)| (name == file).then_some(kind));
    match kind {
        Some("hang") => loop {
            std::thread::park();
        },
        Some("cpu_limit") => raise_cpu_limit(),
        Some("memory_limit") => exhaust_memory(),
        Some("probe_socket") => abort_if(std::net::TcpListener::bind("127.0.0.1:0").is_ok()),
        Some("probe_write") => abort_if(write_outside_scratch()),
        Some(_) => std::process::abort(),
        None => {}
    }
}

/// Abort the worker when `escaped`: the sandbox let a forbidden action through.
#[cfg(feature = "test-support")]
fn abort_if(escaped: bool) {
    if escaped {
        std::process::abort();
    }
}

/// Whether a file could be written next to the system's temporary directory's top level, which no
/// worker's scratch directory is.
#[cfg(feature = "test-support")]
fn write_outside_scratch() -> bool {
    let target = std::env::temp_dir().join(format!("basemind-sandbox-probe-{}", std::process::id()));
    let written = std::fs::write(&target, b"escaped").is_ok();
    let _ = std::fs::remove_file(&target);
    written
}

/// The signal a Unix `RLIMIT_CPU` sends when the soft ceiling is reached. Elsewhere the fault stands
/// in as an abort, which the parent reports as `worker_crashed`: only a signal plus resource usage
/// near a ceiling the worker applied is a limit kill.
#[cfg(all(feature = "test-support", unix))]
fn raise_cpu_limit() -> ! {
    // SAFETY: `raise` only delivers a signal to the calling process; `SIGXCPU`'s default action is
    // termination, and there is no signal handler installed for it.
    unsafe {
        libc::raise(libc::SIGXCPU);
    }
    std::process::abort()
}

#[cfg(all(feature = "test-support", not(unix)))]
fn raise_cpu_limit() -> ! {
    std::process::abort()
}

/// Allocate in 8 MiB blocks until the ceiling refuses one, then abort: exactly the sequence a parser
/// that outgrows its memory limit produces.
#[cfg(all(feature = "test-support", unix))]
fn exhaust_memory() -> ! {
    let mut held: Vec<Vec<u8>> = Vec::new();
    loop {
        let mut block: Vec<u8> = Vec::new();
        if block.try_reserve_exact(8 << 20).is_err() {
            std::process::abort();
        }
        block.resize(8 << 20, 0);
        held.push(block);
    }
}

#[cfg(all(feature = "test-support", not(unix)))]
fn exhaust_memory() -> ! {
    std::process::abort()
}

#[cfg(not(feature = "test-support"))]
fn inject_fault(_path: &Path) {}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::config::engine::DocSandbox;

    fn frames(payloads: &[&[u8]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for payload in payloads {
            write_frame(&mut bytes, payload).expect("write a frame");
        }
        bytes
    }

    #[test]
    fn frames_round_trip_in_order() {
        let mut stream = Cursor::new(frames(&[b"first", b"", b"third"]));
        assert_eq!(read_frame(&mut stream).unwrap().as_deref(), Some(&b"first"[..]));
        assert_eq!(read_frame(&mut stream).unwrap().as_deref(), Some(&b""[..]));
        assert_eq!(read_frame(&mut stream).unwrap().as_deref(), Some(&b"third"[..]));
        assert_eq!(read_frame(&mut stream).unwrap(), None);
    }

    #[test]
    fn a_stream_that_ends_inside_a_frame_is_an_error_not_a_close() {
        let mut bytes = frames(&[b"complete payload"]);
        bytes.truncate(bytes.len() - 3);
        let error = read_frame(&mut Cursor::new(bytes)).expect_err("truncated frame");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_header_announcing_more_than_the_limit_is_refused_before_any_allocation() {
        let header = u32::MAX.to_le_bytes().to_vec();
        let error = read_frame(&mut Cursor::new(header)).expect_err("oversized frame");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_failure_keeps_its_kind_across_the_wire() {
        let timeout: ExtractError = Failure::from(ExtractError::DocTimeout(Duration::from_secs(7))).into();
        assert!(matches!(timeout, ExtractError::DocTimeout(budget) if budget == Duration::from_secs(7)));
        let deferred: ExtractError = Failure::from(ExtractError::DocDeferred("busy".into())).into();
        assert!(matches!(deferred, ExtractError::DocDeferred(reason) if reason == "busy"));
        let other: ExtractError = Failure::from(ExtractError::ParseFailure).into();
        assert!(matches!(other, ExtractError::Document(message) if message == "tree-sitter parse failure"));
    }

    #[test]
    fn a_doc_config_survives_the_wire_unchanged() {
        let config = DocConfig {
            max_pages: 7,
            embed: false,
            embedding_preset: None,
            ..DocConfig::default()
        };
        let limits = WorkerLimits {
            memory_bytes: Some(2048 * 1024 * 1024),
            cpu_secs: Some(600),
        };
        let sandbox = SandboxSpec {
            scratch: PathBuf::from("/scratch/w1"),
            read_roots: vec![PathBuf::from("/opt/tessdata")],
            ..SandboxSpec::default()
        };
        let request = RequestRef {
            path: Path::new("a/b.pdf"),
            mime_type: Some("application/pdf"),
            config: &config,
            limits,
            sandbox: &sandbox,
        };
        let back: Request = decode(&encode(&request).expect("encode")).expect("decode");
        assert_eq!(back.path, Path::new("a/b.pdf"));
        assert_eq!(back.mime_type.as_deref(), Some("application/pdf"));
        assert_eq!(back.config.max_pages, 7);
        assert!(!back.config.embed);
        assert_eq!(back.config.max_characters, config.max_characters);
        assert_eq!(back.config.chunk_cutovers, config.chunk_cutovers);
        assert_eq!(back.config.keywords.max_keywords, config.keywords.max_keywords);
        assert_eq!(back.limits, limits, "the worker's ceilings travel with the request");
        assert_eq!(back.sandbox, sandbox, "the sandbox spec travels with the request");
    }

    #[test]
    fn serve_answers_each_request_and_stops_when_the_input_closes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.md");
        let config = DocConfig {
            embed: false,
            embedding_preset: None,
            ..DocConfig::default()
        };
        let request = encode(&RequestRef {
            path: &missing,
            mime_type: Some("text/markdown"),
            config: &config,
            limits: WorkerLimits::default(),
            sandbox: &SandboxSpec {
                mode: DocSandbox::Off,
                ..SandboxSpec::default()
            },
        })
        .expect("encode");
        let mut output = Vec::new();
        serve(Cursor::new(frames(&[&request, &request])), &mut output).expect("serve");

        let mut answers = Cursor::new(output);
        let ready: Response = decode(&read_frame(&mut answers).expect("read").expect("a ready frame")).expect("decode");
        assert!(
            matches!(&ready, Response::Ready { applied, sandbox }
                if *applied == WorkerLimits::default() && *sandbox == Enforcement::default()),
            "{ready:?}"
        );
        for _ in 0..2 {
            let frame = read_frame(&mut answers).expect("read").expect("an answer per request");
            let response: Response = decode(&frame).expect("decode");
            assert!(
                matches!(response, Response::Failed(Failure::Document(_))),
                "{response:?}"
            );
        }
        assert_eq!(
            read_frame(&mut answers).unwrap(),
            None,
            "exactly one answer per request"
        );
    }
}
