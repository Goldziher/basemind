use std::time::{Duration, Instant};

use super::*;
use crate::scanner::ScanCancel;

#[test]
fn a_default_control_never_stops_the_call() {
    let control = CallControl::default();
    assert!(!control.is_stopped());
    assert!(control.check().is_ok());
}

#[test]
fn a_tripped_token_stops_the_call_with_cancelled() {
    let token = CancelToken::new();
    let control = CallControl::new().with_cancel(token.clone());
    assert!(control.check().is_ok());
    token.cancel();
    assert!(matches!(control.check(), Err(EngineError::Cancelled)));
}

#[test]
fn a_passed_deadline_stops_the_call_and_a_future_one_does_not() {
    let past = CallControl::new().with_deadline(Instant::now());
    assert!(matches!(past.check(), Err(EngineError::Cancelled)));
    let future = CallControl::new().with_timeout(Duration::from_secs(3600));
    assert!(future.check().is_ok());
}

#[test]
fn a_timeout_too_large_to_represent_sets_no_deadline() {
    assert!(CallControl::new().with_timeout(Duration::MAX).check().is_ok());
}

#[test]
fn a_child_token_follows_its_parent_but_not_the_other_way() {
    let parent = CancelToken::new();
    let child = parent.child();
    child.cancel();
    assert!(child.is_cancelled() && !parent.is_cancelled());
    let other = parent.child();
    parent.cancel();
    assert!(other.is_cancelled());
}

#[test]
fn a_scan_token_joins_the_call_token() {
    let scan = ScanCancel::new();
    let control = CallControl::new().with_cancel(scan.clone());
    scan.cancel();
    assert!(control.is_stopped());
    assert!(control.cancel_token().as_scan_cancel().is_cancelled());
}
