use std::time::Duration;

use basemind_engine::config::OnnxProvider;
use basemind_engine::scan_retrieval::{Embedder, EmbedderSpec, RetrievalError};
use tower::{ServiceBuilder, service_fn};

use super::*;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .expect("runtime")
}

fn spec() -> EmbedderSpec<'static> {
    EmbedderSpec {
        preset: "fast",
        max_threads: 0,
        batch_size: 8,
        batch_tokens: 4096,
        memory_ceiling_bytes: None,
        provider: OnnxProvider::default(),
    }
}

/// A service answering a dimension of 3 and, for a batch, a vector `[len, 0, 0]` per text.
async fn answer(request: EmbedRequest) -> Result<EmbedResponse, BoxError> {
    Ok(match request {
        EmbedRequest::Dimension { .. } => EmbedResponse::Dimension(3),
        EmbedRequest::Batch { texts, .. } => {
            EmbedResponse::Batch(texts.iter().map(|text| vec![text.len() as f32, 0.0, 0.0]).collect())
        }
    })
}

#[test]
fn a_service_answers_the_dimension_and_the_vectors_of_a_batch() {
    let runtime = runtime();
    let embedder = ServiceEmbedder::new(service_fn(answer), runtime.handle().clone()).expect("embedder");
    assert_eq!(embedder.dim(&spec()).expect("dimension"), 3);
    assert_eq!(
        embedder.embed_batch(&spec(), &["ab", "cde"]).expect("vectors"),
        vec![vec![2.0, 0.0, 0.0], vec![3.0, 0.0, 0.0]]
    );
}

#[test]
fn a_timeout_layer_turns_a_slow_service_into_a_retryable_error() {
    let runtime = runtime();
    let slow = service_fn(|request| async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        answer(request).await
    });
    let service = ServiceBuilder::new().timeout(Duration::from_millis(50)).service(slow);
    let embedder = ServiceEmbedder::new(service, runtime.handle().clone()).expect("embedder");
    let started = std::time::Instant::now();
    let error = embedder
        .embed_batch(&spec(), &["text"])
        .expect_err("the call times out");
    assert!(matches!(error, RetrievalError::Embed(_)), "{error}");
    assert!(error.retryable(), "{error}");
    assert!(error.to_string().contains("timed out"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the call waited for the slow service"
    );
}

#[test]
fn a_service_failure_is_an_embed_error_naming_the_cause() {
    let runtime = runtime();
    let failing = service_fn(|_: EmbedRequest| async { Err::<EmbedResponse, BoxError>("model gone".into()) });
    let embedder = ServiceEmbedder::new(failing, runtime.handle().clone()).expect("embedder");
    let error = embedder.dim(&spec()).expect_err("the service fails");
    assert!(matches!(error, RetrievalError::Embed(_)), "{error}");
    assert!(error.to_string().contains("model gone"), "{error}");
}

#[test]
fn a_batch_answered_with_the_wrong_number_of_vectors_is_refused() {
    let runtime = runtime();
    let short = service_fn(|_: EmbedRequest| async { Ok::<_, BoxError>(EmbedResponse::Batch(vec![vec![1.0]])) });
    let embedder = ServiceEmbedder::new(short, runtime.handle().clone()).expect("embedder");
    let error = embedder
        .embed_batch(&spec(), &["a", "b"])
        .expect_err("one vector for two texts");
    assert!(error.to_string().contains("1 vectors for 2 texts"), "{error}");
}

#[test]
fn a_response_of_the_wrong_kind_is_refused() {
    let runtime = runtime();
    let wrong = service_fn(|_: EmbedRequest| async { Ok::<_, BoxError>(EmbedResponse::Dimension(3)) });
    let embedder = ServiceEmbedder::new(wrong, runtime.handle().clone()).expect("embedder");
    assert!(embedder.embed_batch(&spec(), &["a"]).is_err());
}

#[test]
fn a_current_thread_runtime_is_refused() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let error = ServiceEmbedder::new(service_fn(answer), runtime.handle().clone())
        .err()
        .expect("a current-thread runtime is refused");
    assert!(error.to_string().contains("multi-thread"), "{error}");
}

#[test]
fn a_call_from_inside_a_runtime_is_refused_instead_of_panicking() {
    let runtime = runtime();
    let embedder = ServiceEmbedder::new(service_fn(answer), runtime.handle().clone()).expect("embedder");
    let error = runtime
        .block_on(async { embedder.dim(&spec()) })
        .expect_err("the call would block a runtime thread");
    assert!(matches!(error, RetrievalError::Runtime(_)), "{error}");
    assert!(!error.retryable(), "{error}");
    assert!(error.to_string().contains("outside any async runtime"), "{error}");
}
