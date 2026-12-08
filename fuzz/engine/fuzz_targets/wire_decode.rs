//! A tool answer's text (compact JSON, TOON, or TOON plus a `code_grep` row block) decoded back to
//! JSON. Invariant: any text is `Ok` or an `Err` naming the line; the decoder never panics, and a
//! decoded value re-encodes without a panic.

#![no_main]

use basemind_engine::wire;
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;

const TOOLS: [&str; 8] = [
    "code_grep",
    "code_outline",
    "git_diff",
    "find_files",
    "git_log",
    "code_symbols",
    "docs_search",
    "status",
];

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    if let Ok(value) = wire::decode(&text) {
        for tool in TOOLS {
            let _ = wire::encode(tool, &value);
        }
    }
});
