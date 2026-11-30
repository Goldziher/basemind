//! OTLP/HTTP export of a scan: the span tree under the `TRACEPARENT` the process was started with,
//! an unreachable collector that changes nothing, and the privacy of what is posted.
#![cfg(feature = "otel")]

mod otel_common;

use std::net::TcpListener;
use std::time::{Duration, Instant};

use otel_common::{
    PARENT_SPAN_ID, PATH_MARKER, Receiver, SYMBOL_MARKER, TRACE_ID, contains, exported_spans, repo, run, traceparent,
};

fn export_env(receiver: &Receiver) -> Vec<(&'static str, String)> {
    vec![
        ("OTEL_EXPORTER_OTLP_ENDPOINT", receiver.endpoint()),
        ("OTEL_METRICS_EXPORTER", "none".to_string()),
        ("TRACEPARENT", traceparent()),
    ]
}

#[test]
fn a_scan_exports_its_span_tree_under_the_traceparent_it_was_given() {
    let repo = repo();
    let receiver = Receiver::start();
    let output = run(repo.path(), &["scan"], &export_env(&receiver));
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

    let requests = receiver.trace_requests();
    assert!(!requests.is_empty(), "the receiver took no trace request");
    for request in &requests {
        assert!(request.request_line.starts_with("POST /v1/traces"), "{request:?}");
        assert_eq!(request.header("content-type"), Some("application/x-protobuf"));
    }

    let spans = exported_spans(&receiver);
    assert!(spans.iter().all(|span| span.trace_id == TRACE_ID), "{spans:#?}");

    let roots: Vec<_> = spans
        .iter()
        .filter(|span| span.parent_span_id.as_deref() == Some(PARENT_SPAN_ID))
        .collect();
    assert_eq!(roots.len(), 1, "one root span under the given parent: {spans:#?}");
    assert_eq!(roots[0].name, "basemind scan");

    let scan: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "scan" && span.parent_span_id.as_ref() == Some(&roots[0].span_id))
        .collect();
    assert_eq!(scan.len(), 1, "one scan span under the root: {spans:#?}");

    let phases: Vec<&str> = spans
        .iter()
        .filter(|span| span.name == "scan_phase")
        .inspect(|span| assert_eq!(span.parent_span_id.as_ref(), Some(&scan[0].span_id), "{span:?}"))
        .flat_map(|span| span.attributes.iter())
        .filter(|(key, _)| key == "phase")
        .map(|(_, value)| value.as_str())
        .collect();
    for expected in ["candidates", "extract"] {
        assert!(phases.contains(&expected), "no `{expected}` phase in {phases:?}");
    }
}

#[test]
fn an_unreachable_collector_changes_neither_the_exit_code_nor_the_time_by_much() {
    let repo = repo();
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr")
    };
    let plain = run(repo.path(), &["scan"], &[]);
    let started = Instant::now();
    let exporting = run(
        repo.path(),
        &["scan"],
        &[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", format!("http://{closed}")),
            ("TRACEPARENT", traceparent()),
        ],
    );
    assert_eq!(plain.status.code(), exporting.status.code());
    assert!(exporting.status.success());
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "an unreachable collector held the command for {:?}",
        started.elapsed()
    );
    assert!(
        String::from_utf8_lossy(&exporting.stderr).contains("OTLP export"),
        "the failure is reported once at warn: {}",
        String::from_utf8_lossy(&exporting.stderr)
    );
}

#[test]
fn a_failing_command_exits_the_same_with_and_without_export() {
    let repo = repo();
    let receiver = Receiver::start();
    let plain = run(repo.path(), &["code", "outline", "no/such/file.rs"], &[]);
    let exporting = run(
        repo.path(),
        &["code", "outline", "no/such/file.rs"],
        &export_env(&receiver),
    );
    assert_eq!(plain.status.code(), exporting.status.code());
}

#[test]
fn nothing_is_exported_without_an_endpoint() {
    let repo = repo();
    let output = run(repo.path(), &["scan"], &[("TRACEPARENT", traceparent())]);
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("OTLP"));
}

#[test]
fn what_is_posted_carries_no_path_symbol_or_query() {
    let repo = repo();
    let receiver = Receiver::start();
    let env = export_env(&receiver);
    assert!(run(repo.path(), &["scan"], &env).status.success());
    run(repo.path(), &["code", "symbols", SYMBOL_MARKER], &env);
    run(repo.path(), &["code", "grep", SYMBOL_MARKER], &env);

    let requests = receiver.requests();
    assert!(!requests.is_empty());
    let root = repo.path().to_string_lossy().into_owned();
    for request in &requests {
        for secret in [PATH_MARKER, SYMBOL_MARKER, root.as_str()] {
            assert!(!contains(&request.body, secret), "`{secret}` was posted: {request:?}");
        }
    }
    let allowed = ["workspace", "view", "phase", "lane", "op", "waited_ms"];
    for span in exported_spans(&receiver) {
        for (key, _) in &span.attributes {
            assert!(allowed.contains(&key.as_str()), "attribute `{key}` of {span:?}");
        }
    }
}
