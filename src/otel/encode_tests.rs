use serde_json::json;

use super::*;

fn sample() -> FinishedSpan {
    FinishedSpan {
        trace_id: [1; 16],
        span_id: [2; 8],
        parent_span_id: Some([3; 8]),
        name: "scan_phase".into(),
        start_nanos: 10,
        end_nanos: 20,
        attributes: vec![("phase", Attr::Str("extract".into()))],
    }
}

#[test]
fn a_trace_request_names_the_fields_of_the_otlp_json_encoding() {
    let resource = vec![("service.name".to_string(), "basemind".to_string())];
    let value = trace_request(&resource, &[sample()]).to_json();
    let span = &value["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["traceId"], "01".repeat(16));
    assert_eq!(span["spanId"], "02".repeat(8));
    assert_eq!(span["parentSpanId"], "03".repeat(8));
    assert_eq!(span["name"], "scan_phase");
    assert_eq!(span["startTimeUnixNano"], "10");
    assert_eq!(
        span["attributes"],
        json!([{"key": "phase", "value": {"stringValue": "extract"}}])
    );
    assert_eq!(
        value["resourceSpans"][0]["resource"]["attributes"],
        json!([{"key": "service.name", "value": {"stringValue": "basemind"}}])
    );
}

#[test]
fn a_root_span_has_no_parent_span_id() {
    let mut root = sample();
    root.parent_span_id = None;
    let value = trace_request(&[], &[root]).to_json();
    assert!(
        value["resourceSpans"][0]["scopeSpans"][0]["spans"][0]
            .get("parentSpanId")
            .is_none()
    );
}

#[test]
fn the_dropped_record_carries_the_count_in_its_resource() {
    let value = dropped_record(&[], 7).to_json();
    assert_eq!(
        value["resourceSpans"][0]["resource"]["attributes"],
        json!([{"key": DROPPED_SPANS, "value": {"intValue": "7"}}])
    );
    assert!(value["resourceSpans"][0].get("scopeSpans").is_none());
}
