//! Golden fixtures of the persisted shapes: a sample blob (`FileMapL1`) and a sample file-map record
//! (`Provenance`) serialised and compared with `format_golden.json`.
//!
//! A change to a serialised shape fails here until the fixture is updated, and the fixture records
//! the format constants the shape belongs to: changing the shape means bumping `BLOB_FORMAT` (or
//! `INDEX_FORMAT` for the group index), then copying the printed fixture over `format_golden.json`.
//! A fixture edited without a bump shows as a shape change in the diff of that file, which review
//! rejects.

use serde_json::Value;

use crate::extract::{EXTRACT_EPOCH, FileMapL1, Import, Symbol, SymbolKind, SymbolScope};
use crate::index_provenance::{Builder, OriginKind, Provenance, Revision, Step};
use crate::version::{BLOB_FORMAT, INDEX_FORMAT};

const GOLDEN: &str = include_str!("format_golden.json");
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn golden() -> Value {
    serde_json::from_str(GOLDEN).expect("the golden fixture parses")
}

fn revision() -> Revision {
    Revision {
        commit: Some(COMMIT.to_string()),
        tree: None,
        dirty: false,
    }
}

fn sample_blob() -> FileMapL1 {
    FileMapL1 {
        schema_ver: BLOB_FORMAT,
        language: "rust".to_string(),
        size_bytes: 42,
        had_errors: false,
        error_count: 0,
        symbols: vec![Symbol {
            name: "run".to_string(),
            kind: SymbolKind::Function,
            start_byte: 0,
            end_byte: 14,
            start_row: 0,
            start_col: 0,
            signature: Some("pub fn run()".to_string()),
            decorators: Vec::new(),
            scope: SymbolScope::default(),
        }],
        imports: vec![Import {
            module: Some("std::io".to_string()),
            raw: "use std::io;".to_string(),
            start_byte: 15,
            end_byte: 27,
        }],
        implementations: Vec::new(),
        rationale: Vec::new(),
        extract_epoch: EXTRACT_EPOCH,
    }
}

fn sample_provenance() -> Provenance {
    Provenance {
        revision: Some(revision()),
        builder: Builder {
            version: "0.0.0".to_string(),
            format: BLOB_FORMAT,
            extract_epoch: EXTRACT_EPOCH,
            code_digest: "code".to_string(),
            doc_digest: "doc".to_string(),
            embedding_model: "model".to_string(),
        },
        origin: OriginKind::Scanned,
        history: vec![Step {
            origin: OriginKind::Scanned,
            revision: Some(revision()),
            label: None,
            archive_digest: None,
            at: 10,
        }],
    }
}

fn current() -> Value {
    serde_json::json!({
        "index_format": INDEX_FORMAT,
        "file_map_l1": sample_blob(),
        "provenance": sample_provenance(),
    })
}

#[test]
fn the_serialised_shapes_match_the_golden_fixture() {
    let now = current();
    assert_eq!(
        now,
        golden(),
        "a persisted shape or a format constant differs from format_golden.json. A changed shape needs a bump of \
         BLOB_FORMAT (index layout: INDEX_FORMAT) and the fixture below in its place:\n{}",
        serde_json::to_string_pretty(&now).expect("render")
    );
}

#[test]
fn the_named_msgpack_encoding_carries_the_golden_fields() {
    let blob = rmp_serde::to_vec_named(&sample_blob()).expect("encode blob");
    let provenance = rmp_serde::to_vec_named(&sample_provenance()).expect("encode provenance");
    let golden = golden();
    assert_eq!(
        rmp_serde::from_slice::<Value>(&blob).expect("decode blob"),
        golden["file_map_l1"]
    );
    assert_eq!(
        rmp_serde::from_slice::<Value>(&provenance).expect("decode provenance"),
        golden["provenance"]
    );
}

#[test]
fn a_shape_change_is_caught() {
    let mut changed = sample_blob();
    changed.size_bytes += 1;
    assert_ne!(serde_json::to_value(&changed).expect("value"), golden()["file_map_l1"]);
}
