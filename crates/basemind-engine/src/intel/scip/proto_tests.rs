use super::super::fixture::{Doc, def, encode_metadata, reference};
use super::*;

#[test]
fn metadata_decodes_the_tool_and_the_root() {
    let metadata = parse_metadata(&encode_metadata("scip-go", "file:///work/repo")).expect("decode");
    assert_eq!(
        metadata,
        Metadata {
            tool_name: "scip-go".into(),
            tool_version: "0.0.1".into(),
            project_root: "file:///work/repo".into(),
        }
    );
}

#[test]
fn a_document_decodes_its_path_encoding_text_and_occurrences() {
    let encoded = Doc::new(
        "pkg/a.go",
        vec![
            def(0, 5, 8, "scip-go gomod m v1 pkg/Foo#"),
            reference(2, 1, 4, "scip-go gomod m v1 pkg/Foo#"),
        ],
    )
    .with_text("type Foo\n")
    .with_encoding(2)
    .encode();
    let document = parse_document(&encoded).expect("decode");
    assert_eq!(document.relative_path, "pkg/a.go");
    assert_eq!(document.language, "go");
    assert_eq!(document.position_encoding, PositionEncoding::Utf16);
    assert_eq!(document.text, Some(&b"type Foo\n"[..]));
    assert_eq!(document.occurrences.len(), 2);
    assert!(document.occurrences[0].is_definition());
    assert!(!document.occurrences[1].is_definition());
    assert_eq!(
        document.occurrences[1].range,
        Range {
            start_line: 2,
            start_character: 1,
            end_line: 2,
            end_character: 4
        }
    );
}

#[test]
fn a_four_number_range_keeps_both_lines() {
    let mut doc = Doc::new("a.go", vec![def(0, 0, 1, "s")]);
    doc.occurrences[0].range = vec![1, 2, 3, 4];
    let encoded = doc.encode();
    let document = parse_document(&encoded).expect("decode");
    assert_eq!(
        document.occurrences[0].range,
        Range {
            start_line: 1,
            start_character: 2,
            end_line: 3,
            end_character: 4
        }
    );
}

#[test]
fn a_malformed_range_drops_the_occurrence_and_is_counted() {
    for bad in [
        vec![1, 2],
        vec![1, 2, 3, 4, 5],
        vec![-1, 0, 1],
        vec![3, 5, 2],
        vec![2, 5, 1, 0],
    ] {
        let mut doc = Doc::new("a.go", vec![def(0, 0, 1, "s"), def(0, 0, 1, "t")]);
        doc.occurrences[0].range = bad.clone();
        let encoded = doc.encode();
        let document = parse_document(&encoded).expect("decode");
        assert_eq!(document.occurrences.len(), 1, "{bad:?}");
        assert_eq!(document.malformed_ranges, 1, "{bad:?}");
    }
}

#[test]
fn an_unknown_encoding_is_unspecified() {
    let encoded = Doc::new("a.go", Vec::new()).with_encoding(9).encode();
    let document = parse_document(&encoded).expect("decode");
    assert_eq!(document.position_encoding, PositionEncoding::Unspecified);
}

#[test]
fn a_truncated_document_is_an_error() {
    let mut encoded = Doc::new("a.go", vec![def(0, 0, 1, "s")]).encode();
    encoded.truncate(encoded.len() - 3);
    assert!(parse_document(&encoded).is_err());
}
