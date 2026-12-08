//! A JSON object answer encoded for every tool and decoded back. Invariant: the text a tool sends decodes
//! (the module's contract is that `decode` reads every encoding), and decoding it does not panic.
//! The TOON encoder's `debug_assert` on a value it cannot encode is live in a fuzz build, so an
//! encoder failure shows as a crash here; triage it as the encoder rejecting a JSON value.

#![no_main]

use basemind_engine::wire;
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

const TOOLS: [&str; 10] = [
    "code_grep",
    "code_outline",
    "git_diff",
    "find_files",
    "git_log",
    "git_blame",
    "code_symbols",
    "code_refs",
    "docs_search",
    "status",
];

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(data) else {
        return;
    };
    // A tool's answer is always an object; the text of a bare array or scalar is not a contract.
    if !value.is_object() {
        return;
    }
    for tool in TOOLS {
        let text = wire::encode(tool, &value);
        assert!(
            wire::decode(&text).is_ok(),
            "decode refused the encoding of `{tool}`: {text:?}"
        );
    }
});
