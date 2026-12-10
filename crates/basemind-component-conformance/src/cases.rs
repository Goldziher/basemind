//! The suite: one case per clause of the producer contract.
//!
//! Each case runs in a session of its own, so a fault that leaves one connection unusable cannot
//! change the verdict of the next. Every case states the contract as `producer.rs` documents it —
//! a host mistake answers a status and leaves the connection usable, a broken frame or a first
//! frame that is not `describe` ends the loop — and reports the status, bytes or descriptor it
//! observed when reality differs.

use alef_component_runtime::stdio::{MAX_FRAME_SIZE, STDIO_BINARY_PROTOCOL_VERSION};
use basemind_component_protocol::sidecar::{CONTRACT, METHOD_CALL, pack_call};
use basemind_component_protocol::{ModuleIndex, Request, Response, decode_describe};

use crate::error::CaseError;
use crate::identity::{Identity, validate_identity};
use crate::session::Session;

/// One case of the suite.
pub struct Case {
    /// The case's name, as the runner prints it.
    pub name: &'static str,
    /// The check, run against a fresh session.
    pub run: fn(&mut Session, &Identity) -> Result<(), CaseError>,
}

/// Every case, in the order the runner reports them.
///
/// The table is the extension point: a component with more than the shared contract to prove (an
/// engine-specific answer that must be deterministic, a corpus it must report reading) keeps those
/// checks in its own crate against [`Session`], which exposes the raw framing the shared cases
/// need. Nothing here is generic over a component kind, because the shared clauses are the ones
/// every component owes.
pub fn cases() -> &'static [Case] {
    CASES
}

static CASES: &[Case] = &[
    Case {
        name: "handshake",
        run: handshake,
    },
    Case {
        name: "unknown_method",
        run: unknown_method,
    },
    Case {
        name: "short_payload",
        run: short_payload,
    },
    Case {
        name: "undecodable_header",
        run: undecodable_header,
    },
    Case {
        name: "second_describe",
        run: second_describe,
    },
    Case {
        name: "garbage_frame",
        run: garbage_frame,
    },
    Case {
        name: "oversize_frame",
        run: oversize_frame,
    },
    Case {
        name: "deterministic",
        run: deterministic,
    },
];

/// The handshake: the descriptor repeats the identity the manifest declares and the basemind
/// contract, and the component's own `Describe` passes the rule the host applies before a call.
fn handshake(session: &mut Session, identity: &Identity) -> Result<(), CaseError> {
    let descriptor = session.handshake()?;
    if descriptor.component_id != identity.component {
        return Err(CaseError::failed(format!(
            "the descriptor names component {:?}, the manifest declares {:?}",
            descriptor.component_id, identity.component
        )));
    }
    if descriptor.component_version != identity.version {
        return Err(CaseError::failed(format!(
            "the descriptor declares version {:?}, the manifest declares {:?}",
            descriptor.component_version, identity.version
        )));
    }
    if descriptor.protocol_version != STDIO_BINARY_PROTOCOL_VERSION {
        return Err(CaseError::failed(format!(
            "the descriptor declares protocol_version {}, the session negotiated the binary framing ({STDIO_BINARY_PROTOCOL_VERSION})",
            descriptor.protocol_version
        )));
    }
    // The producer derives the descriptor from the verified manifest instead of baking identity
    // into the binary, so a descriptor that disagrees with the manifest is a component alef's
    // install would refuse; the suite proves the derivation against a manifest it wrote itself.
    let manifest = session.manifest();
    if descriptor.feature_set_hash != manifest.identity.feature_hash {
        return Err(CaseError::failed(format!(
            "the descriptor's feature_set_hash is {:?}, the manifest declares {:?}",
            descriptor.feature_set_hash, manifest.identity.feature_hash
        )));
    }
    if descriptor.abi_major != manifest.abi_version {
        return Err(CaseError::failed(format!(
            "the descriptor's ABI major is {}, the manifest declares {}",
            descriptor.abi_major, manifest.abi_version
        )));
    }
    if descriptor.provides != manifest.provides {
        return Err(CaseError::failed(format!(
            "the descriptor provides {:?}, the manifest declares {:?}",
            descriptor.provides, manifest.provides
        )));
    }
    if !descriptor.provides.iter().any(|provided| provided.contract == CONTRACT) {
        let named: Vec<&str> = descriptor
            .provides
            .iter()
            .map(|provided| provided.contract.as_str())
            .collect();
        return Err(CaseError::failed(format!(
            "the descriptor provides {named:?}, the host expects the {CONTRACT:?} contract"
        )));
    }
    let describe = session.describe_call(1)?;
    validate_identity(identity, &describe)?;
    Ok(())
}

/// A method the contract does not serve answers a nonzero status, and the connection stays usable.
fn unknown_method(session: &mut Session, _identity: &Identity) -> Result<(), CaseError> {
    session.handshake()?;
    session.send_call(1, "nope", &[])?;
    let answer = session.answer_for(1)?;
    if answer.status == 0 {
        return Err(CaseError::failed(
            "a call for the unknown method \"nope\" answered status 0, so the host cannot tell a refusal from an answer",
        ));
    }
    expect_usable(session, 2)
}

/// A `call` payload too short to carry its header length answers a status, and the connection
/// stays usable.
fn short_payload(session: &mut Session, _identity: &Identity) -> Result<(), CaseError> {
    session.handshake()?;
    session.send_call(1, METHOD_CALL, &[0x00, 0x01])?;
    let answer = session.answer_for(1)?;
    if answer.status == 0 {
        return Err(CaseError::failed(
            "a 2-byte call payload answered status 0, so the host cannot tell a refusal from an answer",
        ));
    }
    expect_usable(session, 2)
}

/// A call whose header does not decode answers a nonzero status rather than an answer, and the
/// connection stays usable. Both headers are checked: the request header inside the payload (which
/// only the component can reject) and alef's contract/method header (which the producer rejects).
fn undecodable_header(session: &mut Session, _identity: &Identity) -> Result<(), CaseError> {
    session.handshake()?;
    let payload = pack_call(&[0xFF; 8], &[]).map_err(|error| CaseError::failed(error.to_string()))?;
    session.send_call(1, METHOD_CALL, &payload)?;
    let answer = session.answer_for(1)?;
    if answer.status == 0 {
        return Err(CaseError::failed(
            "a call whose 8-byte request header is 0xFF answered status 0, so an undecodable request reads as a successful call",
        ));
    }
    // The contract length claims 5 bytes and 1 follows, so alef's own header does not decode.
    session.send_call_with_header(2, &[0x05, 0x00, b'a'], &[])?;
    let answer = session.answer_for(2)?;
    if answer.status == 0 {
        return Err(CaseError::failed(
            "a call header whose contract length overruns it answered status 0",
        ));
    }
    expect_usable(session, 3)
}

/// `describe` sent again on the same connection answers the component's own description, twice
/// byte-identically, and leaves the connection usable.
///
/// The producer serves `describe` as a call method (`dispatch` in `producer.rs`), so on a
/// protocol-2 connection — the one this harness negotiates — a second describe is a normal call,
/// not a second handshake. The handshake envelope itself is protocol 1: `serve_json` refuses a
/// second one with status 1 and keeps the connection, which is what a protocol-1 host sees and
/// what the producer's own tests pin. A protocol-2 connection reads binary frames after the
/// handshake, so the envelope is not reachable here and the case asserts the call form.
fn second_describe(session: &mut Session, identity: &Identity) -> Result<(), CaseError> {
    session.handshake()?;
    let first = session.describe_raw(1)?.ok()?;
    let second = session.describe_raw(2)?.ok()?;
    if first != second {
        return Err(CaseError::failed(format!(
            "two `describe` calls on one connection answered {} and {} bytes",
            first.len(),
            second.len()
        )));
    }
    let describe = decode_describe(&first).map_err(|error| CaseError::decode("describe answer", error))?;
    validate_identity(identity, &describe)?;
    expect_usable(session, 3)
}

/// A frame body that is not an envelope ends the loop, and the child is reaped within the
/// deadline. The garbage is the first frame, because the handshake is the one frame the producer
/// parses as JSON; nothing here waits on a read the child will never answer.
fn garbage_frame(session: &mut Session, _identity: &Identity) -> Result<(), CaseError> {
    expect_running(session)?;
    session.send_frame(&[0xFF; 8])?;
    let status = session.ended()?;
    if status.success() {
        return Err(CaseError::failed(
            "the component exited 0 after a frame that is not a JSON envelope; a broken frame must end it nonzero",
        ));
    }
    Ok(())
}

/// A frame length above `MAX_FRAME_SIZE` ends the loop before anything is allocated, and the child
/// is reaped within the deadline.
fn oversize_frame(session: &mut Session, _identity: &Identity) -> Result<(), CaseError> {
    expect_running(session)?;
    let declared = u32::try_from(MAX_FRAME_SIZE + 1).expect("16 MiB fits a u32");
    session.send_raw(&declared.to_le_bytes())?;
    let status = session.ended()?;
    if status.success() {
        return Err(CaseError::failed(format!(
            "the component exited 0 after a frame declaring {declared} bytes, over the {MAX_FRAME_SIZE}-byte limit"
        )));
    }
    Ok(())
}

/// The child was alive when the broken frame was sent, so a component that never started cannot
/// pass this case by exiting. (A start failure still fails `handshake`, which every run reports.)
fn expect_running(session: &mut Session) -> Result<(), CaseError> {
    if session.running()? {
        return Ok(());
    }
    Err(CaseError::failed(
        "the component had already exited when the frame was sent, so the case proves nothing about a broken frame",
    ))
}

/// Two fresh processes answer the same describe handshake and the same request with the same
/// bytes. A component that folds an address, a timestamp or a hash map's iteration order into an
/// answer fails here instead of making the host's blobs differ between two identical scans.
fn deterministic(session: &mut Session, _identity: &Identity) -> Result<(), CaseError> {
    let first = record(session)?;
    let mut fresh = session.fresh()?;
    let second = record(&mut fresh)?;
    for ((what, left), (_, right)) in first.iter().zip(&second) {
        if left != right {
            return Err(CaseError::failed(format!(
                "two fresh processes answered {what} differently: {} bytes against {} bytes",
                left.len(),
                right.len()
            )));
        }
    }
    Ok(())
}

/// What a determinism comparison holds: the handshake's payload and one fixed request's answer.
fn record(session: &mut Session) -> Result<Vec<(&'static str, Vec<u8>)>, CaseError> {
    session.handshake()?;
    let descriptor = session.descriptor_bytes().to_vec();
    let answer = session.call_raw(
        1,
        &Request::Index(ModuleIndex {
            files: vec!["app.py".to_string(), "pkg/mod.py".to_string()],
        }),
    )?;
    Ok(vec![("the describe handshake", descriptor), ("Index", answer.record())])
}

/// The connection still serves after a refusal: an empty `Index` must answer `Indexed`.
fn expect_usable(session: &mut Session, id: u64) -> Result<(), CaseError> {
    let answer = session.call(id, &Request::Index(ModuleIndex { files: Vec::new() }))?;
    if answer != Response::Indexed {
        return Err(CaseError::failed(format!(
            "the connection no longer serves after a refusal: Index answered {answer:?}"
        )));
    }
    Ok(())
}
