//! The trace export request: one `ExportTraceServiceRequest` per batch of finished spans.

use super::wire::{Node, Val};

/// The instrumentation scope every span and metric is exported under.
pub(super) const SCOPE_NAME: &str = "basemind";

/// `SPAN_KIND_INTERNAL`.
const KIND_INTERNAL: i32 = 1;

/// An attribute value. Only the engine's allowlisted fields ever become one.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Attr {
    Str(String),
    Int(i64),
    Bool(bool),
}

/// A span that has closed and is ready to export.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FinishedSpan {
    pub(super) trace_id: [u8; 16],
    pub(super) span_id: [u8; 8],
    pub(super) parent_span_id: Option<[u8; 8]>,
    pub(super) name: String,
    pub(super) start_nanos: u64,
    pub(super) end_nanos: u64,
    pub(super) attributes: Vec<(&'static str, Attr)>,
}

/// An OTLP `KeyValue`.
pub(super) fn key_value(key: &str, value: &Attr) -> Node {
    let any = match value {
        Attr::Str(text) => Node::new().with(1, "stringValue", Val::Str(text.clone())),
        Attr::Bool(flag) => Node::new().with(2, "boolValue", Val::Bool(*flag)),
        Attr::Int(number) => Node::new().with(3, "intValue", Val::I64(*number)),
    };
    Node::new()
        .with(1, "key", Val::Str(key.to_string()))
        .with(2, "value", Val::Msg(any))
}

/// The OTLP `Resource` of `attributes`.
pub(super) fn resource(attributes: &[(String, String)], extra: &[(&str, Attr)]) -> Node {
    let pairs = attributes
        .iter()
        .map(|(key, value)| key_value(key, &Attr::Str(value.clone())))
        .chain(extra.iter().map(|(key, value)| key_value(key, value)))
        .collect();
    Node::new().with(1, "attributes", Val::List(pairs))
}

/// The `InstrumentationScope` of this tool.
pub(super) fn scope() -> Node {
    Node::new().with(1, "name", Val::Str(SCOPE_NAME.to_string())).with(
        2,
        "version",
        Val::Str(env!("CARGO_PKG_VERSION").to_string()),
    )
}

fn span(span: &FinishedSpan) -> Node {
    let mut node = Node::new().with(1, "traceId", Val::Hex(span.trace_id.to_vec())).with(
        2,
        "spanId",
        Val::Hex(span.span_id.to_vec()),
    );
    if let Some(parent) = span.parent_span_id {
        node = node.with(4, "parentSpanId", Val::Hex(parent.to_vec()));
    }
    let attributes = span
        .attributes
        .iter()
        .map(|(key, value)| key_value(key, value))
        .collect();
    node.with(5, "name", Val::Str(span.name.clone()))
        .with(6, "kind", Val::Enum(KIND_INTERNAL))
        .with(7, "startTimeUnixNano", Val::Fixed64(span.start_nanos))
        .with(8, "endTimeUnixNano", Val::Fixed64(span.end_nanos))
        .with(9, "attributes", Val::List(attributes))
}

/// The `ExportTraceServiceRequest` of `spans`, from the process described by `resource_attributes`.
pub(super) fn trace_request(resource_attributes: &[(String, String)], spans: &[FinishedSpan]) -> Node {
    let scope_spans =
        Node::new()
            .with(1, "scope", Val::Msg(scope()))
            .with(2, "spans", Val::List(spans.iter().map(span).collect()));
    let resource_spans = Node::new()
        .with(1, "resource", Val::Msg(resource(resource_attributes, &[])))
        .with(2, "scopeSpans", Val::List(vec![scope_spans]));
    Node::new().with(1, "resourceSpans", Val::List(vec![resource_spans]))
}

/// The last record of a span file: an `ExportTraceServiceRequest` with no spans whose resource
/// carries `basemind.otel.dropped_spans`, the number of spans the exporter dropped.
pub(super) fn dropped_record(resource_attributes: &[(String, String)], dropped: u64) -> Node {
    let count = i64::try_from(dropped).unwrap_or(i64::MAX);
    let resource_spans = Node::new().with(
        1,
        "resource",
        Val::Msg(resource(resource_attributes, &[(DROPPED_SPANS, Attr::Int(count))])),
    );
    Node::new().with(1, "resourceSpans", Val::List(vec![resource_spans]))
}

/// The resource attribute of the file's last record.
pub(super) const DROPPED_SPANS: &str = "basemind.otel.dropped_spans";

#[cfg(test)]
#[path = "encode_tests.rs"]
mod tests;
