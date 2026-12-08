use serde_json::json;

use super::*;

fn histogram_of(values: &[f64]) -> Histogram {
    let mut histogram = Histogram::new();
    for value in values {
        histogram.record(*value);
    }
    histogram
}

#[test]
fn a_value_lands_in_the_first_bucket_that_holds_it() {
    let histogram = histogram_of(&[0.0005, 0.001, 0.3, 100.0]);
    assert_eq!(histogram.counts[0], 2);
    assert_eq!(histogram.counts[6], 1);
    assert_eq!(histogram.counts[BOUNDS.len()], 1);
    assert_eq!(histogram.count, 4);
    assert_eq!(histogram.max, 100.0);
}

#[test]
fn a_request_groups_the_points_of_one_metric() {
    let series = vec![
        (
            (SCAN_PHASE_DURATION, vec![("phase", "extract")]),
            Value::Histogram(histogram_of(&[0.2])),
        ),
        ((SCAN_FILES, vec![("state", "scanned")]), Value::Sum(5)),
        ((INDEX_SIZE, Vec::new()), Value::Gauge(1024)),
    ];
    let value = request(&[], &series, 1, 2).expect("a request").to_json();
    let metrics = &value["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
    let names: Vec<&str> = metrics
        .as_array()
        .expect("metrics")
        .iter()
        .map(|metric| metric["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, [SCAN_PHASE_DURATION, SCAN_FILES, INDEX_SIZE]);
    assert_eq!(metrics[1]["sum"]["isMonotonic"], true);
    assert_eq!(
        metrics[1]["sum"]["dataPoints"][0]["attributes"],
        json!([{"key": "state", "value": {"stringValue": "scanned"}}])
    );
    assert_eq!(metrics[1]["sum"]["dataPoints"][0]["asInt"], "5");
    assert_eq!(metrics[2]["gauge"]["dataPoints"][0]["asInt"], "1024");
    assert_eq!(metrics[0]["histogram"]["dataPoints"][0]["count"], "1");
}

#[test]
fn nothing_recorded_is_no_request() {
    assert!(request(&[], &[], 1, 2).is_none());
}

#[test]
fn the_embedding_metrics_carry_no_attributes() {
    let series = vec![
        ((EMBED_BATCHES, Vec::new()), Value::Sum(3)),
        (
            (EMBED_BATCH_DURATION, Vec::new()),
            Value::Histogram(histogram_of(&[0.2, 0.4])),
        ),
    ];
    let value = request(&[], &series, 1, 2).expect("a request").to_json();
    let metrics = &value["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
    assert_eq!(metrics[0]["name"], EMBED_BATCHES);
    assert_eq!(metrics[0]["unit"], "{batch}");
    assert_eq!(metrics[0]["sum"]["dataPoints"][0]["asInt"], "3");
    assert_eq!(metrics[1]["name"], EMBED_BATCH_DURATION);
    assert_eq!(metrics[1]["histogram"]["dataPoints"][0]["count"], "2");
    for metric in [&metrics[0]["sum"], &metrics[1]["histogram"]] {
        // OTLP JSON follows proto3: a repeated field with no entries is omitted, not `[]`.
        assert_eq!(
            metric["dataPoints"][0].get("attributes"),
            None,
            "a point with no labels omits the field: {metric}"
        );
    }
}
