//! The worker registry behind [`super::resident_bytes`], driven with a stub reader so the test never
//! has to give a real process a large resident set.
//!
//! The registry is process-wide, so these tests take one lock and register unique pids: the default
//! harness would otherwise let two of them count each other's stub.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::*;

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn a_registered_worker_contributes_its_reading() {
    let _serial = serial();
    let _guard = WorkerFootprint::register(4242);
    let stub = |pid: u32| (pid == 4242).then_some(64 << 20);
    assert_eq!(resident_bytes_with(stub), Some(64 << 20));
}

#[test]
fn dropping_the_registration_stops_counting_the_worker() {
    let _serial = serial();
    let guard = WorkerFootprint::register(4242);
    assert_eq!(resident_bytes_with(|_| Some(1 << 20)), Some(1 << 20));
    drop(guard);
    assert_eq!(resident_bytes_with(|_| Some(1 << 20)), None);
}

#[test]
fn every_worker_is_summed_and_an_unreadable_one_is_skipped() {
    let _serial = serial();
    let _first = WorkerFootprint::register(1);
    let _second = WorkerFootprint::register(2);
    let stub = |pid: u32| match pid {
        1 => Some(30 << 20),
        2 => None,
        _ => unreachable!(),
    };
    assert_eq!(resident_bytes_with(stub), Some(30 << 20));
}

#[test]
fn the_reading_raises_the_footprint_by_the_workers_resident_set() {
    let _serial = serial();
    let _guard = WorkerFootprint::register(4242);
    let own = 1_u64 << 30;
    let raise = |stub: fn(u32) -> Option<u64>| own.saturating_add(resident_bytes_with(stub).unwrap_or(0));
    assert_eq!(raise(|_| Some(96 << 20)), own + (96 << 20));
    assert_eq!(raise(|_| None), own);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn the_platform_reader_reads_this_process_resident_set() {
    // No worker registry involved: the reader must answer for a pid that certainly exists.
    let bytes = super::platform_reader(std::process::id()).expect("the platform must report a resident set");
    assert!(bytes > 0, "resident set must be positive, got {bytes}");
}
