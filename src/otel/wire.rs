//! A message tree for the OTLP export requests, with the two encodings OTLP defines: protobuf for
//! HTTP and JSON for the file exporter. Each message is built once, as a [`Node`] of numbered and
//! named fields, and serialised either way, so the two encodings cannot disagree about a field.

use serde_json::{Map, Number, Value};

/// The value of one field.
pub(super) enum Val {
    /// A UTF-8 string.
    Str(String),
    /// Raw bytes, a trace or span id: hex in JSON, as the OTLP JSON encoding says.
    Hex(Vec<u8>),
    /// A `fixed64` or `sfixed64`: a nanosecond timestamp, a count, an integer data point.
    Fixed64(u64),
    /// A `double`.
    F64(f64),
    /// An `int64`.
    I64(i64),
    /// A `bool`.
    Bool(bool),
    /// An enum, by number.
    Enum(i32),
    /// A nested message.
    Msg(Node),
    /// A repeated message field; an empty list is omitted.
    List(Vec<Node>),
    /// A packed repeated `fixed64`.
    PackedFixed64(Vec<u64>),
    /// A packed repeated `double`.
    PackedF64(Vec<f64>),
}

struct Field {
    number: u32,
    json: &'static str,
    value: Val,
}

/// One protobuf message: its fields in the order they were added.
#[derive(Default)]
pub(super) struct Node(Vec<Field>);

const VARINT: u32 = 0;
const FIXED64: u32 = 1;
const LEN: u32 = 2;

impl Node {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Add field `number`, called `json` in the JSON encoding.
    pub(super) fn with(mut self, number: u32, json: &'static str, value: Val) -> Self {
        self.0.push(Field { number, json, value });
        self
    }

    /// The protobuf encoding of the message.
    pub(super) fn to_protobuf(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_protobuf(&mut out);
        out
    }

    /// The OTLP JSON encoding of the message.
    pub(super) fn to_json(&self) -> Value {
        let mut object = Map::new();
        for field in &self.0 {
            if let Some(value) = field.value.json() {
                object.insert(field.json.to_string(), value);
            }
        }
        Value::Object(object)
    }

    fn write_protobuf(&self, out: &mut Vec<u8>) {
        for field in &self.0 {
            field.value.write_protobuf(field.number, out);
        }
    }
}

impl Val {
    fn json(&self) -> Option<Value> {
        Some(match self {
            Self::Str(text) => Value::String(text.clone()),
            Self::Hex(bytes) => Value::String(hex::encode(bytes)),
            Self::Fixed64(number) => Value::String(number.to_string()),
            Self::F64(number) => double_json(*number),
            Self::I64(number) => Value::String(number.to_string()),
            Self::Bool(flag) => Value::Bool(*flag),
            Self::Enum(number) => Value::Number(Number::from(*number)),
            Self::Msg(node) => node.to_json(),
            Self::List(nodes) if nodes.is_empty() => return None,
            Self::List(nodes) => Value::Array(nodes.iter().map(Node::to_json).collect()),
            Self::PackedFixed64(numbers) => {
                Value::Array(numbers.iter().map(|n| Value::String(n.to_string())).collect())
            }
            Self::PackedF64(numbers) => Value::Array(numbers.iter().copied().map(double_json).collect()),
        })
    }

    fn write_protobuf(&self, number: u32, out: &mut Vec<u8>) {
        match self {
            Self::Str(text) => length_delimited(out, number, text.as_bytes()),
            Self::Hex(bytes) => length_delimited(out, number, bytes),
            Self::Fixed64(value) => {
                tag(out, number, FIXED64);
                out.extend_from_slice(&value.to_le_bytes());
            }
            Self::F64(value) => {
                tag(out, number, FIXED64);
                out.extend_from_slice(&value.to_le_bytes());
            }
            Self::I64(value) => {
                tag(out, number, VARINT);
                varint(out, value.cast_unsigned());
            }
            Self::Bool(flag) => {
                tag(out, number, VARINT);
                varint(out, u64::from(*flag));
            }
            Self::Enum(value) => {
                tag(out, number, VARINT);
                varint(out, i64::from(*value).cast_unsigned());
            }
            Self::Msg(node) => length_delimited(out, number, &node.to_protobuf()),
            Self::List(nodes) => {
                for node in nodes {
                    length_delimited(out, number, &node.to_protobuf());
                }
            }
            Self::PackedFixed64(values) => {
                let packed: Vec<u8> = values.iter().flat_map(|value| value.to_le_bytes()).collect();
                length_delimited(out, number, &packed);
            }
            Self::PackedF64(values) => {
                let packed: Vec<u8> = values.iter().flat_map(|value| value.to_le_bytes()).collect();
                length_delimited(out, number, &packed);
            }
        }
    }
}

/// A finite double as a JSON number; a non-finite one as `0`, which JSON cannot spell otherwise.
fn double_json(value: f64) -> Value {
    Number::from_f64(value).map_or_else(|| Value::Number(Number::from(0)), Value::Number)
}

fn tag(out: &mut Vec<u8>, number: u32, wire_type: u32) {
    varint(out, u64::from((number << 3) | wire_type));
}

fn length_delimited(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
    tag(out, number, LEN);
    varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
