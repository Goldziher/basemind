use std::convert::Infallible;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

use basemind_engine::api::types::index::IndexStatusParams;
use tower::{ServiceBuilder, ServiceExt, service_fn};

use super::*;
use crate::classify::BoxError;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .expect("runtime")
}

fn call() -> EngineCall {
    EngineCall::new(
        WorkspaceId::from_root(Path::new("/nowhere")),
        Request::IndexStatus(IndexStatusParams {}),
    )
}

/// Wait for `flag`, up to ten seconds.
async fn until(flag: &AtomicBool) -> bool {
    for _ in 0..1000 {
        if flag.load(Ordering::Acquire) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[test]
fn a_workspace_the_lookup_does_not_know_is_unavailable() {
    let runtime = runtime();
    let service = EngineService::new(|_| None);
    let error = runtime
        .block_on(service.oneshot(call()))
        .expect_err("no such workspace");
    assert!(matches!(error, EngineServiceError::UnknownWorkspace(_)), "{error}");
    assert_eq!(error.kind(), ErrorKind::Unavailable);
}

#[test]
fn the_kind_of_an_operation_failure_is_the_engines() {
    let cancelled = EngineServiceError::Engine(EngineError::Cancelled);
    assert_eq!(cancelled.kind(), ErrorKind::Cancelled);
    assert_eq!(EngineServiceError::Aborted("panic".into()).kind(), ErrorKind::Internal);
}

#[test]
fn dropping_the_future_trips_the_check_the_operation_polls() {
    let runtime = runtime();
    let stopped = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&stopped);
    let observed = runtime.block_on(async move {
        let slow = run_cancellable(None, move |cancelled| {
            while !cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            seen.store(true, Ordering::Release);
            Ok(())
        });
        let outcome = tokio::time::timeout(Duration::from_millis(50), slow).await;
        assert!(outcome.is_err(), "the operation outlived its timeout");
        until(&stopped).await
    });
    assert!(observed, "the operation never saw its cancellation");
}

#[test]
fn a_finished_call_does_not_trip_the_check() {
    let runtime = runtime();
    let answer = runtime.block_on(run_cancellable(None, |cancelled| Ok(cancelled())));
    assert!(!answer.expect("the work ran"));
}

#[test]
fn a_passed_deadline_trips_the_check() {
    let runtime = runtime();
    let past = Instant::now();
    let answer = runtime.block_on(run_cancellable(Some(past), |cancelled| Ok(cancelled())));
    assert!(answer.expect("the work ran"));
}

#[test]
fn a_panicking_operation_is_aborted_not_propagated() {
    let runtime = runtime();
    let error = runtime
        .block_on(run_cancellable::<(), _>(None, |_| panic!("boom")))
        .expect_err("the work panicked");
    assert!(matches!(error, EngineServiceError::Aborted(_)), "{error}");
}

#[test]
fn the_deadline_layer_sets_a_deadline_ahead_of_now() {
    let runtime = runtime();
    let inner = service_fn(|call: EngineCall| async move { Ok::<_, Infallible>(call.deadline) });
    let service = ServiceBuilder::new()
        .layer(DeadlineLayer::new(Duration::from_secs(5)))
        .service(inner);
    let before = Instant::now();
    let deadline = runtime
        .block_on(service.oneshot(call()))
        .expect("infallible")
        .expect("a deadline was set");
    assert!(deadline >= before + Duration::from_secs(5));
    assert!(deadline <= Instant::now() + Duration::from_secs(5));
}

#[test]
fn the_deadline_layer_keeps_a_sooner_deadline_the_call_has() {
    let runtime = runtime();
    let inner = service_fn(|call: EngineCall| async move { Ok::<_, Infallible>(call.deadline) });
    let service = DeadlineLayer::new(Duration::from_secs(60)).layer(inner);
    let sooner = Instant::now() + Duration::from_secs(1);
    let deadline = runtime
        .block_on(service.oneshot(call().with_deadline(sooner)))
        .expect("infallible");
    assert_eq!(deadline, Some(sooner));
}

#[test]
fn a_timeout_layer_over_a_slow_call_returns_an_error_and_stops_the_operation() {
    let runtime = runtime();
    let stopped = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicUsize::new(0));
    let (seen, ran) = (Arc::clone(&stopped), Arc::clone(&started));
    let slow = service_fn(move |_: EngineCall| {
        let (seen, ran) = (Arc::clone(&seen), Arc::clone(&ran));
        run_cancellable(None, move |cancelled| {
            ran.fetch_add(1, Ordering::AcqRel);
            while !cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            seen.store(true, Ordering::Release);
            Ok(())
        })
    });
    let service = ServiceBuilder::new()
        .timeout(Duration::from_millis(50))
        .service(slow.map_err(|error| -> BoxError { Box::new(error) }));
    let (error, observed) = runtime.block_on(async {
        let error = service.oneshot(call()).await.expect_err("the call times out");
        (error, until(&stopped).await)
    });
    assert!(error.is::<tower::timeout::error::Elapsed>(), "{error}");
    assert_eq!(started.load(Ordering::Acquire), 1);
    assert!(observed, "the operation never stopped");
}
