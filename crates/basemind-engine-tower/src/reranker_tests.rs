use std::time::Duration;

use tower::{ServiceBuilder, service_fn};

use super::*;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .expect("runtime")
}

/// A service that ranks the documents by length, longest first.
async fn by_length(request: RerankRequest) -> Result<RerankResponse, BoxError> {
    let mut ranked: Vec<(usize, f32)> = request
        .docs
        .iter()
        .enumerate()
        .map(|(index, doc)| (index, doc.len() as f32))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.truncate(request.top);
    Ok(RerankResponse(ranked))
}

#[test]
fn a_service_ranks_the_documents_best_first() {
    let runtime = runtime();
    let reranker = ServiceReranker::new(service_fn(by_length), runtime.handle().clone()).expect("reranker");
    let ranked = reranker
        .rerank("q", &["a", "ccc", "bb"], 2, &RerankControl::none())
        .expect("ranked");
    assert_eq!(ranked, vec![(1, 3.0), (2, 2.0)]);
}

#[test]
fn a_timeout_layer_turns_a_slow_service_into_a_retryable_error() {
    let runtime = runtime();
    let slow = service_fn(|request| async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        by_length(request).await
    });
    let service = ServiceBuilder::new().timeout(Duration::from_millis(50)).service(slow);
    let reranker = ServiceReranker::new(service, runtime.handle().clone()).expect("reranker");
    let started = std::time::Instant::now();
    let error = reranker
        .rerank("q", &["a"], 1, &RerankControl::none())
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
fn a_document_outside_the_request_is_refused() {
    let runtime = runtime();
    let wild = service_fn(|_: RerankRequest| async { Ok::<_, BoxError>(RerankResponse(vec![(5, 1.0)])) });
    let reranker = ServiceReranker::new(wild, runtime.handle().clone()).expect("reranker");
    let error = reranker
        .rerank("q", &["a", "b"], 2, &RerankControl::none())
        .expect_err("index 5 of 2 documents");
    assert!(error.to_string().contains("document 5 of 2"), "{error}");
}

#[test]
fn more_documents_than_the_top_are_refused() {
    let runtime = runtime();
    let greedy = service_fn(|_: RerankRequest| async { Ok::<_, BoxError>(RerankResponse(vec![(0, 2.0), (1, 1.0)])) });
    let reranker = ServiceReranker::new(greedy, runtime.handle().clone()).expect("reranker");
    let error = reranker
        .rerank("q", &["a", "b"], 1, &RerankControl::none())
        .expect_err("two answers for a top of one");
    assert!(error.to_string().contains("2 documents for a top of 1"), "{error}");
}

#[test]
fn a_current_thread_runtime_is_refused() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let error = ServiceReranker::new(service_fn(by_length), runtime.handle().clone())
        .expect_err("a current-thread runtime is refused");
    assert!(error.to_string().contains("multi-thread"), "{error}");
}

#[test]
fn a_cancelled_call_reaches_no_service() {
    let runtime = runtime();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let service = service_fn(move |request| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        by_length(request)
    });
    let reranker = ServiceReranker::new(service, runtime.handle().clone()).expect("reranker");
    let cancelled = || true;
    let error = reranker
        .rerank("q", &["a"], 1, &RerankControl::new(&cancelled))
        .expect_err("the call is cancelled");
    assert!(matches!(error, RetrievalError::Cancelled), "{error}");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}
