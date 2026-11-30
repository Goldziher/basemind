//! The OTLP JSON Lines file exporter: every line decodes as an export request, the root span is
//! parented from `TRACEPARENT`, the size cap drops and counts, and nothing private is written.
#![cfg(feature = "otel")]

mod otel_common;

use std::path::Path;

use otel_common::{PARENT_SPAN_ID, PATH_MARKER, SYMBOL_MARKER, TRACE_ID, repo, run, traceparent};
use serde_json::Value;

fn file_env(path: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("OTEL_TRACES_EXPORTER", "file".to_string()),
        ("OTEL_METRICS_EXPORTER", "file".to_string()),
        ("BASEMIND_OTEL_FILE", path.to_string_lossy().into_owned()),
        ("TRACEPARENT", traceparent()),
    ]
}

fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{line:?} is not JSON: {error}")))
        .collect()
}

fn spans(lines: &[Value]) -> Vec<&Value> {
    lines
        .iter()
        .flat_map(|line| line["resourceSpans"].as_array().into_iter().flatten())
        .flat_map(|resource| resource["scopeSpans"].as_array().into_iter().flatten())
        .flat_map(|scope| scope["spans"].as_array().into_iter().flatten())
        .collect()
}

#[test]
fn the_file_holds_one_export_request_per_line_under_the_traceparent() {
    let repo = repo();
    let out = tempfile::tempdir().expect("tempdir");
    let path = out.path().join("traces.jsonl");
    let output = run(repo.path(), &["scan"], &file_env(&path));
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

    let lines = read_lines(&path);
    assert!(!lines.is_empty());
    assert!(
        lines.iter().all(|line| line.get("resourceSpans").is_some()),
        "{lines:#?}"
    );
    let spans = spans(&lines);
    assert!(spans.iter().all(|span| span["traceId"] == TRACE_ID), "{spans:#?}");
    let roots: Vec<_> = spans
        .iter()
        .filter(|span| span["parentSpanId"] == PARENT_SPAN_ID)
        .collect();
    assert_eq!(roots.len(), 1, "{spans:#?}");
    assert_eq!(roots[0]["name"], "basemind scan");
    assert!(spans.iter().any(|span| span["name"] == "scan_phase"));
    let last = lines.last().expect("a line");
    assert!(
        last["resourceSpans"][0]["resource"]["attributes"]
            .as_array()
            .is_some_and(|attributes| attributes.iter().all(|a| a["key"] != "basemind.otel.dropped_spans")),
        "nothing was dropped, so there is no closing count: {last}"
    );
}

#[test]
fn metrics_go_to_their_own_file_as_export_requests() {
    let repo = repo();
    let out = tempfile::tempdir().expect("tempdir");
    let path = out.path().join("traces.jsonl");
    assert!(run(repo.path(), &["scan"], &file_env(&path)).status.success());

    let lines = read_lines(&out.path().join("traces.jsonl.metrics"));
    assert!(!lines.is_empty());
    let names: Vec<&str> = lines
        .iter()
        .flat_map(|line| line["resourceMetrics"].as_array().into_iter().flatten())
        .flat_map(|resource| resource["scopeMetrics"].as_array().into_iter().flatten())
        .flat_map(|scope| scope["metrics"].as_array().into_iter().flatten())
        .filter_map(|metric| metric["name"].as_str())
        .collect();
    assert!(names.contains(&"basemind.scan.phase.duration"), "{names:?}");
    assert!(names.contains(&"basemind.scan.files"), "{names:?}");
}

#[test]
fn past_the_cap_spans_are_dropped_and_the_count_is_the_last_record() {
    let repo = repo();
    let out = tempfile::tempdir().expect("tempdir");
    let path = out.path().join("traces.jsonl");
    let mut env = file_env(&path);
    env.push(("BASEMIND_OTEL_FILE_MAX_BYTES", "4200".to_string()));
    assert!(run(repo.path(), &["scan"], &env).status.success());

    let lines = read_lines(&path);
    assert!(spans(&lines).is_empty(), "a batch past the cap is dropped whole");
    let last = lines.last().expect("the closing record");
    let attribute = last["resourceSpans"][0]["resource"]["attributes"]
        .as_array()
        .and_then(|attributes| attributes.iter().find(|a| a["key"] == "basemind.otel.dropped_spans"))
        .unwrap_or_else(|| panic!("no dropped count in {last}"));
    let dropped: u64 = attribute["value"]["intValue"]
        .as_str()
        .expect("int64 string")
        .parse()
        .expect("number");
    assert!(dropped > 0);
}

#[test]
fn the_file_carries_no_path_symbol_or_query() {
    let repo = repo();
    let out = tempfile::tempdir().expect("tempdir");
    let path = out.path().join("traces.jsonl");
    let env = file_env(&path);
    assert!(run(repo.path(), &["scan"], &env).status.success());
    run(repo.path(), &["code", "symbols", SYMBOL_MARKER], &env);
    run(repo.path(), &["code", "grep", SYMBOL_MARKER], &env);

    let root = repo.path().to_string_lossy().into_owned();
    for file in [path.clone(), out.path().join("traces.jsonl.metrics")] {
        let text = std::fs::read_to_string(&file).expect("read");
        for secret in [PATH_MARKER, SYMBOL_MARKER, root.as_str()] {
            assert!(!text.contains(secret), "`{secret}` is in {}", file.display());
        }
    }
    let allowed = ["workspace", "view", "phase", "lane", "op", "waited_ms"];
    for span in spans(&read_lines(&path)) {
        for attribute in span["attributes"].as_array().into_iter().flatten() {
            let key = attribute["key"].as_str().expect("key");
            assert!(allowed.contains(&key), "attribute `{key}` in {span}");
        }
    }
}
