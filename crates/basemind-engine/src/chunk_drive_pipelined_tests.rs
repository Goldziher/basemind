//! [`drive_chunks_pipelined`] against the serial drive: same chunks, same absorb order, absorb
//! overlapped with the next chunk's process, panics propagated, at most two chunks' results live.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use super::*;

const LATCH_WAIT: Duration = Duration::from_secs(20);

/// A one-shot flag a thread can wait on with a deadline, so a regression fails instead of hanging.
#[derive(Default)]
struct Latch {
    set: Mutex<bool>,
    cond: Condvar,
}

impl Latch {
    fn open(&self) {
        *self.set.lock().unwrap() = true;
        self.cond.notify_all();
    }

    fn wait(&self) -> bool {
        let guard = self.set.lock().unwrap();
        let (guard, _) = self.cond.wait_timeout_while(guard, LATCH_WAIT, |set| !*set).unwrap();
        *guard
    }
}

/// What a drive saw: the length of every chunk processed and every absorbed item, in absorb order.
#[derive(Debug, PartialEq, Eq)]
struct Trace {
    chunks: Vec<usize>,
    absorbed: Vec<u32>,
}

fn serial_trace(items: &[u32], mut next_cut: impl FnMut() -> Option<ChunkCut>, weigh: impl Fn(&u32) -> u64) -> Trace {
    let mut chunks = Vec::new();
    let mut absorbed = Vec::new();
    drive_chunks_governed(
        &mut absorbed,
        items,
        &mut next_cut,
        |_, item| weigh(item),
        |_, chunk| {
            chunks.push(chunk.len());
            chunk.to_vec()
        },
        |absorbed: &mut Vec<u32>, produced| absorbed.extend(produced),
    );
    Trace { chunks, absorbed }
}

fn pipelined_trace(
    items: &[u32],
    mut next_cut: impl FnMut() -> Option<ChunkCut>,
    weigh: impl Fn(&u32) -> u64,
) -> Trace {
    let mut chunks = Vec::new();
    let absorbed = drive_chunks_pipelined(
        items,
        &mut next_cut,
        weigh,
        |chunk| {
            chunks.push(chunk.len());
            chunk.to_vec()
        },
        Vec::new,
        |absorbed: &mut Vec<u32>, produced| absorbed.extend(produced),
        |absorbed| absorbed,
    );
    Trace { chunks, absorbed }
}

#[test]
fn the_pipelined_drive_matches_the_serial_drive_for_every_chunk_shape() {
    let shapes: [(usize, usize, u64); 7] = [
        (0, 4, u64::MAX),
        (1, 4, u64::MAX),
        (7, 3, u64::MAX),
        (64, 8, 20),
        (100, 1000, 7),
        (37, 5, 64),
        (50, 0, 0),
    ];
    for (count, max_items, max_weight) in shapes {
        let items: Vec<u32> = (0..u32::try_from(count).unwrap()).collect();
        let cut = || Some(ChunkCut::new(max_items, max_weight));
        let weigh = |item: &u32| u64::from(*item % 5);
        assert_eq!(
            pipelined_trace(&items, cut, weigh),
            serial_trace(&items, cut, weigh),
            "{count} items, cut {max_items}/{max_weight}"
        );
    }
}

#[test]
fn an_item_heavier_than_the_budget_is_a_chunk_of_one_in_both_drives() {
    let items: Vec<u32> = vec![0, 1, 2, 3, 4];
    let cut = || Some(ChunkCut::new(1024, 10));
    let weigh = |item: &u32| if *item == 2 { u64::MAX } else { 1 };
    let pipelined = pipelined_trace(&items, cut, weigh);
    assert_eq!(pipelined.chunks, vec![3, 2]);
    assert_eq!(pipelined, serial_trace(&items, cut, weigh));
}

#[test]
fn a_cut_withdrawn_midway_absorbs_the_chunks_already_processed_and_stops() {
    let items: Vec<u32> = (0..100).collect();
    let withdrawing = || {
        let mut asked = 0usize;
        move || {
            asked += 1;
            (asked <= 3).then(|| ChunkCut::new(5, u64::MAX))
        }
    };
    let pipelined = pipelined_trace(&items, withdrawing(), |_| 0);
    assert_eq!(pipelined.chunks, vec![5, 5, 5]);
    assert_eq!(pipelined.absorbed, (0..15).collect::<Vec<u32>>());
    assert_eq!(pipelined, serial_trace(&items, withdrawing(), |_| 0));
}

#[test]
fn a_re_decided_cut_narrows_the_very_next_chunk() {
    let items: Vec<u32> = (0..15).collect();
    let narrowing = || {
        let mut budget = 8usize;
        move || {
            let cut = ChunkCut::new(budget, u64::MAX);
            budget = (budget / 2).max(1);
            Some(cut)
        }
    };
    let pipelined = pipelined_trace(&items, narrowing(), |_| 0);
    assert_eq!(pipelined.chunks, vec![8, 4, 2, 1]);
    assert_eq!(pipelined, serial_trace(&items, narrowing(), |_| 0));
}

#[test]
fn absorbing_one_chunk_overlaps_processing_the_next() {
    let absorbing = Latch::default();
    let processing_next = Latch::default();
    let items: Vec<u32> = (0..2).collect();
    let mut processed = 0usize;
    let overlapped = drive_chunks_pipelined(
        &items,
        || Some(ChunkCut::new(1, u64::MAX)),
        |_| 0,
        |chunk| {
            processed += 1;
            if processed == 2 {
                processing_next.open();
                assert!(
                    absorbing.wait(),
                    "chunk 0 was never absorbed while chunk 1 was processed"
                );
            }
            chunk.to_vec()
        },
        || true,
        |overlapped: &mut bool, produced: Vec<u32>| {
            if produced == [0] {
                absorbing.open();
                *overlapped &= processing_next.wait();
            }
        },
        |overlapped| overlapped,
    );
    assert!(
        overlapped,
        "chunk 0's absorb must still be running while chunk 1 is processed"
    );
}

#[test]
fn a_panic_in_absorb_reaches_the_caller() {
    let items: Vec<u32> = (0..64).collect();
    let outcome = std::panic::catch_unwind(|| {
        drive_chunks_pipelined(
            &items,
            || Some(ChunkCut::new(4, u64::MAX)),
            |_| 0,
            |chunk| chunk.to_vec(),
            || 0usize,
            |seen: &mut usize, _| {
                *seen += 1;
                assert!(*seen < 3, "absorb exploded");
            },
            |seen| seen,
        )
    });
    let payload = outcome.expect_err("the absorb panic must not be swallowed");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(message.contains("absorb exploded"), "unexpected payload: {message}");
}

/// Counts live instances of itself so a test can observe the driver's real peak.
struct LiveProbe;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

impl LiveProbe {
    fn new() -> Self {
        let live = LIVE.fetch_add(1, Ordering::SeqCst) + 1;
        PEAK.fetch_max(live, Ordering::SeqCst);
        Self
    }
}

impl Drop for LiveProbe {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

#[test]
fn at_most_two_chunks_of_results_are_live() {
    LIVE.store(0, Ordering::SeqCst);
    PEAK.store(0, Ordering::SeqCst);
    let items: Vec<u32> = (0..512).collect();

    drive_chunks_pipelined(
        &items,
        || Some(ChunkCut::new(16, u64::MAX)),
        |_| 1,
        |chunk| chunk.iter().map(|_| LiveProbe::new()).collect::<Vec<_>>(),
        || (),
        |(), produced: Vec<LiveProbe>| {
            std::thread::sleep(Duration::from_micros(200));
            drop(produced);
        },
        |()| (),
    );

    assert_eq!(LIVE.load(Ordering::SeqCst), 0, "every chunk's results must be dropped");
    let peak = PEAK.load(Ordering::SeqCst);
    assert!(peak <= 32, "peak live results {peak} exceeds two chunks of 16");
}

#[test]
fn the_weight_bound_does_not_cut_below_the_minimum_items() {
    let items: Vec<u32> = vec![0; 20];
    let cut = ChunkCut::new(8, 1).with_min_items(5);
    let lengths = pipelined_trace(&items, || Some(cut), |_| 1).chunks;
    assert_eq!(lengths, vec![5, 5, 5, 5]);

    let capped = ChunkCut::new(3, 1).with_min_items(50);
    assert_eq!(pipelined_trace(&items, || Some(capped), |_| 1).chunks[0], 3);
}
