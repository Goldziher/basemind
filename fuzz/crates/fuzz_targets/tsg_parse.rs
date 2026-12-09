//! The `.tsg` rule-file parser and checker on arbitrary text.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use tree_sitter::Language;
use tree_sitter_graph::ast::File;

const MAX_SOURCE_BYTES: usize = 16 * 1024;

static PYTHON: LazyLock<Language> = LazyLock::new(|| tree_sitter_python::LANGUAGE.into());

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_SOURCE_BYTES {
        return;
    }
    let Ok(source) = std::str::from_utf8(data) else {
        return;
    };
    let _ = File::from_str(PYTHON.clone(), source);
});
