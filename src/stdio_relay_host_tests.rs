//! Host-side framing: a bad line is answered, never fatal, and the lines after it still arrive.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

use super::*;

const PING: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";

async fn frames(input: Vec<u8>) -> Vec<HostFrame> {
    let mut lines = HostLines::new(std::io::Cursor::new(input));
    let mut all = Vec::new();
    while let Some(frame) = lines.next_frame().await.expect("read") {
        all.push(frame);
    }
    all
}

fn rejected(frame: &HostFrame) -> Value {
    match frame {
        HostFrame::Rejected(reply) => serde_json::from_str(reply).expect("a JSON reply"),
        other => panic!("expected a rejection, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_utf8_line_is_a_parse_error_and_the_next_line_still_reads() {
    let mut input = format!("{PING}\n").into_bytes();
    input.extend_from_slice(b"\xff\xfe\n");
    input.extend_from_slice(format!("{PING}\n").as_bytes());
    let all = frames(input).await;
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(all[0], HostFrame::Line(PING.to_string()));
    assert_eq!(
        rejected(&all[1]),
        json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})
    );
    assert_eq!(all[2], HostFrame::Line(PING.to_string()));
}

#[tokio::test]
async fn non_json_line_is_a_parse_error() {
    let all = frames(b"not json\n".to_vec()).await;
    assert_eq!(rejected(&all[0])["error"]["code"], -32700);
}

#[tokio::test]
async fn blank_lines_are_skipped_and_an_unterminated_last_line_is_kept() {
    let all = frames(format!("\n\r\n{PING}\r\n\n{PING}").into_bytes()).await;
    assert_eq!(all, [HostFrame::Line(PING.to_string()), HostFrame::Line(PING.to_string())]);
}

#[tokio::test]
async fn oversized_line_is_invalid_request_with_the_id_from_its_prefix_and_the_session_continues() {
    let mut input = b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"x\",\"params\":\"".to_vec();
    input.resize(input.len() + MAX_HOST_LINE_BYTES, b'a');
    input.extend_from_slice(b"\"}\n");
    input.extend_from_slice(format!("{PING}\n").as_bytes());
    let all = frames(input).await;
    assert_eq!(all.len(), 2);
    let reply = rejected(&all[0]);
    assert_eq!(reply["error"]["code"], -32600);
    assert_eq!(reply["id"], 42);
    assert_eq!(all[1], HostFrame::Line(PING.to_string()));
}

#[tokio::test]
async fn oversized_line_without_a_readable_id_answers_null() {
    let mut input = vec![b'['; MAX_HOST_LINE_BYTES + 1];
    input.push(b'\n');
    let all = frames(input).await;
    assert_eq!(rejected(&all[0])["id"], Value::Null);
}

/// Through the whole relay: the bad line is answered locally and a request after it still reaches
/// the backend and is answered.
#[tokio::test]
async fn invalid_utf8_line_gets_parse_error_and_session_continues() {
    let (mut host_in, relay_in) = tokio::io::duplex(1 << 16);
    let (relay_out, host_out) = tokio::io::duplex(1 << 16);
    let (relay_backend, backend) = tokio::io::duplex(1 << 16);
    let mut backends = Some(relay_backend);
    let relay = tokio::spawn(super::super::run(relay_in, relay_out, move || {
        std::future::ready(backends.take().ok_or("no second backend"))
    }));
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(backend);
        let mut read = BufReader::new(read).lines();
        while let Ok(Some(line)) = read.next_line().await {
            let id = serde_json::from_str::<Value>(&line).expect("relayed lines are JSON")["id"].clone();
            let answer = json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string() + "\n";
            write.write_all(answer.as_bytes()).await.expect("answer");
        }
    });

    host_in.write_all(format!("{PING}\n").as_bytes()).await.unwrap();
    host_in.write_all(b"\xff\xfe\nnot json\n").await.unwrap();
    host_in
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n")
        .await
        .unwrap();

    let mut host_out = BufReader::new(host_out).lines();
    let mut replies = Vec::new();
    for _ in 0..4 {
        let line = tokio::time::timeout(std::time::Duration::from_secs(10), host_out.next_line())
            .await
            .expect("the relay answers")
            .expect("read")
            .expect("a line");
        replies.push(serde_json::from_str::<Value>(&line).expect("JSON"));
    }
    let parse_errors = replies.iter().filter(|reply| reply["error"]["code"] == -32700).count();
    assert_eq!(parse_errors, 2, "{replies:?}");
    for id in [1, 2] {
        assert!(replies.iter().any(|reply| reply["id"] == id && reply.get("result").is_some()), "{replies:?}");
    }
    drop(host_in);
    relay.await.expect("join").expect("the session ended cleanly");
}
