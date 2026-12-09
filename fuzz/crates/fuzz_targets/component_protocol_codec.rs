//! Arbitrary bytes into every component-protocol decoder; a decoded message must re-encode and
//! decode to itself.

#![no_main]

use basemind_component_protocol::{
    decode_describe, decode_request, decode_response, encode_describe, encode_request, encode_response,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(request) = decode_request(data) {
        let encoded = encode_request(&request).expect("a decoded request encodes");
        assert_eq!(decode_request(&encoded).expect("re-decode"), request);
    }
    if let Ok(response) = decode_response(data) {
        let encoded = encode_response(&response).expect("a decoded response encodes");
        assert_eq!(decode_response(&encoded).expect("re-decode"), response);
    }
    if let Ok(describe) = decode_describe(data) {
        let encoded = encode_describe(&describe).expect("a decoded describe encodes");
        assert_eq!(decode_describe(&encoded).expect("re-decode"), describe);
    }
});
