//! One component process, and the frames swapped with it.
//!
//! A pipe has no read timeout, so a component that stops answering would block the harness — and
//! CI — for as long as the case ran. Every read therefore runs on a short-lived thread that hands
//! the frame back over a channel, and the session waits on that channel for at most its deadline.
//! A read that misses the deadline leaves the reader behind in the stuck thread; the session
//! reports it, and `Drop` kills the child, which closes the pipe and lets the thread end.

use std::io::{BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use alef_component_runtime::ComponentManifest;
use alef_component_runtime::stdio::{
    BinaryFrame, BinaryFrameKind, STDIO_PROTOCOLS_ENV, StdioDescriptor, StdioRequest, StdioResponse,
    decode_response_header, encode_call_header, read_binary_frame, read_frame, write_binary_frame, write_frame,
};
use basemind_component_protocol::producer::MANIFEST_ENV;
use basemind_component_protocol::sidecar::{CONTRACT, METHOD_CALL, METHOD_DESCRIBE, pack_call};
use basemind_component_protocol::{Describe, Request, decode_describe, decode_response, encode_request};
use tempfile::TempDir;

use crate::error::CaseError;
use crate::identity::{Identity, manifest};

/// The longest any single read or process exit may take before the case is failed.
///
/// Sized for a component that builds a large index on `Index` (ty's resolver constructs its
/// database there) and still short enough that a wedged one fails one case rather than the run.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(15);

/// How long [`Session::ended`] waits between polls of the child.
const POLL: Duration = Duration::from_millis(25);

/// The protocol list the harness advertises, so a sidecar selects the binary framing.
const PROTOCOLS: &str = "1,2";

/// How to start one component: the binary, the identity its manifest declares, the deadline, and
/// any extra environment a test asks for.
#[derive(Debug, Clone)]
pub struct Launcher {
    binary: PathBuf,
    identity: Identity,
    deadline: Duration,
    env: Vec<(String, String)>,
}

impl Launcher {
    /// Launch `binary` as the component `identity` names.
    pub fn new(binary: impl Into<PathBuf>, identity: Identity) -> Self {
        Self {
            binary: binary.into(),
            identity,
            deadline: DEFAULT_DEADLINE,
            env: Vec::new(),
        }
    }

    /// Bound every read and the child's exit by `deadline`.
    #[must_use]
    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Pass `key=value` to the child, for a component that selects test behaviour from its
    /// environment. Alef clears a sidecar's environment to an allowlist, so an installed component
    /// never sees a variable set here: only a test that spawns the binary itself can.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The identity every session started from this launcher claims.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// Start one process, with a manifest written into a temp dir this session owns.
    ///
    /// The manifest path travels as `BASEMIND_COMPONENT_MANIFEST`, so the sidecar reads it instead
    /// of looking beside its executable: a build tree has no installed manifest.
    ///
    /// # Errors
    ///
    /// [`CaseError::Io`] when the temp dir, manifest or child cannot be created, and
    /// [`CaseError::Json`] if the manifest does not encode.
    pub fn start(&self) -> Result<Session, CaseError> {
        let directory = TempDir::new()?;
        let manifest_path = directory.path().join("component.json");
        let manifest = manifest(&self.identity);
        std::fs::write(&manifest_path, alef_component_runtime::canonical_json(&manifest)?)?;
        let mut command = Command::new(&self.binary);
        command
            .env(MANIFEST_ENV, &manifest_path)
            .env(STDIO_PROTOCOLS_ENV, PROTOCOLS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let mut child = command.spawn()?;
        let stdin = BufWriter::new(child.stdin.take().expect("a piped stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("a piped stdout"));
        Ok(Session {
            launcher: self.clone(),
            child,
            stdin,
            stdout: Some(stdout),
            _directory: directory,
            manifest,
            descriptor: None,
            descriptor_bytes: Vec::new(),
        })
    }
}

/// One answer frame, decoded as far as its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The request id the answer carries; it must equal the call's.
    pub id: u64,
    /// The ABI status: `0` is success, anything else is the component's or the host's refusal.
    pub status: i32,
    /// The payload: the encoded [`basemind_component_protocol::Response`] on status `0`, else the
    /// failure's message bytes.
    pub payload: Vec<u8>,
}

impl Answer {
    /// The payload of a successful answer, or a failure naming the status and the component's
    /// message.
    ///
    /// # Errors
    ///
    /// [`CaseError::Failed`] when the status is nonzero.
    pub fn ok(self) -> Result<Vec<u8>, CaseError> {
        if self.status == 0 {
            return Ok(self.payload);
        }
        Err(CaseError::failed(format!(
            "request {} answered status {}: {}",
            self.id,
            self.status,
            String::from_utf8_lossy(&self.payload)
        )))
    }

    /// The answer as the bytes a determinism comparison compacts: its status, then its payload.
    pub fn record(&self) -> Vec<u8> {
        let mut record = self.status.to_le_bytes().to_vec();
        record.extend_from_slice(&self.payload);
        record
    }
}

/// Which framing the next frame on the connection carries.
#[derive(Debug, Clone, Copy)]
enum Framing {
    /// Protocol 1: a four-byte length and a JSON envelope. Only the handshake uses it.
    Json,
    /// Protocol 2: alef's binary frame.
    Binary,
}

/// One frame read off a connection.
enum Frame {
    /// A protocol-1 JSON frame body.
    Json(Vec<u8>),
    /// A protocol-2 binary frame.
    Binary(BinaryFrame),
}

/// A live component process: its pipes, the manifest it read, and the identity it was spawned as.
#[derive(Debug)]
pub struct Session {
    launcher: Launcher,
    child: Child,
    stdin: BufWriter<std::process::ChildStdin>,
    /// Taken for the duration of a read so the reader can move into the watcher thread; `None`
    /// only after a read missed its deadline.
    stdout: Option<BufReader<ChildStdout>>,
    /// Kept for the child's lifetime: the sidecar reads the manifest while it starts.
    _directory: TempDir,
    /// The manifest the child read, so a case can check the descriptor against it.
    manifest: ComponentManifest,
    descriptor: Option<StdioDescriptor>,
    descriptor_bytes: Vec<u8>,
}

impl Session {
    /// alef's describe handshake: one protocol-1 JSON frame, answered from the manifest.
    ///
    /// # Errors
    ///
    /// [`CaseError::Timeout`] when the answer misses the deadline, [`CaseError::Failed`] when it
    /// carries a nonzero status or a body that is not a descriptor.
    pub fn handshake(&mut self) -> Result<StdioDescriptor, CaseError> {
        if let Some(descriptor) = &self.descriptor {
            return Ok(descriptor.clone());
        }
        let frame = serde_json::to_vec(&StdioRequest::Describe)?;
        write_frame(&mut self.stdin, &frame)?;
        let answer = self.read_envelope()?;
        if answer.status != 0 {
            return Err(CaseError::failed(format!(
                "the describe handshake answered status {}: {}",
                answer.status,
                String::from_utf8_lossy(&answer.payload)
            )));
        }
        let descriptor = parse_descriptor(&answer.payload)?;
        self.descriptor_bytes.clone_from(&answer.payload);
        self.descriptor = Some(descriptor.clone());
        Ok(descriptor)
    }

    /// The descriptor the handshake answered, when it has run.
    pub fn descriptor(&self) -> Option<&StdioDescriptor> {
        self.descriptor.as_ref()
    }

    /// The manifest the child was started with: the identity and the provides entries its
    /// descriptor must repeat.
    pub fn manifest(&self) -> &ComponentManifest {
        &self.manifest
    }

    /// The handshake's payload bytes, which [`Session::handshake`] keeps for a determinism
    /// comparison.
    pub fn descriptor_bytes(&self) -> &[u8] {
        &self.descriptor_bytes
    }

    /// The child's process id, for a test that measures its resident set.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Start a sibling process from the same launcher, leaving this connection alone.
    ///
    /// # Errors
    ///
    /// As [`Launcher::start`].
    pub fn fresh(&self) -> Result<Self, CaseError> {
        self.launcher.start()
    }

    /// Send one protocol-1 frame body, which is how a case can break the framing on purpose.
    ///
    /// # Errors
    ///
    /// [`CaseError::Frame`] when the frame cannot be written, including when it is over
    /// `MAX_FRAME_SIZE`.
    pub fn send_frame(&mut self, body: &[u8]) -> Result<(), CaseError> {
        write_frame(&mut self.stdin, body)?;
        Ok(())
    }

    /// Write bytes to the child verbatim, with no framing at all: what a case needs to declare a
    /// frame length the producer must refuse before it allocates.
    ///
    /// # Errors
    ///
    /// [`CaseError::Io`] when the write fails.
    pub fn send_raw(&mut self, bytes: &[u8]) -> Result<(), CaseError> {
        self.stdin.write_all(bytes)?;
        self.stdin.flush()?;
        Ok(())
    }

    /// Send a call frame for `method` with `payload`.
    ///
    /// # Errors
    ///
    /// [`CaseError::Frame`] when the call header does not encode or the frame cannot be written.
    pub fn send_call(&mut self, id: u64, method: &str, payload: &[u8]) -> Result<(), CaseError> {
        let header = encode_call_header(CONTRACT, method)?;
        self.send_call_with_header(id, &header, payload)
    }

    /// Send a call frame whose alef header is `header` verbatim, so a case can hand the sidecar a
    /// header that does not decode.
    ///
    /// # Errors
    ///
    /// [`CaseError::Frame`] when the frame cannot be written, including when it is over the frame
    /// limits.
    pub fn send_call_with_header(&mut self, id: u64, header: &[u8], payload: &[u8]) -> Result<(), CaseError> {
        write_binary_frame(&mut self.stdin, BinaryFrameKind::Call, id, header, payload)?;
        Ok(())
    }

    /// Read the next answer frame.
    ///
    /// # Errors
    ///
    /// [`CaseError::Timeout`] when it misses the deadline, and [`CaseError::Frame`] when the child
    /// sent something that is not a response frame or ended the stream (which is how a case
    /// observes a component that died).
    /// Read the answer to request `id`, refusing one that carries a different id.
    ///
    /// # Errors
    ///
    /// [`CaseError::Failed`] when the answer's id is not `id`, plus [`Session::answer`].
    pub fn answer_for(&mut self, id: u64) -> Result<Answer, CaseError> {
        let answer = self.answer()?;
        if answer.id != id {
            return Err(CaseError::failed(format!(
                "request {id} was answered as request {}: a host would pair the reply with the wrong call",
                answer.id
            )));
        }
        Ok(answer)
    }

    pub fn answer(&mut self) -> Result<Answer, CaseError> {
        let frame = match self.read_within(Framing::Binary, "an answer frame")? {
            Frame::Binary(frame) => frame,
            Frame::Json(_) => {
                return Err(CaseError::failed(
                    "a JSON frame arrived where the negotiated protocol carries binary frames",
                ));
            }
        };
        if frame.kind != BinaryFrameKind::Response {
            return Err(CaseError::failed(format!(
                "the component sent a {:?} frame where a response was expected",
                frame.kind
            )));
        }
        let status = decode_response_header(&frame.header)?;
        Ok(Answer {
            id: frame.id,
            status,
            payload: frame.payload,
        })
    }

    /// Send `request` and read its answer without decoding it.
    ///
    /// # Errors
    ///
    /// [`CaseError::Decode`] when the request does not encode, plus [`Session::send_call`] and
    /// [`Session::answer`].
    pub fn call_raw(&mut self, id: u64, request: &Request) -> Result<Answer, CaseError> {
        let header = encode_request(request).map_err(|error| CaseError::decode("request", error))?;
        let payload = pack_call(&header, &[]).map_err(|error| CaseError::failed(error.to_string()))?;
        self.send_call(id, METHOD_CALL, &payload)?;
        self.answer_for(id)
    }

    /// Send `request` and decode its answer.
    ///
    /// # Errors
    ///
    /// [`Session::call_raw`] for the exchange, [`CaseError::Failed`] for a nonzero status, and
    /// [`CaseError::Decode`] when the payload is not a [`basemind_component_protocol::Response`].
    pub fn call(&mut self, id: u64, request: &Request) -> Result<basemind_component_protocol::Response, CaseError> {
        let payload = self.call_raw(id, request)?.ok()?;
        decode_response(&payload).map_err(|error| CaseError::decode("response", error))
    }

    /// Send `describe` as a call and read its raw answer.
    ///
    /// The handshake is answered once from the manifest; this is the contract's own `describe`
    /// method, which the producer serves like any other.
    ///
    /// # Errors
    ///
    /// [`Session::send_call`] and [`Session::answer`].
    pub fn describe_raw(&mut self, id: u64) -> Result<Answer, CaseError> {
        self.send_call(id, METHOD_DESCRIBE, &[])?;
        self.answer_for(id)
    }

    /// Send `describe` as a call and decode the component's own description.
    ///
    /// # Errors
    ///
    /// [`Session::describe_raw`], plus [`CaseError::Failed`] for a nonzero status and
    /// [`CaseError::Decode`] for a payload that is not a [`Describe`].
    pub fn describe_call(&mut self, id: u64) -> Result<Describe, CaseError> {
        let payload = self.describe_raw(id)?.ok()?;
        decode_describe(&payload).map_err(|error| CaseError::decode("describe answer", error))
    }

    /// Whether the child is still running.
    ///
    /// A case that expects the child to die on a frame checks this before it sends: a child that
    /// already exited would otherwise "end" for a reason the case did not test.
    ///
    /// # Errors
    ///
    /// [`CaseError::Io`] when the process status cannot be read.
    pub fn running(&mut self) -> Result<bool, CaseError> {
        Ok(self.child.try_wait()?.is_none())
    }

    /// Wait for the child to exit, and report how it exited.
    ///
    /// # Errors
    ///
    /// [`CaseError::Timeout`] when it is still running at the deadline — the case must not hang
    /// because a component ignored a broken frame — and [`CaseError::Io`] when waiting fails.
    pub fn ended(&mut self) -> Result<ExitStatus, CaseError> {
        let deadline = Instant::now() + self.launcher.deadline;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(CaseError::Timeout {
                    what: "the component process to exit".to_string(),
                    deadline: self.launcher.deadline,
                });
            }
            std::thread::sleep(POLL);
        }
    }

    /// Read one protocol-1 envelope, which only the handshake is.
    fn read_envelope(&mut self) -> Result<StdioResponse, CaseError> {
        let bytes = match self.read_within(Framing::Json, "the describe answer")? {
            Frame::Json(bytes) => bytes,
            Frame::Binary(_) => return Err(CaseError::failed("a binary frame arrived during the handshake")),
        };
        serde_json::from_slice(&bytes).map_err(|error| CaseError::decode("describe envelope", error))
    }

    /// Read one frame of `framing`, bounded by the deadline; see the module docs for why the read
    /// runs on its own thread.
    fn read_within(&mut self, framing: Framing, what: &'static str) -> Result<Frame, CaseError> {
        let deadline = self.launcher.deadline;
        let reader = self.stdout.take().ok_or_else(|| {
            CaseError::failed(format!(
                "there is no answer to {what}: an earlier read missed its {deadline:?} deadline, so the \
                 connection is no longer readable"
            ))
        })?;
        let (answers, answer) = channel();
        std::thread::spawn(move || {
            let mut reader = reader;
            let frame = match framing {
                Framing::Json => read_frame(&mut reader).map(Frame::Json),
                Framing::Binary => read_binary_frame(&mut reader).map(Frame::Binary),
            };
            // The reader travels back with the frame so a connection that answered in time stays
            // usable; a session whose reader never comes back has already failed.
            let _ = answers.send((frame, reader));
        });
        match answer.recv_timeout(deadline) {
            Ok((frame, reader)) => {
                self.stdout = Some(reader);
                Ok(frame?)
            }
            Err(RecvTimeoutError::Timeout) => Err(CaseError::Timeout {
                what: what.to_string(),
                deadline,
            }),
            Err(RecvTimeoutError::Disconnected) => {
                Err(CaseError::failed(format!("the reader waiting for {what} failed")))
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Flushing first gives a component that exits on EOF the chance to do so cleanly; the kill
        // that follows is unconditional, because a case may end with the child wedged.
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Parse a handshake payload the way alef's own negotiation does: `max_in_flight` is the one field
/// a protocol-2 descriptor carries beyond the protocol-1 [`StdioDescriptor`] shape, and alef's type
/// denies unknown fields, so it is removed before the rest is typed.
fn parse_descriptor(payload: &[u8]) -> Result<StdioDescriptor, CaseError> {
    let mut value: serde_json::Value =
        serde_json::from_slice(payload).map_err(|error| CaseError::decode("alef descriptor", error))?;
    if let Some(object) = value.as_object_mut() {
        // Protocol 2 carries the in-flight bound alef's type does not model yet; an absent field
        // means alef's default of 1, and anything that is not a positive integer is a descriptor
        // alef would refuse, so the suite refuses it first rather than discarding the evidence.
        if let Some(in_flight) = object.remove("max_in_flight") {
            let count = in_flight
                .as_u64()
                .filter(|count| (1..=u64::from(u32::MAX)).contains(count))
                .ok_or_else(|| {
                    CaseError::failed(format!(
                        "the descriptor's max_in_flight is {in_flight}, not an integer in 1..=4294967295"
                    ))
                })?;
            let _ = count;
        }
    }
    serde_json::from_value(value).map_err(|error| CaseError::decode("alef descriptor", error))
}
