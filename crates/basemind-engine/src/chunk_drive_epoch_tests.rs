//! [`drive_epoch`]: a `Quiesce` from absorb stops the launches, drains what is in flight and hands
//! the caller back every borrow, and resuming on the remaining items is the same drive in pieces.

use super::*;

/// Plans cutting `size` items per chunk, forever, with overlap allowed.
fn plans(size: usize) -> impl FnMut() -> Option<ChunkPlan<usize>> {
    move || {
        Some(ChunkPlan {
            items: size,
            params: size,
            overlap: true,
        })
    }
}

/// Drive `items` in epochs the way the scan does: absorb queues each result and asks to quiesce once
/// `bound` are queued, and between epochs the queue is applied. Returns what was applied, in order,
/// the most that was ever queued and how many epochs ran.
fn epochs(items: &[u32], chunk: usize, bound: usize) -> (Vec<u32>, usize, usize) {
    let mut next_chunk = plans(chunk);
    let (mut applied, mut peak_queued, mut epochs_run) = (Vec::new(), 0usize, 0usize);
    let mut start = 0usize;
    while start < items.len() {
        let mut queue: Vec<u32> = Vec::new();
        let end = drive_epoch(
            &items[start..],
            &mut next_chunk,
            |slice, _| slice.iter().map(|item| item * 2).collect::<Vec<u32>>(),
            |produced| {
                queue.extend(produced);
                peak_queued = peak_queued.max(queue.len());
                if queue.len() >= bound {
                    Flow::Quiesce
                } else {
                    Flow::Continue
                }
            },
        );
        epochs_run += 1;
        start += end.consumed;
        applied.append(&mut queue);
        if end.stopped {
            break;
        }
    }
    (applied, peak_queued, epochs_run)
}

#[test]
fn quiescing_in_epochs_absorbs_every_item_once_in_order() {
    let items: Vec<u32> = (0..500).collect();
    let expected: Vec<u32> = items.iter().map(|item| item * 2).collect();
    for chunk in [1, 7, 50, 499, 1000] {
        for bound in [1, 10, 100, usize::MAX] {
            let (applied, _, _) = epochs(&items, chunk, bound);
            assert_eq!(applied, expected, "chunk {chunk}, bound {bound}");
        }
    }
}

#[test]
fn the_queue_never_holds_more_than_the_bound_plus_the_chunks_in_flight() {
    let items: Vec<u32> = (0..2000).collect();
    let (chunk, bound) = (25, 100);
    let (_, peak, epochs_run) = epochs(&items, chunk, bound);
    assert!(
        peak < bound + OVERLAP_DEPTH * chunk,
        "queued {peak}, the bound is {bound} plus {OVERLAP_DEPTH} chunks of {chunk}"
    );
    assert!(epochs_run > 1, "a bound this small must split the drive into epochs");
}

#[test]
fn no_bound_means_one_epoch() {
    let items: Vec<u32> = (0..300).collect();
    let (applied, _, epochs_run) = epochs(&items, 10, usize::MAX);
    assert_eq!(applied.len(), items.len());
    assert_eq!(epochs_run, 1);
}

#[test]
fn an_epoch_reports_where_it_stopped_and_whether_the_plans_ran_out() {
    let items: Vec<u32> = (0..10).collect();
    let mut asked = 0usize;
    let end = drive_epoch(
        &items,
        || {
            asked += 1;
            (asked <= 2).then_some(ChunkPlan {
                items: 3,
                params: 3,
                overlap: true,
            })
        },
        |slice, _| slice.to_vec(),
        |_| Flow::Continue,
    );
    assert_eq!(
        end,
        EpochEnd {
            consumed: 6,
            stopped: true
        }
    );
}

#[test]
fn a_finished_drive_is_not_reported_stopped() {
    let items: Vec<u32> = (0..10).collect();
    let end = drive_epoch(&items, plans(4), |slice, _| slice.to_vec(), |_| Flow::Continue);
    assert_eq!(
        end,
        EpochEnd {
            consumed: 10,
            stopped: false
        }
    );
}

#[test]
fn a_quiesced_epoch_launches_nothing_after_the_request() {
    let items: Vec<u32> = (0..100).collect();
    let launched = std::sync::atomic::AtomicUsize::new(0);
    let end = drive_epoch(
        &items,
        plans(10),
        |slice, _| {
            launched.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            slice.to_vec()
        },
        |_| Flow::Quiesce,
    );
    // The first absorb asks to quiesce; at most the one chunk launched beside the first is drained.
    assert!(end.consumed <= OVERLAP_DEPTH * 10, "consumed {}", end.consumed);
    assert_eq!(launched.load(std::sync::atomic::Ordering::SeqCst) * 10, end.consumed);
    assert!(!end.stopped);
}
