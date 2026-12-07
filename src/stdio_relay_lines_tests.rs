//! The relay's reading of the host's lines: a bad line is answered, never fatal, and the lines after it
//! still arrive.

use super::*;

/// A backend that answers every request with an empty result and records the lines it saw.
async fn echo_backend(stream: tokio::io::DuplexStream) -> Vec<String> {
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    let mut seen = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if read.read_line(&mut line).await.expect("backend read") == 0 {
            return seen;
        }
        let message: Value = serde_json::from_str(&line).expect("the backend only sees JSON");
        seen.push(line.clone());
        if let Some(id) = message.get("id").filter(|id| !id.is_null()) {
            let reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{}}}}\n");
            write.write_all(reply.as_bytes()).await.expect("backend reply");
        }
    }
}

/// Run `bad` lines through the relay, then one good request: each bad line is answered locally
/// with `code`/`id`, the good request is still forwarded and answered, and the backend never saw
/// the bad bytes.
async fn bad_lines_are_answered_then_the_session_continues(bad: Vec<Vec<u8>>, code: i64, id: Value) {
    let (client_input, proxy_input) = tokio::io::duplex(64 * 1024);
    let (proxy_output, client_output) = tokio::io::duplex(64 * 1024);
    let (proxy_backend, backend) = tokio::io::duplex(64 * 1024);
    let mut only = Some(proxy_backend);
    let proxy = tokio::spawn(run_with_deadline(
        proxy_input,
        proxy_output,
        move || std::future::ready(only.take().ok_or("no replacement")),
        Some(Duration::from_secs(30)),
    ));
    let backend = tokio::spawn(echo_backend(backend));

    let mut client_write = client_input;
    let mut client_read = BufReader::new(client_output);
    for line in &bad {
        client_write.write_all(line).await.expect("send the bad line");
    }
    client_write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\"}\n")
        .await
        .expect("send the good request");

    for _ in &bad {
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(5), client_read.read_line(&mut answer))
            .await
            .expect("the relay answers a malformed line (a regression hangs the client)")
            .expect("read the local answer");
        let answer: Value = serde_json::from_str(&answer).expect("a JSON-RPC answer");
        assert_eq!(answer["error"]["code"], code, "{answer}");
        assert_eq!(answer["id"], id, "{answer}");
    }
    let mut answer = String::new();
    tokio::time::timeout(Duration::from_secs(5), client_read.read_line(&mut answer))
        .await
        .expect("the good request is answered")
        .expect("read the good answer");
    assert_eq!(response_id(&answer), serde_json::json!(99));

    drop(client_write);
    tokio::time::timeout(Duration::from_secs(5), proxy)
        .await
        .expect("the proxy ends when the host closes")
        .expect("proxy task")
        .expect("proxy io");
    let seen = tokio::time::timeout(Duration::from_secs(5), backend)
        .await
        .expect("the backend ends when the relay closes")
        .expect("backend task");
    assert_eq!(seen.len(), 1, "the backend saw only the good request: {seen:?}");
}

#[tokio::test]
async fn invalid_utf8_line_gets_parse_error_and_session_continues() {
    bad_lines_are_answered_then_the_session_continues(vec![b"\xff\xfe\n".to_vec()], -32700, Value::Null).await;
}

#[tokio::test]
async fn non_json_line_gets_parse_error() {
    bad_lines_are_answered_then_the_session_continues(vec![b"not json\n".to_vec()], -32700, Value::Null).await;
}

#[tokio::test]
async fn oversized_line_gets_invalid_request_and_session_continues() {
    let mut line = b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\",\"params\":{\"pad\":\"".to_vec();
    line.extend(std::iter::repeat_n(b'a', MAX_CLIENT_LINE_BYTES + 1024));
    line.extend_from_slice(b"\"}}\n");
    bad_lines_are_answered_then_the_session_continues(vec![line], -32600, serde_json::json!(7)).await;
}

/// A line partly read when another `select!` branch wins must resume, not lose its prefix: the
/// request id lives there, and losing it is the "client waits forever" bug this reader fixes.
#[tokio::test]
async fn a_line_partly_read_when_another_branch_wins_is_not_lost() {
    let (mut write, read) = tokio::io::duplex(4096);
    let mut lines = ClientLines::new(read);
    let head = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"pad\":\"";
    write.write_all(head).await.expect("head");
    tokio::select! {
        line = lines.next_line() => panic!("the line is not complete yet: {line:?}"),
        () = tokio::time::sleep(Duration::from_millis(20)) => {}
    }
    // The rest is written by a task: the duplex buffer is smaller than the body, and the reader
    // below is what drains it.
    let writer = tokio::spawn(async move {
        write.write_all(&vec![b'a'; 8192]).await.expect("body");
        write.write_all(b"\"}\n").await.expect("tail");
    });
    let line = lines.next_line().await.expect("read").expect("a line");
    let ClientLine::Text(text) = line else {
        panic!("the resumed line is the whole JSON line, not a parse error");
    };
    assert!(text.starts_with("{\"jsonrpc\":\"2.0\",\"id\":1"));
    assert!(text.ends_with("\"}"));
    writer.await.expect("writer task");
}

/// The id of an over-cap line is the request's top-level `id`, not one nested in an argument, and
/// a response (no `method`) is not given an id it did not ask to be answered under.
#[test]
fn an_over_cap_line_reports_its_top_level_request_id() {
    let cases: &[(&str, Value)] = &[
        (
            r#"{"jsonrpc":"2.0","id":5,"method":"ping","pad":"#,
            serde_json::json!(5),
        ),
        (r#"{"method":"ping","id":"a\u0041b","pad":"#, serde_json::json!("aAb")),
        (
            r#"{"method":"tools/call","params":{"arguments":{"id":1}},"id":9,"pad":"#,
            serde_json::json!(9),
        ),
        (
            r#"{"method":"memory_save","params":{"a":"}","b":"[\"x\"]"},"id":5,"pad":"#,
            serde_json::json!(5),
        ),
        (r#"{"jsonrpc":"2.0","id":3,"result":{},"pad":"#, Value::Null),
        (r#"{"jsonrpc":"2.0","params":{"id":1},"pad":"#, Value::Null),
    ];
    for (prefix, expected) in cases {
        assert_eq!(&super::super::id_from_prefix(prefix.as_bytes()), expected, "{prefix}");
    }
}
