//! [`drive_chunks_staged`]: every chunk is staged on its own thread in chunk order, harvested on
//! the calling thread in chunk order, staging overlaps the next chunk's processing, panics
//! propagate and at most two chunks' results are live.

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

/// What a drive saw: every staged item and every harvested item, each in the order it arrived.
#[derive(Debug, PartialEq, Eq)]
struct Trace {
    chunks: Vec<usize>,
    staged: Vec<u32>,
    harvested: Vec<u32>,
}

fn staged_trace(items: &[u32], next_cut: impl FnMut() -> Option<ChunkCut>, weigh: impl Fn(&u32) -> u64) -> Trace {
    let mut chunks = Vec::new();
    let mut harvested = Vec::new();
    let staged = drive_chunks_staged(
        items,
        next_cut,
        weigh,
        |chunk| {
            chunks.push(chunk.len());
            chunk.to_vec()
        },
        Vec::new,
        |staged: &mut Vec<u32>, produced: &[u32]| staged.extend_from_slice(produced),
        |produced| harvested.extend(produced),
        |staged| staged,
    );
    Trace {
        chunks,
        staged,
        harvested,
    }
}

fn serial_trace(items: &[u32], next_cut: impl FnMut() -> Option<ChunkCut>, weigh: impl Fn(&u32) -> u64) -> Trace {
    let mut chunks = Vec::new();
    let mut produced_all = Vec::new();
    drive_chunks_governed(
        &mut produced_all,
        items,
        next_cut,
        |_, item| weigh(item),
        |_, chunk| {
            chunks.push(chunk.len());
            chunk.to_vec()
        },
        |all: &mut Vec<u32>, produced| all.extend(produced),
    );
    Trace {
        chunks,
        staged: produced_all.clone(),
        harvested: produced_all,
    }
}

#[test]
fn the_staged_drive_matches_the_serial_drive_for_every_chunk_shape() {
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
            staged_trace(&items, cut, weigh),
            serial_trace(&items, cut, weigh),
            "{count} items, cut {max_items}/{max_weight}"
        );
    }
}

#[test]
fn a_cut_withdrawn_midway_stages_and_harvests_the_chunks_already_processed() {
    let items: Vec<u32> = (0..100).collect();
    let withdrawing = || {
        let mut asked = 0usize;
        move || {
            asked += 1;
            (asked <= 3).then(|| ChunkCut::new(5, u64::MAX))
        }
    };
    let staged = staged_trace(&items, withdrawing(), |_| 0);
    assert_eq!(staged.chunks, vec![5, 5, 5]);
    assert_eq!(staged.staged, (0..15).collect::<Vec<u32>>());
    assert_eq!(staged.harvested, (0..15).collect::<Vec<u32>>());
}

#[test]
fn the_calling_thread_harvests_and_another_thread_stages() {
    let caller = std::thread::current().id();
    let items: Vec<u32> = (0..20).collect();
    let mut harvested_on_caller = true;
    let staged_on_caller = drive_chunks_staged(
        &items,
        || Some(ChunkCut::new(4, u64::MAX)),
        |_| 0,
        |chunk| chunk.to_vec(),
        || false,
        |on_caller: &mut bool, _: &[u32]| *on_caller |= std::thread::current().id() == caller,
        |_| harvested_on_caller &= std::thread::current().id() == caller,
        |on_caller| on_caller,
    );
    assert!(!staged_on_caller, "staging must run off the calling thread");
    assert!(harvested_on_caller, "harvest must run on the calling thread");
}

#[test]
fn staging_one_chunk_overlaps_processing_the_next() {
    let staging = Latch::default();
    let processing_next = Latch::default();
    let items: Vec<u32> = (0..2).collect();
    let mut processed = 0usize;
    let overlapped = drive_chunks_staged(
        &items,
        || Some(ChunkCut::new(1, u64::MAX)),
        |_| 0,
        |chunk| {
            processed += 1;
            if processed == 2 {
                processing_next.open();
                assert!(staging.wait(), "chunk 0 was never staged while chunk 1 was processed");
            }
            chunk.to_vec()
        },
        || true,
        |overlapped: &mut bool, produced: &[u32]| {
            if produced == [0] {
                staging.open();
                *overlapped &= processing_next.wait();
            }
        },
        drop,
        |overlapped| overlapped,
    );
    assert!(
        overlapped,
        "chunk 0's staging must still be running while chunk 1 is processed"
    );
}

#[test]
fn a_panic_in_staging_reaches_the_caller() {
    let items: Vec<u32> = (0..64).collect();
    let outcome = std::panic::catch_unwind(|| {
        drive_chunks_staged(
            &items,
            || Some(ChunkCut::new(4, u64::MAX)),
            |_| 0,
            |chunk| chunk.to_vec(),
            || 0usize,
            |seen: &mut usize, _: &[u32]| {
                *seen += 1;
                assert!(*seen < 3, "staging exploded");
            },
            drop,
            |seen| seen,
        )
    });
    let payload = outcome.expect_err("the staging panic must not be swallowed");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(message.contains("staging exploded"), "unexpected payload: {message}");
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

    drive_chunks_staged(
        &items,
        || Some(ChunkCut::new(16, u64::MAX)),
        |_| 1,
        |chunk| chunk.iter().map(|_| LiveProbe::new()).collect::<Vec<_>>(),
        || (),
        |(), _: &[LiveProbe]| std::thread::sleep(Duration::from_micros(200)),
        drop,
        |()| (),
    );

    assert_eq!(LIVE.load(Ordering::SeqCst), 0, "every chunk's results must be dropped");
    let peak = PEAK.load(Ordering::SeqCst);
    assert!(peak <= 32, "peak live results {peak} exceeds two chunks of 16");
}
