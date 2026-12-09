//! The JSON shape of the daemon protocol, which the HTTP and A2A front ends share with the
//! msgpack link: every request and response decodes or is refused, and what decodes encodes.
#![no_main]

use basemind::comms::protocol::{CommsOut, CommsRequest, CommsResponse};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(request) = serde_json::from_slice::<CommsRequest>(data) {
        let _ = request.method();
        let json = serde_json::to_vec(&request).expect("a decoded request encodes as JSON");
        serde_json::from_slice::<CommsRequest>(&json).expect("an encoded request decodes");
        let packed = rmp_serde::to_vec_named(&request).expect("a decoded request encodes as msgpack");
        rmp_serde::from_slice::<CommsRequest>(&packed).expect("a msgpack request decodes");
    }
    if let Ok(response) = serde_json::from_slice::<CommsResponse>(data) {
        let json = serde_json::to_vec(&response).expect("a decoded response encodes as JSON");
        serde_json::from_slice::<CommsResponse>(&json).expect("an encoded response decodes");
    }
    let _ = serde_json::from_slice::<CommsOut>(data);
});
