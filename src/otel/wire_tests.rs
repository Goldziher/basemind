use super::*;

#[test]
fn a_varint_field_is_a_tag_and_seven_bit_groups() {
    let node = Node::new().with(1, "n", Val::I64(300));
    assert_eq!(node.to_protobuf(), [0x08, 0xac, 0x02]);
}

#[test]
fn a_negative_int64_takes_ten_bytes() {
    let node = Node::new().with(1, "n", Val::I64(-1));
    assert_eq!(node.to_protobuf().len(), 11);
}

#[test]
fn a_string_is_length_delimited() {
    let node = Node::new().with(5, "name", Val::Str("scan".into()));
    assert_eq!(node.to_protobuf(), [0x2a, 4, b's', b'c', b'a', b'n']);
}

#[test]
fn a_fixed64_is_eight_little_endian_bytes() {
    let node = Node::new().with(7, "t", Val::Fixed64(1));
    assert_eq!(node.to_protobuf(), [0x39, 1, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn a_nested_message_is_a_length_delimited_field() {
    let inner = Node::new().with(1, "k", Val::Bool(true));
    let node = Node::new().with(2, "inner", Val::Msg(inner));
    assert_eq!(node.to_protobuf(), [0x12, 2, 0x08, 1]);
}

#[test]
fn a_repeated_field_repeats_its_tag() {
    let one = Node::new().with(1, "k", Val::Bool(true));
    let two = Node::new().with(1, "k", Val::Bool(false));
    let node = Node::new().with(3, "items", Val::List(vec![one, two]));
    assert_eq!(node.to_protobuf(), [0x1a, 2, 0x08, 1, 0x1a, 2, 0x08, 0]);
}

#[test]
fn json_names_ids_in_hex_and_wide_integers_as_strings() {
    let node = Node::new()
        .with(1, "traceId", Val::Hex(vec![0xab, 0xcd]))
        .with(2, "count", Val::Fixed64(7))
        .with(3, "intValue", Val::I64(-5))
        .with(4, "kind", Val::Enum(1))
        .with(5, "ratio", Val::F64(0.5));
    assert_eq!(
        node.to_json(),
        serde_json::json!({"traceId": "abcd", "count": "7", "intValue": "-5", "kind": 1, "ratio": 0.5})
    );
}

#[test]
fn an_empty_list_is_left_out_of_the_json() {
    let node = Node::new().with(1, "spans", Val::List(Vec::new()));
    assert_eq!(node.to_json(), serde_json::json!({}));
}

#[test]
fn packed_fields_are_arrays_in_json_and_one_blob_in_protobuf() {
    let node = Node::new().with(6, "bucketCounts", Val::PackedFixed64(vec![1, 2]));
    assert_eq!(node.to_json(), serde_json::json!({"bucketCounts": ["1", "2"]}));
    assert_eq!(node.to_protobuf().len(), 2 + 16);
}
