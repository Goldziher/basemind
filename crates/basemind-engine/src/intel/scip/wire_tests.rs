use super::*;

fn varint_of(bytes: &[u8]) -> Result<u64, DecodeError> {
    Cursor::new(bytes).varint()
}

#[test]
fn varints_round_trip() {
    for value in [0u64, 1, 127, 128, 300, 16_384, u64::from(u32::MAX), u64::MAX] {
        let mut out = Vec::new();
        put_varint(&mut out, value);
        assert_eq!(varint_of(&out), Ok(value), "{value}");
    }
}

#[test]
fn a_truncated_varint_is_an_error() {
    assert_eq!(varint_of(&[0x80]), Err(DecodeError::Truncated));
    assert_eq!(varint_of(&[]), Err(DecodeError::Truncated));
}

#[test]
fn a_varint_over_ten_bytes_is_refused() {
    let mut bytes = vec![0xff; 10];
    bytes.push(0x01);
    assert_eq!(varint_of(&bytes), Err(DecodeError::VarintOverflow));
}

#[test]
fn a_tenth_byte_that_overflows_64_bits_is_refused() {
    let mut bytes = vec![0xff; 9];
    bytes.push(0x02);
    assert_eq!(varint_of(&bytes), Err(DecodeError::VarintOverflow));
}

#[test]
fn a_field_header_splits_into_number_and_wire_type() {
    let mut cursor = Cursor::new(&[0x12]);
    assert_eq!(cursor.field(), Ok((2, WireType::Delimited)));
}

#[test]
fn a_group_wire_type_is_refused() {
    let mut cursor = Cursor::new(&[0x0b]);
    assert_eq!(cursor.field(), Err(DecodeError::WireType(3)));
}

#[test]
fn a_length_past_the_buffer_is_refused_before_it_is_used() {
    let mut cursor = Cursor::new(&[0x05, b'a', b'b']);
    assert_eq!(cursor.delimited(), Err(DecodeError::Length));
    let mut huge = Vec::new();
    put_varint(&mut huge, u64::MAX);
    assert_eq!(Cursor::new(&huge).delimited(), Err(DecodeError::Length));
}

#[test]
fn a_string_must_be_utf8() {
    assert_eq!(Cursor::new(&[0x01, 0xff]).string(), Err(DecodeError::Utf8));
    assert_eq!(Cursor::new(&[0x02, b'h', b'i']).string(), Ok("hi"));
}

#[test]
fn skip_steps_over_every_supported_wire_type() {
    let mut cursor = Cursor::new(&[0x01, 1, 2, 3, 4, 5, 6, 7, 8, 1, 2, 3, 4, 0x02, 9, 9]);
    cursor.skip(WireType::Varint).expect("varint");
    cursor.skip(WireType::Fixed64).expect("fixed64");
    cursor.skip(WireType::Fixed32).expect("fixed32");
    cursor.skip(WireType::Delimited).expect("delimited");
    assert!(cursor.at_end());
    assert_eq!(
        Cursor::new(&[1, 2]).skip(WireType::Fixed32),
        Err(DecodeError::Truncated)
    );
}
