//! Shared by the `otel_*` tests: a throwaway repository, the binary under test, an in-process
//! OTLP/HTTP receiver on loopback, and a reader for the protobuf the HTTP exporter posts.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use tempfile::TempDir;

/// The `TRACEPARENT` the tests start the binary under.
pub const TRACE_ID: &str = "0af7651916cd43dd8448eb211c80319c";
pub const PARENT_SPAN_ID: &str = "b7ad6b7169203331";

pub fn traceparent() -> String {
    format!("00-{TRACE_ID}-{PARENT_SPAN_ID}-01")
}

/// Strings that must never appear in anything exported: a file name, a symbol and a query.
pub const PATH_MARKER: &str = "private_path_marker";
pub const SYMBOL_MARKER: &str = "secret_symbol_name";

fn git(repo: &Path, args: &[&str]) {
    let status = basemind::testing::git_command()
        .args(args)
        .current_dir(repo)
        .status()
        .expect("git in PATH");
    assert!(status.success(), "git {args:?} failed");
}

/// A git repository with one Rust file whose path and symbol are the markers.
pub fn repo() -> TempDir {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    std::fs::create_dir_all(root.join("src")).expect("src dir");
    std::fs::write(
        root.join("src").join(format!("{PATH_MARKER}.rs")),
        format!("pub fn {SYMBOL_MARKER}() {{}}\n"),
    )
    .expect("write the fixture");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    dir
}

/// `basemind --root <root> <args>` with the OTLP and trace-context variables of `env`, and no others.
pub fn run(root: &Path, args: &[&str], env: &[(&str, String)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_basemind"));
    command.arg("--root").arg(root).args(args).env_remove("RUST_LOG");
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("OTEL_") || name == "TRACEPARENT") {
        command.env_remove(name);
    }
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().expect("run basemind")
}

/// One request the receiver took.
#[derive(Clone, Debug)]
pub struct Captured {
    pub request_line: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Captured {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// An OTLP/HTTP collector on loopback that answers every request `200` and keeps it.
pub struct Receiver {
    pub addr: SocketAddr,
    requests: Arc<Mutex<Vec<Captured>>>,
}

impl Receiver {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let kept = Arc::clone(&kept);
                std::thread::spawn(move || serve(stream, &kept));
            }
        });
        Self { addr, requests }
    }

    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<Captured> {
        self.requests.lock().expect("requests").clone()
    }

    pub fn trace_requests(&self) -> Vec<Captured> {
        self.requests()
            .into_iter()
            .filter(|request| request.request_line.contains("/v1/traces"))
            .collect()
    }
}

fn serve(mut stream: std::net::TcpStream, kept: &Mutex<Vec<Captured>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let Ok(read) = stream.read(&mut chunk) else { return };
        if read == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end..].to_vec();
    while body.len() < length {
        let Ok(read) = stream.read(&mut chunk) else { return };
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    kept.lock().expect("requests").push(Captured {
        request_line,
        headers,
        body,
    });
    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
}

/// A decoded protobuf field.
enum Field {
    Varint(u64),
    Fixed64,
    Len(Vec<u8>),
}

fn varint(buffer: &[u8], at: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = buffer[*at];
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

fn fields(buffer: &[u8]) -> Vec<(u32, Field)> {
    let mut at = 0;
    let mut out = Vec::new();
    while at < buffer.len() {
        let key = varint(buffer, &mut at);
        let number = u32::try_from(key >> 3).expect("field number");
        match key & 7 {
            0 => out.push((number, Field::Varint(varint(buffer, &mut at)))),
            1 => {
                at += 8;
                out.push((number, Field::Fixed64));
            }
            2 => {
                let length = usize::try_from(varint(buffer, &mut at)).expect("length");
                out.push((number, Field::Len(buffer[at..at + length].to_vec())));
                at += length;
            }
            other => panic!("wire type {other} in an OTLP request"),
        }
    }
    out
}

fn messages(buffer: &[u8], number: u32) -> Vec<Vec<u8>> {
    fields(buffer)
        .into_iter()
        .filter_map(|(at, field)| match field {
            Field::Len(bytes) if at == number => Some(bytes),
            _ => None,
        })
        .collect()
}

/// A span read back out of an `ExportTraceServiceRequest`.
#[derive(Clone, Debug)]
pub struct SpanView {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub attributes: Vec<(String, String)>,
}

/// Every span of a protobuf `ExportTraceServiceRequest`.
pub fn spans_of(request: &[u8]) -> Vec<SpanView> {
    let mut spans = Vec::new();
    for resource_spans in messages(request, 1) {
        for scope_spans in messages(&resource_spans, 2) {
            for span in messages(&scope_spans, 2) {
                spans.push(span_view(&span));
            }
        }
    }
    spans
}

fn span_view(span: &[u8]) -> SpanView {
    let text = |number| {
        messages(span, number)
            .into_iter()
            .next()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let hex_of = |number| {
        messages(span, number)
            .into_iter()
            .next()
            .map(|bytes| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
    };
    let attributes = messages(span, 9)
        .iter()
        .map(|pair| {
            let key = messages(pair, 1).into_iter().next().unwrap_or_default();
            let value = messages(pair, 2)
                .into_iter()
                .next()
                .and_then(|any| messages(&any, 1).into_iter().next())
                .unwrap_or_default();
            (
                String::from_utf8_lossy(&key).into_owned(),
                String::from_utf8_lossy(&value).into_owned(),
            )
        })
        .collect();
    SpanView {
        trace_id: hex_of(1).unwrap_or_default(),
        span_id: hex_of(2).unwrap_or_default(),
        parent_span_id: hex_of(4),
        name: text(5),
        attributes,
    }
}

/// Every span a receiver took, over all its trace requests.
pub fn exported_spans(receiver: &Receiver) -> Vec<SpanView> {
    receiver
        .trace_requests()
        .iter()
        .flat_map(|request| spans_of(&request.body))
        .collect()
}

pub fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle.as_bytes())
}
