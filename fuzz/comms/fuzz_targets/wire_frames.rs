//! The daemon's length-delimited frame stream: a `u32` big-endian length, then a msgpack body.
//!
//! Drives the same `holds_whole_frame` gate the Unix-socket and named-pipe links use before they
//! hand a buffer to the codec, over a byte stream cut into however many frames it holds, then
//! decodes every body as a request, as a response and as a relay handshake message. Truncated frames, oversized prefixes, zero
//! length frames and interleaved garbage all land here.
#![no_main]

use basemind::comms::protocol::{CommsOut, CommsRequest};
use basemind::comms::relay::{RelayHello, RelayWelcome, decode};
use basemind::comms::transport::{MAX_FRAME_BYTES, holds_whole_frame};
use libfuzzer_sys::fuzz_target;

const PREFIX: usize = 4;

fn declared_len(buf: &[u8]) -> usize {
    u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize
}

fuzz_target!(|data: &[u8]| {
    let mut rest = data;
    loop {
        match holds_whole_frame(rest) {
            Err(_) => {
                assert!(rest.len() >= PREFIX, "an error needs a whole length prefix");
                assert!(
                    declared_len(rest) > MAX_FRAME_BYTES,
                    "only an oversized prefix is refused"
                );
                return;
            }
            Ok(false) => {
                if rest.len() >= PREFIX {
                    let len = declared_len(rest);
                    assert!(len <= MAX_FRAME_BYTES);
                    assert!(rest.len() - PREFIX < len, "a frame reported incomplete is incomplete");
                }
                return;
            }
            Ok(true) => {
                let len = declared_len(rest);
                assert!(len <= MAX_FRAME_BYTES);
                assert!(rest.len() >= PREFIX + len, "a frame reported whole is whole");
                let body = &rest[PREFIX..PREFIX + len];
                if let Ok(request) = rmp_serde::from_slice::<CommsRequest>(body) {
                    let _ = request.method();
                    let encoded = rmp_serde::to_vec_named(&request).expect("a decoded request encodes");
                    rmp_serde::from_slice::<CommsRequest>(&encoded).expect("an encoded request decodes");
                }
                let _ = rmp_serde::from_slice::<CommsOut>(body);
                let _ = decode::<RelayHello>(body);
                let _ = decode::<RelayWelcome>(body);
                rest = &rest[PREFIX + len..];
            }
        }
    }
});
