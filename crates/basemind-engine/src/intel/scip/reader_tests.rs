use super::super::fixture::{Doc, def, encode_index, encode_metadata, reference};
use super::*;

const LIMITS: ReadLimits = ReadLimits {
    max_index_bytes: 1 << 20,
    max_document_bytes: 1 << 16,
};

fn sample() -> Vec<u8> {
    encode_index(
        Some(encode_metadata("scip-go", "file:///repo")),
        &[
            Doc::new("a.go", vec![def(0, 5, 8, "scip-go gomod m v1 a/Foo#")]),
            Doc::new("b.go", vec![reference(0, 0, 3, "scip-go gomod m v1 a/Foo#")]),
        ],
    )
}

fn paths(bytes: &[u8], limits: ReadLimits) -> Result<(Vec<String>, ReadSummary), VisitError<String>> {
    let mut paths = Vec::new();
    let summary = read_index(bytes, limits, |item| {
        if let Item::Document(document) = item {
            paths.push(document.relative_path.to_string());
        }
        Ok::<_, String>(Flow::Continue)
    })?;
    Ok((paths, summary))
}

#[test]
fn documents_arrive_in_order_after_the_metadata() {
    let mut seen = Vec::new();
    let summary = read_index(sample().as_slice(), LIMITS, |item| {
        match item {
            Item::Metadata(metadata) => seen.push(format!("meta:{}", metadata.tool_name)),
            Item::Document(document) => seen.push(document.relative_path.to_string()),
            Item::Malformed(_) => seen.push("malformed".to_string()),
        }
        Ok::<_, String>(Flow::Continue)
    })
    .expect("read");
    assert_eq!(seen, vec!["meta:scip-go", "a.go", "b.go"]);
    assert_eq!(summary.documents, 2);
    assert_eq!(summary.malformed_documents, 0);
    assert_eq!(summary.bytes, sample().len() as u64);
    assert!(!summary.stopped_early);
}

#[test]
fn an_index_without_metadata_is_refused() {
    let bytes = encode_index(None, &[Doc::new("a.go", Vec::new())]);
    let error = paths(&bytes, LIMITS).expect_err("refused");
    assert!(
        matches!(error, VisitError::Read(ReadError::DocumentBeforeMetadata)),
        "{error}"
    );
    let empty = paths(&[], LIMITS).expect_err("refused");
    assert!(matches!(empty, VisitError::Read(ReadError::NoMetadata)), "{empty}");
}

#[test]
fn an_index_with_an_unknown_tool_is_refused() {
    let bytes = encode_index(Some(encode_metadata("", "file:///repo")), &[]);
    let error = paths(&bytes, LIMITS).expect_err("refused");
    assert!(matches!(error, VisitError::Read(ReadError::UnknownTool)), "{error}");
}

#[test]
fn the_visitor_can_refuse_the_index_from_its_metadata() {
    let error = read_index(sample().as_slice(), LIMITS, |item| match item {
        Item::Metadata(_) => Err("outside the repository".to_string()),
        _ => Ok(Flow::Continue),
    })
    .expect_err("refused");
    assert!(
        matches!(&error, VisitError::Visit(reason) if reason == "outside the repository"),
        "{error}"
    );
}

#[test]
fn the_visitor_can_stop_early() {
    let mut count = 0;
    let summary = read_index(sample().as_slice(), LIMITS, |item| {
        if matches!(item, Item::Document(_)) {
            count += 1;
            return Ok::<_, String>(Flow::Stop);
        }
        Ok(Flow::Continue)
    })
    .expect("read");
    assert_eq!(count, 1);
    assert!(summary.stopped_early);
}

#[test]
fn a_file_over_the_index_cap_stops_the_read() {
    let bytes = sample();
    let limits = ReadLimits {
        max_index_bytes: bytes.len() as u64 - 10,
        ..LIMITS
    };
    let error = paths(&bytes, limits).expect_err("too large");
    assert!(
        matches!(error, VisitError::Read(ReadError::IndexTooLarge(_))),
        "{error}"
    );
}

#[test]
fn a_file_exactly_at_the_cap_reads() {
    let bytes = sample();
    let limits = ReadLimits {
        max_index_bytes: bytes.len() as u64,
        ..LIMITS
    };
    assert_eq!(paths(&bytes, limits).expect("read").0, vec!["a.go", "b.go"]);
}

#[test]
fn a_document_over_its_cap_is_refused_before_it_is_read() {
    let limits = ReadLimits {
        max_document_bytes: 4,
        ..LIMITS
    };
    let error = paths(&sample(), limits).expect_err("too large");
    assert!(
        matches!(error, VisitError::Read(ReadError::DocumentTooLarge(4))),
        "{error}"
    );
}

#[test]
fn a_truncated_index_is_a_framing_error() {
    let mut bytes = sample();
    bytes.truncate(bytes.len() - 20);
    let error = paths(&bytes, LIMITS).expect_err("truncated");
    assert!(matches!(error, VisitError::Read(ReadError::Framing(_))), "{error}");
}

#[test]
fn a_document_that_does_not_decode_is_skipped_and_the_next_one_reads() {
    let mut bytes = encode_index(Some(encode_metadata("scip-go", "file:///repo")), &[]);
    // A document field (2) whose payload is a string field claiming more bytes than it has.
    bytes.extend_from_slice(&[0x12, 0x03, 0x0a, 0x7f, 0x61]);
    let good = Doc::new("ok.go", Vec::new()).encode();
    bytes.push(0x12);
    bytes.push(u8::try_from(good.len()).expect("small"));
    bytes.extend_from_slice(&good);
    let mut kinds = Vec::new();
    let summary = read_index(bytes.as_slice(), LIMITS, |item| {
        kinds.push(match item {
            Item::Metadata(_) => "meta".to_string(),
            Item::Malformed(_) => "malformed".to_string(),
            Item::Document(document) => document.relative_path.to_string(),
        });
        Ok::<_, String>(Flow::Continue)
    })
    .expect("read");
    assert_eq!(kinds, vec!["meta", "malformed", "ok.go"]);
    assert_eq!(summary.malformed_documents, 1);
    assert_eq!(summary.documents, 1);
}

#[test]
fn unknown_top_level_fields_are_skipped() {
    let mut bytes = encode_index(Some(encode_metadata("scip-go", "file:///repo")), &[]);
    bytes.extend_from_slice(&[0x38, 0x07]); // field 7, varint
    bytes.extend_from_slice(&[0x45, 1, 2, 3, 4]); // field 8, fixed32
    bytes.extend_from_slice(&[0x49, 1, 2, 3, 4, 5, 6, 7, 8]); // field 9, fixed64
    bytes.extend_from_slice(&[0x52, 0x02, 0xaa, 0xbb]); // field 10, delimited
    assert_eq!(paths(&bytes, LIMITS).expect("read").0, Vec::<String>::new());
}

#[test]
fn a_group_wire_type_at_the_top_level_is_refused() {
    let mut bytes = encode_index(Some(encode_metadata("scip-go", "file:///repo")), &[]);
    bytes.push(0x0b);
    let error = paths(&bytes, LIMITS).expect_err("refused");
    assert!(
        matches!(error, VisitError::Read(ReadError::Framing(DecodeError::WireType(3)))),
        "{error}"
    );
}
