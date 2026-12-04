//! [`drive_chunks_overlapped`]: the same chunks and absorb order as the serial drive, the next chunk
//! starting while the previous one runs, absorb overlapping the next chunk, at most two chunks in
//! flight, and a plan that opts out of overlap keeping the chunks apart.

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

    fn is_open(&self) -> bool {
        *self.set.lock().unwrap()
    }

    fn wait(&self) -> bool {
        let guard = self.set.lock().unwrap();
        let (guard, _) = self.cond.wait_timeout_while(guard, LATCH_WAIT, |set| !*set).unwrap();
        *guard
    }
}

/// Plans cutting `size` items per chunk, forever, with the given overlap permission.
fn plans(size: usize, overlap: bool) -> impl FnMut() -> Option<ChunkPlan<usize>> {
    move || {
        Some(ChunkPlan {
            items: size,
            params: size,
            overlap,
        })
    }
}

/// Drive `items` and return every absorbed value in absorb order, each chunk's values doubled.
fn overlapped_absorbed(items: &[u32], next_chunk: impl FnMut() -> Option<ChunkPlan<usize>>) -> Vec<u32> {
    let mut absorbed = Vec::new();
    drive_chunks_overlapped(
        items,
        next_chunk,
        |chunk, _| chunk.iter().map(|item| item * 2).collect::<Vec<u32>>(),
        |produced| absorbed.extend(produced),
    );
    absorbed
}

#[test]
fn every_item_is_absorbed_once_in_order_whatever_the_chunk_size_or_overlap() {
    let items: Vec<u32> = (0..97).collect();
    let expected: Vec<u32> = items.iter().map(|item| item * 2).collect();
    for size in [1, 2, 7, 96, 97, 1000] {
        for overlap in [true, false] {
            assert_eq!(
                overlapped_absorbed(&items, plans(size, overlap)),
                expected,
                "chunk size {size}, overlap {overlap}"
            );
        }
    }
}

#[test]
fn an_empty_drive_asks_for_no_chunk() {
    let asked = AtomicUsize::new(0);
    let absorbed = overlapped_absorbed(&[], || {
        asked.fetch_add(1, Ordering::SeqCst);
        None
    });
    assert!(absorbed.is_empty());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[test]
fn chunks_are_cut_like_the_serial_drive_cuts_them() {
    let items: Vec<u32> = (0..10).collect();
    let lengths = Mutex::new(Vec::new());
    drive_chunks_overlapped(
        &items,
        plans(4, true),
        |chunk, _| {
            lengths.lock().unwrap().push(chunk.len());
            chunk.to_vec()
        },
        |_| {},
    );
    let mut lengths = lengths.into_inner().unwrap();
    lengths.sort_unstable();
    assert_eq!(lengths, vec![2, 4, 4]);
}

#[test]
fn the_next_chunk_starts_while_the_previous_one_is_still_running() {
    let items: Vec<u32> = (0..4).collect();
    let second_started = Latch::default();
    let first_saw_second = Mutex::new(None);
    drive_chunks_overlapped(
        &items,
        plans(2, true),
        |chunk, _| {
            if chunk[0] == 0 {
                *first_saw_second.lock().unwrap() = Some(second_started.wait());
            } else {
                second_started.open();
            }
            chunk.to_vec()
        },
        |_| {},
    );
    assert_eq!(
        *first_saw_second.lock().unwrap(),
        Some(true),
        "the first chunk was still running when the second one began"
    );
}

#[test]
fn a_plan_without_overlap_keeps_the_next_chunk_waiting_for_the_previous_absorb() {
    let items: Vec<u32> = (0..4).collect();
    let first_absorbed = Latch::default();
    let second_started_early = Mutex::new(false);
    drive_chunks_overlapped(
        &items,
        plans(2, false),
        |chunk, _| {
            if chunk[0] != 0 && !first_absorbed.is_open() {
                *second_started_early.lock().unwrap() = true;
            }
            chunk.to_vec()
        },
        |produced| {
            if produced[0] == 0 {
                first_absorbed.open();
            }
        },
    );
    assert!(!*second_started_early.lock().unwrap());
}

#[test]
fn absorb_runs_while_the_next_chunk_is_processing() {
    let items: Vec<u32> = (0..4).collect();
    let first_absorbed = Latch::default();
    let second_saw_absorb = Mutex::new(None);
    drive_chunks_overlapped(
        &items,
        plans(2, true),
        |chunk, _| {
            if chunk[0] != 0 {
                *second_saw_absorb.lock().unwrap() = Some(first_absorbed.wait());
            }
            chunk.to_vec()
        },
        |produced| {
            if produced[0] == 0 {
                first_absorbed.open();
            }
        },
    );
    assert_eq!(*second_saw_absorb.lock().unwrap(), Some(true));
}

#[test]
fn never_more_than_two_chunks_are_in_flight() {
    let items: Vec<u32> = (0..40).collect();
    let live = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    drive_chunks_overlapped(
        &items,
        plans(2, true),
        |chunk, _| {
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(2));
            live.fetch_sub(1, Ordering::SeqCst);
            chunk.to_vec()
        },
        |_| {},
    );
    assert!(peak.load(Ordering::SeqCst) <= OVERLAP_DEPTH);
}

#[test]
fn each_chunk_receives_the_params_of_its_own_plan() {
    let items: Vec<u32> = (0..6).collect();
    let mut sizes = vec![3usize, 2, 1].into_iter();
    let seen = Mutex::new(Vec::new());
    drive_chunks_overlapped(
        &items,
        || {
            sizes.next().map(|size| ChunkPlan {
                items: size,
                params: size * 10,
                overlap: false,
            })
        },
        |chunk, params| {
            seen.lock().unwrap().push((chunk.len(), params));
            chunk.to_vec()
        },
        |_| {},
    );
    assert_eq!(*seen.lock().unwrap(), vec![(3, 30), (2, 20), (1, 10)]);
}

#[test]
fn stopping_the_plans_absorbs_the_chunks_already_started_and_nothing_more() {
    let items: Vec<u32> = (0..10).collect();
    let mut remaining = 2usize;
    let absorbed = overlapped_absorbed(&items, || {
        remaining = remaining.checked_sub(1)?;
        Some(ChunkPlan {
            items: 3,
            params: 3,
            overlap: true,
        })
    });
    assert_eq!(absorbed, vec![0, 2, 4, 6, 8, 10]);
}

#[test]
#[should_panic(expected = "process blew up")]
fn a_panic_in_process_reaches_the_caller() {
    let items: Vec<u32> = (0..4).collect();
    drive_chunks_overlapped(
        &items,
        plans(2, true),
        |chunk, _| {
            assert!(chunk[0] != 2, "process blew up");
            chunk.to_vec()
        },
        |_| {},
    );
}

#[test]
fn a_plan_without_overlap_waits_for_the_chunk_still_running_before_it() {
    let items: Vec<u32> = (0..6).collect();
    let mut drawn = 0usize;
    let next_chunk = move || {
        drawn += 1;
        Some(ChunkPlan {
            items: 2,
            params: (),
            overlap: drawn != 2,
        })
    };
    let running = AtomicUsize::new(0);
    let widest = AtomicUsize::new(0);
    drive_chunks_overlapped(
        &items,
        next_chunk,
        |chunk, ()| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            widest.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(60));
            running.fetch_sub(1, Ordering::SeqCst);
            chunk.to_vec()
        },
        |_| {},
    );
    assert_eq!(
        widest.load(Ordering::SeqCst),
        1,
        "the narrowed second chunk and its neighbours never ran together"
    );
}
