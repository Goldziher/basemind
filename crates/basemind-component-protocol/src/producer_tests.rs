//! The sidecar loop over real pipes: describe, both framings, dispatch and the failure split.

use std::io::{PipeReader, PipeWriter};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use alef_component_runtime::ComponentManifest;
use alef_component_runtime::stdio::{
    BinaryFrame, BinaryFrameKind, MAX_FRAME_SIZE, StdioRequest, StdioResponse, decode_response_header,
    encode_call_header, read_binary_frame, read_frame, write_binary_frame, write_frame,
};
use serde_json::{Value, json};

use super::*;
use crate::sidecar::pack_call;

/// How a test component answers.
enum Kind {
    /// Echo the call's header and body back.
    Echo,
    /// Fail every call.
    Fail,
    /// Answer every call with these bytes.
    Answer(Vec<u8>),
}

/// A component whose answers show which call reached it.
struct Echo {
    kind: Kind,
}

impl Echo {
    fn new() -> Self {
        Self { kind: Kind::Echo }
    }

    fn failing() -> Self {
        Self { kind: Kind::Fail }
    }

    fn answering(bytes: Vec<u8>) -> Self {
        Self {
            kind: Kind::Answer(bytes),
        }
    }
}

impl BasemindComponent for Echo {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        Ok(b"basemind-describe".to_vec())
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        match &self.kind {
            Kind::Echo => {
                let mut answer = header.to_vec();
                answer.extend_from_slice(body);
                Ok(answer)
            }
            Kind::Fail => Err(ComponentCallError::new("the engine gave up")),
            Kind::Answer(bytes) => Ok(bytes.clone()),
        }
    }
}

fn manifest_json() -> Value {
    json!({
        "schema_version": 2,
        "abi_version": 1,
        "identity": {
            "crate_name": "basemind-component-resolver-python",
            "component": "resolver-python",
            "version": "0.35.0",
            "target": "aarch64-apple-darwin",
            "feature_hash": "aa".repeat(32),
            "contract_hash": "bb".repeat(32),
        },
        "provides": [{
            "contract": "basemind",
            "interface_version": 1,
            "contract_hash": "bb".repeat(32),
            "implementation": "PythonResolver",
        }],
        "features": [],
        "default_features": true,
        "library": {
            "file": "basemind-component-resolver-python",
            "sha256": "cc".repeat(32),
            "size": 4096,
        },
    })
}

fn manifest() -> ComponentManifest {
    serde_json::from_value(manifest_json()).expect("the fixture is a manifest")
}

/// One live sidecar: the host writes requests and reads answers; dropping the writer ends it.
struct Sidecar {
    host_read: PipeReader,
    host_write: PipeWriter,
    handle: JoinHandle<Result<(), ServeError>>,
}

fn start(component: Echo, protocols: &'static str) -> Sidecar {
    let (host_read, child_write) = std::io::pipe().expect("host read pipe");
    let (child_read, host_write) = std::io::pipe().expect("host write pipe");
    let manifest = manifest();
    let handle = thread::spawn(move || {
        let mut reader = child_read;
        let mut writer = child_write;
        serve(&component, &manifest, protocols, &mut reader, &mut writer)
    });
    Sidecar {
        host_read,
        host_write,
        handle,
    }
}

impl Sidecar {
    /// Describe, decoded with alef's own envelope type so a malformed answer cannot pass here and
    /// fail in the host.
    fn describe(&mut self) -> Value {
        let frame = serde_json::to_vec(&StdioRequest::Describe).expect("encode describe");
        write_frame(&mut self.host_write, &frame).expect("write describe");
        let answer = read_frame(&mut self.host_read).expect("read describe answer");
        let envelope: StdioResponse = serde_json::from_slice(&answer).expect("describe envelope");
        assert_eq!(envelope.status, 0, "describe failed");
        serde_json::from_slice(&envelope.payload).expect("descriptor json")
    }

    fn json_call(&mut self, request: &StdioRequest) -> StdioResponse {
        let frame = serde_json::to_vec(request).expect("encode call");
        write_frame(&mut self.host_write, &frame).expect("write call");
        let answer = read_frame(&mut self.host_read).expect("read call answer");
        serde_json::from_slice(&answer).expect("call envelope")
    }

    fn binary_call(&mut self, id: u64, contract: &str, method: &str, payload: &[u8]) -> BinaryFrame {
        let header = encode_call_header(contract, method).expect("call header");
        write_binary_frame(&mut self.host_write, BinaryFrameKind::Call, id, &header, payload)
            .expect("write call frame");
        read_binary_frame(&mut self.host_read).expect("read answer frame")
    }

    /// Close the host end and collect the server's verdict.
    fn finish(self) -> Result<(), ServeError> {
        drop(self.host_write);
        drop(self.host_read);
        self.handle.join().expect("the sidecar thread did not panic")
    }
}

/// The descriptor repeats the signed manifest and selects the offered framing.
#[test]
fn should_describe_itself_from_the_manifest() {
    let mut sidecar = start(Echo::new(), "1,2");
    let descriptor = sidecar.describe();
    assert_eq!(descriptor["protocol_version"], 2);
    assert_eq!(descriptor["max_in_flight"], 1);
    assert_eq!(descriptor["abi_major"], 1);
    assert_eq!(descriptor["component_id"], "resolver-python");
    assert_eq!(descriptor["component_version"], "0.35.0");
    assert_eq!(descriptor["feature_set_hash"], "aa".repeat(32));
    assert_eq!(descriptor["provides"][0]["contract"], "basemind");
    assert_eq!(descriptor["provides"][0]["contract_hash"], "bb".repeat(32));
}

/// Protocol 1 stays available to a host that does not advertise the binary framing.
#[test]
fn should_describe_protocol_one_when_the_host_offers_only_it() {
    let mut sidecar = start(Echo::new(), "");
    let descriptor = sidecar.describe();
    assert_eq!(descriptor["protocol_version"], 1);
    assert!(descriptor.get("max_in_flight").is_none());
}

/// A binary call reaches the component with its header and body split, and its id comes back.
#[test]
fn should_answer_a_binary_call_with_the_request_id_and_split_payload() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();
    let payload = pack_call(b"header", b"body").expect("pack");
    let answer = sidecar.binary_call(7, CONTRACT, METHOD_CALL, &payload);
    assert_eq!(answer.kind, BinaryFrameKind::Response);
    assert_eq!(answer.id, 7);
    assert_eq!(decode_response_header(&answer.header).expect("status"), 0);
    assert_eq!(answer.payload, b"headerbody");
}

/// Two calls in flight are answered in arrival order, each with its own status.
#[test]
fn should_answer_successive_calls_independently() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();
    let first = pack_call(b"one", b"1").expect("pack");
    let second = pack_call(b"two", b"2").expect("pack");
    let answer = sidecar.binary_call(11, CONTRACT, METHOD_CALL, &first);
    assert_eq!((answer.id, answer.payload), (11, b"one1".to_vec()));
    let answer = sidecar.binary_call(12, CONTRACT, METHOD_CALL, &second);
    assert_eq!((answer.id, answer.payload), (12, b"two2".to_vec()));
}

/// `describe` as a call is answered by the component's own description, and the handshake itself
/// happens once: a protocol-1 host that sends it again is refused without ending the connection.
#[test]
fn should_send_describe_to_the_component_and_refuse_a_second_handshake() {
    let mut sidecar = start(Echo::new(), "1");
    sidecar.describe();

    let answer = sidecar.json_call(&StdioRequest::Call {
        contract: CONTRACT.to_string(),
        method: METHOD_DESCRIBE.to_string(),
        payload: Vec::new(),
    });
    assert_eq!(answer.status, 0);
    assert_eq!(answer.payload, b"basemind-describe");

    let again = sidecar.json_call(&StdioRequest::Describe);
    assert_eq!(again.status, STATUS_INVALID_ARGUMENT);

    let payload = pack_call(b"still", b"here").expect("pack");
    let answer = sidecar.json_call(&StdioRequest::Call {
        contract: CONTRACT.to_string(),
        method: METHOD_CALL.to_string(),
        payload,
    });
    assert_eq!(answer.status, 0);
}

/// A host mistake gets a status and leaves the connection usable.
#[test]
fn should_refuse_an_unknown_contract_or_method_without_ending_the_connection() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();

    let answer = sidecar.binary_call(1, "poly", METHOD_CALL, b"");
    assert_eq!(
        decode_response_header(&answer.header).expect("status"),
        STATUS_INVALID_ARGUMENT
    );
    assert!(
        String::from_utf8_lossy(&answer.payload).contains("unknown contract"),
        "{}",
        String::from_utf8_lossy(&answer.payload)
    );

    let answer = sidecar.binary_call(2, CONTRACT, "format", b"");
    assert_eq!(
        decode_response_header(&answer.header).expect("status"),
        STATUS_INVALID_ARGUMENT
    );
    assert!(
        String::from_utf8_lossy(&answer.payload).contains("unknown method"),
        "{}",
        String::from_utf8_lossy(&answer.payload)
    );

    let payload = pack_call(b"still", b"here").expect("pack");
    let answer = sidecar.binary_call(3, CONTRACT, METHOD_CALL, &payload);
    assert_eq!(decode_response_header(&answer.header).expect("status"), 0);
    assert_eq!(answer.payload, b"stillhere");
}

/// A `call` payload that does not split is the host's mistake, not a broken frame.
#[test]
fn should_refuse_a_call_payload_that_does_not_split() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();
    let answer = sidecar.binary_call(1, CONTRACT, METHOD_CALL, b"\x08\x00");
    assert_eq!(
        decode_response_header(&answer.header).expect("status"),
        STATUS_INVALID_ARGUMENT
    );
    assert!(
        String::from_utf8_lossy(&answer.payload).contains("header length"),
        "{}",
        String::from_utf8_lossy(&answer.payload)
    );
}

/// A component's own failure is internal, and the next call still works.
#[test]
fn should_report_a_component_failure_as_internal() {
    let mut sidecar = start(Echo::failing(), "1,2");
    sidecar.describe();
    let payload = pack_call(b"h", b"b").expect("pack");
    let answer = sidecar.binary_call(1, CONTRACT, METHOD_CALL, &payload);
    assert_eq!(
        decode_response_header(&answer.header).expect("status"),
        STATUS_INTERNAL_ERROR
    );
    assert_eq!(answer.payload, b"the engine gave up");
}

/// A connection that starts with a call is refused, and the process stops.
#[test]
fn should_require_describe_as_the_first_frame() {
    let mut sidecar = start(Echo::new(), "1,2");
    let request = StdioRequest::Call {
        contract: CONTRACT.to_string(),
        method: METHOD_CALL.to_string(),
        payload: Vec::new(),
    };
    let frame = serde_json::to_vec(&request).expect("encode call");
    write_frame(&mut sidecar.host_write, &frame).expect("write call");
    let answer = read_frame(&mut sidecar.host_read).expect("read refusal");
    let envelope: StdioResponse = serde_json::from_slice(&answer).expect("refusal envelope");
    assert_eq!(envelope.status, STATUS_INVALID_ARGUMENT);
    assert!(matches!(sidecar.finish(), Err(ServeError::DescribeRequired)));
}

/// The transport spec asks a sidecar to ignore unknown fields in `describe`; a field a later host
/// adds must not end the handshake.
#[test]
fn should_ignore_an_unknown_field_in_the_describe_request() {
    let mut sidecar = start(Echo::new(), "1,2");
    let frame = serde_json::to_vec(&json!({ "op": "describe", "future_field": true })).expect("encode");
    write_frame(&mut sidecar.host_write, &frame).expect("write describe");
    let answer = read_frame(&mut sidecar.host_read).expect("read describe answer");
    let envelope: StdioResponse = serde_json::from_slice(&answer).expect("describe envelope");
    assert_eq!(envelope.status, 0);
}

/// A call header that does not decode is answered, not fatal: the frame carries the id, and the
/// host reads a nonzero status as a failed call.
#[test]
fn should_answer_a_call_header_that_does_not_decode() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();
    // A contract length past the end of the header.
    write_binary_frame(&mut sidecar.host_write, BinaryFrameKind::Call, 5, b"\x09\x00ab", b"").expect("write frame");
    let answer = read_binary_frame(&mut sidecar.host_read).expect("read answer");
    assert_eq!(answer.id, 5);
    assert_eq!(
        decode_response_header(&answer.header).expect("status"),
        STATUS_INVALID_ARGUMENT
    );
    assert!(
        String::from_utf8_lossy(&answer.payload).contains("call header"),
        "{}",
        String::from_utf8_lossy(&answer.payload)
    );

    let payload = pack_call(b"still", b"here").expect("pack");
    let answer = sidecar.binary_call(6, CONTRACT, METHOD_CALL, &payload);
    assert_eq!(decode_response_header(&answer.header).expect("status"), 0);
    assert_eq!(answer.payload, b"stillhere");
}

/// A frame the negotiated protocol does not carry ends the connection.
#[test]
fn should_stop_on_a_frame_of_the_wrong_kind() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();
    write_binary_frame(&mut sidecar.host_write, BinaryFrameKind::Response, 3, b"", b"").expect("write frame");
    assert!(matches!(
        sidecar.finish(),
        Err(ServeError::UnexpectedFrame {
            got: "response",
            expected: "call"
        })
    ));
}

/// Protocol 1 carries a call as a JSON envelope and the answer's bytes as an array.
#[test]
fn should_answer_a_protocol_one_call() {
    let mut sidecar = start(Echo::new(), "1");
    sidecar.describe();
    let payload = pack_call(b"json", b"envelope").expect("pack");
    let envelope = sidecar.json_call(&StdioRequest::Call {
        contract: CONTRACT.to_string(),
        method: METHOD_CALL.to_string(),
        payload,
    });
    assert_eq!(envelope.status, 0);
    assert_eq!(envelope.payload, b"jsonenvelope");
}

/// An answer larger than a frame is reported as the component's failure instead of ending the
/// connection, which would cost a restart and the batch in flight.
#[test]
fn should_report_a_binary_answer_larger_than_a_frame() {
    let mut sidecar = start(Echo::answering(vec![0; MAX_FRAME_SIZE + 1]), "1,2");
    sidecar.describe();
    let payload = pack_call(b"h", b"b").expect("pack");
    let answer = sidecar.binary_call(1, CONTRACT, METHOD_CALL, &payload);
    assert_eq!(
        decode_response_header(&answer.header).expect("status"),
        STATUS_INTERNAL_ERROR
    );
    assert!(
        String::from_utf8_lossy(&answer.payload).contains("frame limit"),
        "{}",
        String::from_utf8_lossy(&answer.payload)
    );
}

/// A protocol-1 answer inflates about four times as a JSON byte array, so a payload that fits a
/// frame can still overflow it; that is reported as the host needing protocol 2.
#[test]
fn should_report_a_protocol_one_answer_that_outgrows_the_frame() {
    let mut sidecar = start(Echo::answering(vec![0xFF; MAX_FRAME_SIZE / 4 + 4096]), "1");
    sidecar.describe();
    let payload = pack_call(b"h", b"b").expect("pack");
    let envelope = sidecar.json_call(&StdioRequest::Call {
        contract: CONTRACT.to_string(),
        method: METHOD_CALL.to_string(),
        payload,
    });
    assert_eq!(envelope.status, STATUS_INTERNAL_ERROR);
    let message = String::from_utf8(envelope.payload).expect("utf8");
    assert!(message.contains("protocol 2"), "{message}");
}

/// Closing the host end is an error, never a clean exit: alef reaps the child.
#[test]
fn should_report_eof_as_an_error() {
    let mut sidecar = start(Echo::new(), "1,2");
    sidecar.describe();
    let error = sidecar.finish().expect_err("EOF is not a clean exit");
    assert!(matches!(error, ServeError::Frame(_)));
    assert!(error.to_string().contains("stream closed"), "{error}");
}

/// A missing manifest names the path it read.
#[test]
fn should_name_the_path_of_an_unreadable_manifest() {
    let path = std::env::temp_dir().join("basemind-component-manifest-that-does-not-exist.json");
    let error = read_manifest(&path).expect_err("a missing manifest is an error");
    let text = error.to_string();
    assert!(text.contains("component-manifest-that-does-not-exist"), "{text}");
}

/// The manifest sits in the installed object directory, which is the executable's own directory.
#[test]
fn should_locate_the_manifest_beside_the_executable() {
    let executable = Path::new("/opt/basemind/components/sha256/abc/resolver-python");
    assert_eq!(
        manifest_path(None, Some(executable)),
        Path::new("/opt/basemind/components/sha256/abc/component.json")
    );
}

/// An explicit path wins, which is what a sidecar run from a build tree needs.
#[test]
fn should_prefer_an_explicit_manifest_path() {
    let path = PathBuf::from("/tmp/basemind-component.json");
    assert_eq!(manifest_path(Some(path.clone()), Some(Path::new("/opt/comp"))), path);
}

/// When the platform cannot report the executable's path, the working directory is the object
/// directory alef set, so the bare name still finds it.
#[test]
fn should_fall_back_to_the_working_directory_manifest() {
    assert_eq!(manifest_path(None, None), Path::new("component.json"));
}

/// A bare executable name has an empty parent, so the relative manifest name still comes out.
#[test]
fn should_locate_the_manifest_of_a_bare_executable_name() {
    assert_eq!(
        manifest_path(None, Some(Path::new("resolver-python"))),
        Path::new("component.json")
    );
}

/// A directory is named as such instead of surfacing a raw read error.
#[test]
fn should_refuse_a_manifest_that_is_not_a_file() {
    let error = read_manifest(&std::env::temp_dir()).expect_err("a directory is not a manifest");
    assert!(error.to_string().contains("is not a file"), "{error}");
}

/// A file far too large to be a manifest is refused at the stat, before it is read.
#[test]
fn should_refuse_a_manifest_over_the_size_limit() {
    let path = std::env::temp_dir().join(format!("basemind-manifest-{}.json", std::process::id()));
    let file = std::fs::File::create(&path).expect("create the oversize manifest");
    file.set_len(MAX_MANIFEST_BYTES + 1).expect("size the file");
    let error = read_manifest(&path).expect_err("an oversize manifest is refused");
    assert!(error.to_string().contains("manifest limit"), "{error}");
    let _ = std::fs::remove_file(&path);
}

/// An operation the sidecar does not serve is a protocol violation, unlike an unknown field.
#[test]
fn should_end_the_connection_on_an_operation_it_does_not_serve() {
    let mut sidecar = start(Echo::new(), "1,2");
    let frame = serde_json::to_vec(&json!({ "op": "notify" })).expect("encode");
    write_frame(&mut sidecar.host_write, &frame).expect("write frame");
    let error = sidecar.finish().expect_err("an unknown operation ends the connection");
    assert!(matches!(error, ServeError::Json(_)), "{error}");
    let text = error.to_string();
    assert!(text.contains("describe") && text.contains("call"), "{text}");
}
