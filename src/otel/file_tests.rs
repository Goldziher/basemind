use super::*;
use crate::otel::wire::Val;

fn request(text: &str) -> Node {
    Node::new().with(1, "text", Val::Str(text.to_string()))
}

fn lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("read the file")
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn each_request_is_one_json_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("out.jsonl");
    let (mut sink, problem) = FileSink::open(&FileTarget {
        path: path.clone(),
        max_bytes: 1 << 20,
    });
    assert!(problem.is_none());
    assert!(sink.write(&request("a"), 1).is_none());
    assert!(sink.write(&request("b"), 1).is_none());
    assert_eq!(lines(&path), [r#"{"text":"a"}"#, r#"{"text":"b"}"#]);
    assert_eq!(sink.dropped(), 0);
}

#[test]
fn a_request_past_the_cap_is_dropped_and_counted_and_the_closing_record_still_lands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("out.jsonl");
    let (mut sink, _) = FileSink::open(&FileTarget {
        path: path.clone(),
        max_bytes: RESERVED_BYTES + 20,
    });
    assert!(sink.write(&request("fits"), 3).is_none());
    assert!(
        sink.write(&request("does not fit in the room that is left"), 4)
            .is_none()
    );
    assert_eq!(sink.dropped(), 4);
    assert!(sink.finish(&request("closing")).is_none());
    assert_eq!(lines(&path), [r#"{"text":"fits"}"#, r#"{"text":"closing"}"#]);
}

#[test]
fn an_existing_file_counts_toward_the_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("out.jsonl");
    std::fs::write(&path, "x".repeat(100)).expect("seed");
    let (mut sink, _) = FileSink::open(&FileTarget {
        path,
        max_bytes: RESERVED_BYTES + 100,
    });
    assert!(sink.write(&request("a"), 1).is_none());
    assert_eq!(sink.dropped(), 1);
}

#[test]
fn a_file_that_cannot_be_opened_is_reported_and_drops_everything() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut sink, problem) = FileSink::open(&FileTarget {
        path: dir.path().join("missing").join("out.jsonl"),
        max_bytes: 1 << 20,
    });
    assert!(problem.is_some());
    assert!(sink.write(&request("a"), 2).is_none());
    assert_eq!(sink.dropped(), 2);
}
