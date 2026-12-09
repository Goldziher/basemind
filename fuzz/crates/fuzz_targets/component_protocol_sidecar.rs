//! The sidecar call payload: arbitrary bytes split into header and body, then the header decoded;
//! a packed header and body always split back to themselves.

#![no_main]

use arbitrary::Arbitrary;
use basemind_component_protocol::decode_request;
use basemind_component_protocol::sidecar::{pack_call, unpack_call};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct Input {
    payload: Vec<u8>,
    header: Vec<u8>,
    body: Vec<u8>,
}

fuzz_target!(|input: Input| {
    if let Ok((header, body)) = unpack_call(&input.payload) {
        assert!(header.len() + body.len() + 4 == input.payload.len());
        let _ = decode_request(header);
    }

    let packed = pack_call(&input.header, &input.body).expect("a small header packs");
    let (header, body) = unpack_call(&packed).expect("a packed call unpacks");
    assert_eq!(header, input.header.as_slice());
    assert_eq!(body, input.body.as_slice());
    for cut in 0..(4 + input.header.len()).min(packed.len()) {
        assert!(
            unpack_call(&packed[..cut]).is_err(),
            "a cut inside the header is refused"
        );
    }
});
