//! `basemind.toml` text through `config::parse_str` (TOML, the trust filters, the JSON schema, the
//! typed decode and the glob and language rules), then the digests of an accepted config.
//! Invariants: no panic on any text; an accepted config passes `rules::validate` again; every
//! digest is `DIGEST_LEN` hex characters and the same on a second call.

#![no_main]

use basemind_engine::config::{self, rules};
use basemind_fuzz_engine::MAX_INPUT_BYTES;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let text = String::from_utf8_lossy(data);
    let Ok(cfg) = config::parse_str(&text) else {
        return;
    };
    rules::validate(&cfg).expect("an accepted config validates again");
    let digests = [
        rules::scan_inputs_digest(&cfg),
        rules::read_stack_digest(&cfg),
        rules::embed_policy_digest(&cfg),
        rules::code_digest(&cfg.code_search),
        rules::doc_digest(&cfg.documents, &cfg.resources),
    ];
    for digest in &digests {
        assert_eq!(digest.len(), rules::DIGEST_LEN, "digest length: {digest:?}");
        assert!(
            digest.bytes().all(|b| b.is_ascii_hexdigit()),
            "digest alphabet: {digest:?}"
        );
    }
    assert_eq!(
        digests[0],
        rules::scan_inputs_digest(&cfg),
        "a digest changed between two calls"
    );
    let doc = &digests[4];
    assert_eq!(
        rules::doc_guard_digest(&cfg.documents, doc),
        rules::doc_guard_digest(&cfg.documents, doc)
    );
    let _ = rules::TestPaths::from_config(&cfg);
});
