//! A small encoder for hand-built SCIP indexes, for the tests.
//!
//! The reader decodes by hand, so the fixtures are encoded by hand from the same `scip.proto` field
//! numbers instead of by the generated bindings: a test that built its input with the code under test
//! would agree with it whatever it did.

use super::proto::{ROLE_DEFINITION, ROLE_READ_ACCESS};
use super::wire::put_varint;

fn put_tag(out: &mut Vec<u8>, number: u32, wire: u8) {
    put_varint(out, (u64::from(number) << 3) | u64::from(wire));
}

fn put_bytes(out: &mut Vec<u8>, number: u32, payload: &[u8]) {
    put_tag(out, number, 2);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn put_number(out: &mut Vec<u8>, number: u32, value: u64) {
    put_tag(out, number, 0);
    put_varint(out, value);
}

/// One occurrence to encode.
#[derive(Clone)]
pub(super) struct Occ {
    pub range: Vec<i32>,
    pub symbol: String,
    pub roles: i32,
}

/// A definition of `symbol` on `line`, columns `start..end`.
pub(super) fn def(line: i32, start: i32, end: i32, symbol: &str) -> Occ {
    Occ {
        range: vec![line, start, end],
        symbol: symbol.to_string(),
        roles: ROLE_DEFINITION,
    }
}

/// A read reference to `symbol` on `line`, columns `start..end`.
pub(super) fn reference(line: i32, start: i32, end: i32, symbol: &str) -> Occ {
    Occ {
        range: vec![line, start, end],
        symbol: symbol.to_string(),
        roles: ROLE_READ_ACCESS,
    }
}

/// One document to encode.
#[derive(Clone)]
pub(super) struct Doc {
    pub path: String,
    pub language: String,
    pub encoding: u64,
    pub text: Option<Vec<u8>>,
    pub occurrences: Vec<Occ>,
}

impl Doc {
    pub(super) fn new(path: &str, occurrences: Vec<Occ>) -> Self {
        Self {
            path: path.to_string(),
            language: "go".to_string(),
            encoding: 1,
            text: None,
            occurrences,
        }
    }

    pub(super) fn with_text(mut self, text: &str) -> Self {
        self.text = Some(text.as_bytes().to_vec());
        self
    }

    pub(super) fn with_language(mut self, language: &str) -> Self {
        self.language = language.to_string();
        self
    }

    pub(super) fn with_encoding(mut self, encoding: u64) -> Self {
        self.encoding = encoding;
        self
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, 1, self.path.as_bytes());
        for occurrence in &self.occurrences {
            put_bytes(&mut out, 2, &encode_occurrence(occurrence));
        }
        put_bytes(&mut out, 4, self.language.as_bytes());
        if let Some(text) = &self.text {
            put_bytes(&mut out, 5, text);
        }
        put_number(&mut out, 6, self.encoding);
        out
    }
}

fn encode_occurrence(occurrence: &Occ) -> Vec<u8> {
    let mut out = Vec::new();
    let mut range = Vec::new();
    for value in &occurrence.range {
        put_varint(&mut range, u64::from_ne_bytes(i64::from(*value).to_ne_bytes()));
    }
    put_bytes(&mut out, 1, &range);
    put_bytes(&mut out, 2, occurrence.symbol.as_bytes());
    put_number(&mut out, 3, u64::try_from(occurrence.roles).unwrap_or(0));
    out
}

/// The `Metadata` message of tool `name`, with `project_root`.
pub(super) fn encode_metadata(name: &str, project_root: &str) -> Vec<u8> {
    let mut tool = Vec::new();
    put_bytes(&mut tool, 1, name.as_bytes());
    put_bytes(&mut tool, 2, b"0.0.1");
    let mut out = Vec::new();
    put_number(&mut out, 1, 0);
    put_bytes(&mut out, 2, &tool);
    put_bytes(&mut out, 3, project_root.as_bytes());
    out
}

/// A whole index: `metadata` (omitted when `None`) then `docs`, then one `external_symbols` entry so
/// a reader skipping unknown trailing fields is exercised.
pub(super) fn encode_index(metadata: Option<Vec<u8>>, docs: &[Doc]) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(metadata) = metadata {
        put_bytes(&mut out, 1, &metadata);
    }
    for doc in docs {
        put_bytes(&mut out, 2, &doc.encode());
    }
    let mut external = Vec::new();
    put_bytes(&mut external, 1, b"scip-go gomod example.com/dep v1 `dep`/Thing#");
    put_bytes(&mut out, 3, &external);
    out
}

/// The `file://` URI of `path`.
pub(super) fn file_uri(path: &std::path::Path) -> String {
    format!("file://{}", path.display())
}
