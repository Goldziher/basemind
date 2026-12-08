//! Arbitrary service error strings through the embedder adapter: every failure must become a
//! retryable embedding error that carries the message, and a mismatched answer an error, never a
//! panic.

#![no_main]

use std::sync::OnceLock;

use basemind_engine::config::OnnxProvider;
use basemind_engine::scan_retrieval::{Embedder, EmbedderSpec, RetrievalError};
use basemind_engine_tower::{BoxError, EmbedRequest, EmbedResponse, ServiceEmbedder};
use libfuzzer_sys::fuzz_target;
use tokio::runtime::{Builder, Runtime};
use tower::service_fn;

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .expect("a runtime")
    })
}

fn spec() -> EmbedderSpec<'static> {
    EmbedderSpec {
        preset: "fast",
        max_threads: 0,
        batch_size: 8,
        batch_tokens: 4096,
        provider: OnnxProvider::default(),
    }
}

fuzz_target!(|data: &[u8]| {
    let message = String::from_utf8_lossy(data).into_owned();

    let failing = {
        let message = message.clone();
        service_fn(move |_request: EmbedRequest| {
            let message = message.clone();
            async move { Err::<EmbedResponse, BoxError>(message.into()) }
        })
    };
    let embedder = ServiceEmbedder::new(failing, runtime().handle().clone()).expect("a multi-thread runtime");
    let error = embedder.dim(&spec()).expect_err("the service fails");
    assert!(matches!(error, RetrievalError::Embed(_)), "{error}");
    assert!(error.retryable());
    assert!(error.to_string().contains(&message), "the message is kept");

    let mismatched = service_fn(|request: EmbedRequest| async move {
        Ok::<EmbedResponse, BoxError>(match request {
            EmbedRequest::Dimension { .. } => EmbedResponse::Batch(Vec::new()),
            EmbedRequest::Batch { .. } => EmbedResponse::Dimension(1),
        })
    });
    let embedder = ServiceEmbedder::new(mismatched, runtime().handle().clone()).expect("a multi-thread runtime");
    assert!(embedder.dim(&spec()).is_err());
    assert!(embedder.embed_batch(&spec(), &[message.as_str()]).is_err());
});
