//! The producer side of the protocol: the frame loop every component sidecar runs.
//!
//! A sidecar stays alive for the component's lifetime and answers alef's framed stdio transport
//! (ADR-0063). Alef generates no producer crate for an executable sidecar, so this module is the
//! SDK on top of its documented frame helpers: read the protocol-1 `describe` frame, answer alef's
//! descriptor from the verified `component.json` installed beside this executable, then dispatch
//! `call` frames to a [`BasemindComponent`].
//!
//! The descriptor repeats the manifest rather than baking identity into the binary, so a version
//! bump or a re-sign changes no code. Alef validates the descriptor against the manifest it
//! verified before spawning this process, which is why the file beside the executable is the
//! authority and not a constant.
//!
//! Failure split: an error the host can retry (an unknown contract or method, a `call` payload or
//! call header that does not decode, an answer too large for one frame) answers a nonzero status
//! and leaves the connection usable; a broken frame, EOF or a first frame that is not `describe`
//! ends the loop, and the host reaps the child.
//!
//! Requests are parsed leniently on purpose. Alef's own request type denies unknown fields, while
//! the transport spec asks a sidecar to ignore them; a field a later host adds must not end the
//! handshake. An operation the sidecar does not serve is still a protocol violation: only `describe`
//! and `call` are understood, and anything else ends the connection.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use alef_component_runtime::ComponentManifest;
use alef_component_runtime::stdio::{
    BinaryFrameKind, MAX_FRAME_SIZE, STDIO_BINARY_PROTOCOL_VERSION, STDIO_PROTOCOL_VERSION, STDIO_PROTOCOLS_ENV,
    decode_call_header, encode_response_header, read_binary_frame, read_frame, write_binary_frame, write_frame,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::sidecar::{CONTRACT, METHOD_CALL, METHOD_DESCRIBE, unpack_call};
use crate::{BasemindComponent, ComponentCallError};

/// The ABI status of a successful answer.
pub const STATUS_OK: i32 = 0;
/// The ABI status of a call the host got wrong: an unknown contract or method, a payload that does
/// not split, a call header that does not decode, or a second `describe` on one connection. The
/// component stays usable.
pub const STATUS_INVALID_ARGUMENT: i32 = 1;
/// The ABI status of a call the component itself failed to answer.
pub const STATUS_INTERNAL_ERROR: i32 = 3;

/// The manifest file alef installs beside the executable.
const MANIFEST_FILE: &str = "component.json";

/// The ABI minor this sidecar reports. Alef's manifest carries only the major (`abi_version`), so
/// the minor is a constant of the ABI the producer was built against.
const ABI_MINOR: u32 = 0;

/// A manifest is a few kilobytes; refuse anything that could not be one before reading it whole.
const MAX_MANIFEST_BYTES: u64 = 1 << 20;

/// Overrides the manifest path, for a sidecar run from a build tree instead of an install.
///
/// Alef clears the child's environment to an allowlist that does not name this variable, so an
/// installed component never sees it; only a sidecar started by hand, or one whose host passes it
/// through, can use it. Never a security hole: alef validates whatever identity the child reports
/// against the manifest alef itself verified.
pub const MANIFEST_ENV: &str = "BASEMIND_COMPONENT_MANIFEST";

/// Why a sidecar stopped serving.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// Reading the host's frames or writing the answers failed.
    #[error("sidecar transport failed: {0}")]
    Io(#[from] std::io::Error),
    /// A frame did not decode, or the stream ended.
    #[error("sidecar frame failed: {0}")]
    Frame(#[from] alef_component_runtime::ComponentError),
    /// A JSON envelope did not decode, or an answer did not encode.
    #[error("sidecar envelope failed: {0}")]
    Json(#[from] serde_json::Error),
    /// The verified manifest is missing or does not parse.
    #[error("component manifest {path} is unreadable: {source}")]
    Manifest {
        /// The path that was read.
        path: PathBuf,
        /// Why it could not be read.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The host's first frame was not `describe`.
    #[error("the host's first frame must be `describe`, not a call")]
    DescribeRequired,
    /// A frame arrived where the negotiated protocol carries the other kind.
    #[error("the host sent a {got} frame where a {expected} frame was negotiated")]
    UnexpectedFrame {
        /// The frame kind that arrived.
        got: &'static str,
        /// The frame kind the negotiated protocol carries.
        expected: &'static str,
    },
}

/// Read the verified manifest alef installed beside this executable.
///
/// `BASEMIND_COMPONENT_MANIFEST` names the file explicitly, which a test or a sidecar run from a
/// build tree needs; an installed component never sets it.
pub fn load_manifest() -> Result<ComponentManifest, ServeError> {
    let override_path = std::env::var_os(MANIFEST_ENV).map(PathBuf::from);
    // `current_exe` is `readlink("/proc/self/exe")` on Linux, which fails in a chroot without
    // `/proc`; alef starts a sidecar there from the verified path, and sets the working directory
    // to the object directory, so argv[0] and then the relative name still find the manifest.
    let executable = std::env::current_exe()
        .ok()
        .or_else(|| std::env::args_os().next().map(PathBuf::from));
    read_manifest(&manifest_path(override_path, executable.as_deref()))
}

/// Where the sidecar's manifest is: the override, else beside the executable, else the working
/// directory, which alef sets to the installed object's directory.
fn manifest_path(override_path: Option<PathBuf>, executable: Option<&Path>) -> PathBuf {
    if let Some(path) = override_path {
        return path;
    }
    match executable.and_then(Path::parent) {
        Some(directory) => directory.join(MANIFEST_FILE),
        None => PathBuf::from(MANIFEST_FILE),
    }
}

/// Parse the manifest at `path`.
///
/// A path that is not a file, or a file larger than [`MAX_MANIFEST_BYTES`], is refused with the path
/// in the message; only then is the file read.
pub fn read_manifest(path: &Path) -> Result<ComponentManifest, ServeError> {
    let unreadable = |source: Box<dyn std::error::Error + Send + Sync>| ServeError::Manifest {
        path: path.to_path_buf(),
        source,
    };
    let metadata = std::fs::metadata(path).map_err(|source| unreadable(Box::new(source)))?;
    if !metadata.is_file() {
        return Err(unreadable("it is not a file".into()));
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(unreadable(
            format!(
                "it is {} bytes, over the {MAX_MANIFEST_BYTES}-byte manifest limit",
                metadata.len()
            )
            .into(),
        ));
    }
    let bytes = std::fs::read(path).map_err(|source| unreadable(Box::new(source)))?;
    serde_json::from_slice(&bytes).map_err(|source| unreadable(Box::new(source)))
}

/// Serve `component` over this process's stdin and stdout until the host closes the connection.
///
/// Nothing here writes to stderr: a sidecar's diagnostics are its own, and alef asks it to print the
/// failure and exit nonzero rather than keep a broken connection. A `main` is therefore
/// `serve_stdio(..).unwrap_or_else(|error| { eprintln!("{error}"); exit(1) })`.
///
/// # Errors
///
/// [`ServeError`] when the manifest is missing, a frame is malformed, or the stream ends. A host
/// that follows the protocol only closes the connection when it is done, so EOF is an error the
/// caller reports and exits on.
pub fn serve_stdio(component: &dyn BasemindComponent) -> Result<(), ServeError> {
    let manifest = load_manifest()?;
    let protocols = std::env::var(STDIO_PROTOCOLS_ENV).unwrap_or_default();
    let mut reader = std::io::stdin().lock();
    let mut writer = std::io::stdout().lock();
    serve(component, &manifest, &protocols, &mut reader, &mut writer)
}

/// Serve `component` over an arbitrary pair of streams, which is what the tests drive.
///
/// `protocols` is the host's comma-separated `ALEF_STDIO_PROTOCOLS` list: this sidecar selects the
/// binary framing when it names protocol 2 and the JSON envelopes of protocol 1 otherwise.
///
/// # Errors
///
/// [`ServeError`] under the same conditions as [`serve_stdio`].
pub fn serve(
    component: &dyn BasemindComponent,
    manifest: &ComponentManifest,
    protocols: &str,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(), ServeError> {
    let version = negotiate(protocols);
    describe_once(manifest, version, reader, writer)?;
    if version == STDIO_BINARY_PROTOCOL_VERSION {
        serve_binary(component, reader, writer)
    } else {
        serve_json(component, reader, writer)
    }
}

/// The protocol version this sidecar selects: 2 when the host advertises it, else 1.
fn negotiate(protocols: &str) -> u32 {
    if protocols
        .split(',')
        .any(|offered| offered.trim().parse::<u32>() == Ok(STDIO_BINARY_PROTOCOL_VERSION))
    {
        STDIO_BINARY_PROTOCOL_VERSION
    } else {
        STDIO_PROTOCOL_VERSION
    }
}

/// Answer the one `describe` frame every connection starts with.
fn describe_once(
    manifest: &ComponentManifest,
    version: u32,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(), ServeError> {
    let frame = read_frame(reader)?;
    match serde_json::from_slice::<Envelope>(&frame)? {
        Envelope::Describe => {}
        Envelope::Call { .. } => {
            write_json_response(
                writer,
                STATUS_INVALID_ARGUMENT,
                b"`describe` must be the first frame of a connection",
            )?;
            return Err(ServeError::DescribeRequired);
        }
    }
    let descriptor = descriptor(manifest, version)?;
    write_json_response(writer, STATUS_OK, &descriptor)?;
    Ok(())
}

/// A request frame, parsed without `deny_unknown_fields`: the transport spec asks a sidecar to
/// ignore fields it does not know, so a later host cannot end the handshake with a new field.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Envelope {
    /// Start the connection.
    Describe,
    /// Invoke one method of one contract.
    Call {
        /// The contract the method belongs to.
        contract: String,
        /// The method to invoke.
        method: String,
        /// The method's payload, as the host encoded it.
        payload: Vec<u8>,
    },
}

/// The alef descriptor, built from the verified manifest so it cannot drift from it.
fn descriptor(manifest: &ComponentManifest, version: u32) -> Result<Vec<u8>, ServeError> {
    let mut value = json!({
        "protocol_version": version,
        "abi_major": manifest.abi_version,
        "abi_minor": ABI_MINOR,
        "component_id": manifest.identity.component,
        "component_version": manifest.identity.version,
        "feature_set_hash": manifest.identity.feature_hash,
        "provides": manifest.provides,
    });
    if version == STDIO_BINARY_PROTOCOL_VERSION {
        // One call at a time: the loop answers in arrival order, and a truthful declaration lets
        // a later release pipeline as many calls as it actually drains.
        value["max_in_flight"] = Value::from(1);
    }
    Ok(serde_json::to_vec(&value)?)
}

/// Protocol 1: one JSON envelope each way, a call at a time.
fn serve_json(
    component: &dyn BasemindComponent,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(), ServeError> {
    loop {
        let frame = read_frame(reader)?;
        let request: Envelope = serde_json::from_slice(&frame)?;
        let (status, payload) = match request {
            Envelope::Describe => (STATUS_INVALID_ARGUMENT, b"a connection describes itself once".to_vec()),
            Envelope::Call {
                contract,
                method,
                payload,
            } => dispatch(component, &contract, &method, &payload),
        };
        write_json_response(writer, status, &payload)?;
    }
}

/// Protocol 2: binary frames with request ids, answered in arrival order.
fn serve_binary(
    component: &dyn BasemindComponent,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(), ServeError> {
    loop {
        let frame = read_binary_frame(reader)?;
        if frame.kind != BinaryFrameKind::Call {
            return Err(ServeError::UnexpectedFrame {
                got: "response",
                expected: "call",
            });
        }
        // A header that does not decode is still answerable: the frame carries the id, and the host
        // reads a nonzero status as a failed call without reaping the child.
        let (status, payload) = match decode_call_header(&frame.header) {
            Ok((contract, method)) => within_frame(dispatch(component, contract, method, &frame.payload)),
            Err(error) => {
                let message = format!("the call header does not decode: {error}");
                (STATUS_INVALID_ARGUMENT, message.into_bytes())
            }
        };
        write_binary_frame(
            writer,
            BinaryFrameKind::Response,
            frame.id,
            &encode_response_header(status),
            &payload,
        )?;
    }
}

/// An answer larger than one frame is the component's bug; report it instead of dying, because a
/// reaped child costs a restart and the batch in flight.
fn within_frame((status, payload): (i32, Vec<u8>)) -> (i32, Vec<u8>) {
    if payload.len() <= MAX_FRAME_SIZE {
        return (status, payload);
    }
    (
        STATUS_INTERNAL_ERROR,
        format!(
            "the answer is {} bytes, over the {MAX_FRAME_SIZE}-byte frame limit",
            payload.len()
        )
        .into_bytes(),
    )
}

/// Route one call to the component. Every failure here answers a status, never ends the loop.
fn dispatch(component: &dyn BasemindComponent, contract: &str, method: &str, payload: &[u8]) -> (i32, Vec<u8>) {
    if contract != CONTRACT {
        return (
            STATUS_INVALID_ARGUMENT,
            format!("unknown contract {contract:?}; this component provides {CONTRACT:?}").into_bytes(),
        );
    }
    match method {
        METHOD_DESCRIBE => answer(component.describe()),
        METHOD_CALL => match unpack_call(payload) {
            Ok((header, body)) => answer(component.call(header, body)),
            Err(error) => (STATUS_INVALID_ARGUMENT, error.to_string().into_bytes()),
        },
        other => (
            STATUS_INVALID_ARGUMENT,
            format!("unknown method {other:?}; this component provides {METHOD_DESCRIBE:?} and {METHOD_CALL:?}")
                .into_bytes(),
        ),
    }
}

/// A component's own failure is internal: the host got the call right, the component did not.
fn answer(result: Result<Vec<u8>, ComponentCallError>) -> (i32, Vec<u8>) {
    match result {
        Ok(payload) => (STATUS_OK, payload),
        Err(error) => (STATUS_INTERNAL_ERROR, error.message.into_bytes()),
    }
}

/// Write one protocol-1 response envelope.
///
/// A protocol-1 payload travels as a JSON byte array, so it costs about four bytes per byte and can
/// outgrow the frame even when the payload itself fits. That is reported, not left to end the
/// connection: the host that needs the larger answer must offer protocol 2.
fn write_json_response(writer: &mut impl Write, status: i32, payload: &[u8]) -> Result<(), ServeError> {
    let envelope = json!({ "status": status, "payload": payload });
    let bytes = serde_json::to_vec(&envelope)?;
    if bytes.len() > MAX_FRAME_SIZE {
        let message = format!(
            "a {}-byte answer is {} bytes as a protocol-1 JSON array, over the {MAX_FRAME_SIZE}-byte frame limit; the host must offer protocol 2",
            payload.len(),
            bytes.len()
        );
        let refusal = json!({ "status": STATUS_INTERNAL_ERROR, "payload": message.into_bytes() });
        write_frame(writer, &serde_json::to_vec(&refusal)?)?;
        return Ok(());
    }
    write_frame(writer, &bytes)?;
    Ok(())
}

#[cfg(test)]
#[path = "producer_tests.rs"]
mod tests;
