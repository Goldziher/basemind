//! OTLP over HTTP/protobuf: one `POST` per export, on a connection opened for it, through the hyper
//! client that the daemon's HTTP front-end already builds. Plain `http://` only: this build has no
//! TLS, which ADR-0032 keeps out of the core dependency graph.

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_TYPE, HOST, HeaderName, HeaderValue};
use http::{Method, Request};
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::runtime::Runtime;

use super::config::HttpTarget;

const PROTOBUF: &str = "application/x-protobuf";

/// The runtime exports run on: single-threaded, built on the exporter's own thread.
pub(super) fn runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
}

/// Post `body` to `target`, giving up after the target's timeout. The error says what failed.
pub(super) fn post(runtime: &Runtime, target: &HttpTarget, body: Vec<u8>) -> Result<(), String> {
    runtime.block_on(async {
        match tokio::time::timeout(target.timeout, send(target, body)).await {
            Ok(result) => result,
            Err(_) => Err(format!("no answer within {:?}", target.timeout)),
        }
    })
}

async fn send(target: &HttpTarget, body: Vec<u8>) -> Result<(), String> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(target.path.as_str())
        .header(HOST, target.authority.as_str())
        .header(CONTENT_TYPE, PROTOBUF)
        .header(CONNECTION, "close");
    for (name, value) in &target.headers {
        let name = HeaderName::try_from(name.as_str()).map_err(|error| format!("header name {name:?}: {error}"))?;
        let value = HeaderValue::try_from(value.as_str()).map_err(|error| format!("header {name} value: {error}"))?;
        builder = builder.header(name, value);
    }
    let request = builder
        .body(Full::new(Bytes::from(body)))
        .map_err(|error| format!("build the request: {error}"))?;
    let stream = TcpStream::connect(target.connect.as_str())
        .await
        .map_err(|error| format!("connect to {}: {error}", target.connect))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
        .await
        .map_err(|error| format!("handshake: {error}"))?;
    let driver = tokio::spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(|error| format!("send: {error}"));
    driver.abort();
    let status = response?.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("the collector answered {status}"))
    }
}
