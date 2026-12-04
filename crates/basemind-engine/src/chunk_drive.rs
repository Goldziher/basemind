//! The scan pipeline's one chunked-drive primitive: a serial loop over weight-bounded chunks of
//! work whose interior runs in parallel.
//!
//! ## The invariant this enforces
//!
//! > No structure whose size is O(total files in the repo) may be simultaneously fully
//! > materialised and live across a phase boundary.
//!
//! Every phase that maps each file to a per-file result — the primary scan's `FileResult`s, the
//! resolve pass's `FileResolvedRefs` — hits its peak by materialising the whole corpus's results
//! and only then consuming them. This driver makes that shape unrepresentable for its callers: it
//! owns the `Vec<R>` a chunk produced, hands it to `absorb` *by value*, and drops it before the
//! next chunk is computed. Live per-item results are therefore O(chunk), never O(corpus).
//!
//! `process` and `absorb` are deliberately two closures rather than one. Fusing them would let a
//! caller keep every chunk's results in an accumulator of its own and the bound would evaporate;
//! split, it is the *driver* that decides when a chunk's results die. A caller that genuinely
//! needs something to outlive its chunk must project it into a different — and, being a
//! projection, smaller — type inside `absorb`. That projection is the whole point: the retained
//! type should have no field capable of holding the O(corpus) part.
//!
//! ## Why a weight budget and not just a count
//!
//! A count says nothing about bytes. One machine-generated source file can carry more resolved
//! edges (or symbols, or postings) than a thousand hand-written ones, so a pure count bound is the
//! same unbounded multiplier with a different constant. Each chunk is therefore cut on *either*
//! bound: whichever trips first. An item heavier than the whole budget still forms a chunk of one
//! — the driver never yields an empty chunk, so progress is guaranteed.
//!
//! ## No tokio
//!
//! `drive_chunks_governed` is a plain serial loop; all parallelism lives inside the caller's
//! `process` closure (rayon), which satisfies the scanner pipeline's rayon-only rule — see
//! `.ai-rulez/context/scanner-pipeline.md`. [`drive_chunks_pipelined`] adds exactly one scoped
//! thread and a rendezvous channel to overlap the serial `absorb` with the next chunk's `process`;
//! [`drive_chunks_staged`] does the same for a caller whose final step on the results is not `Send`.
//! [`drive_epoch`], which the primary scan uses, also starts the next chunk before the
//! previous one has finished, so the tail of a chunk does not leave workers idle.

/// Where to cut one chunk: a count bound and a weight bound, applied together.
///
/// `max_weight` is in whatever unit the caller's `weigh` function returns — source bytes for the
/// resolve pass. It is a *budget*, not a limit: the chunk that crosses it includes the item that
/// did, because a chunk must never be empty.
#[derive(Debug, Clone, Copy)]
pub struct ChunkCut {
    max_items: usize,
    max_weight: u64,
    min_items: usize,
}

impl ChunkCut {
    /// Both bounds must be non-zero; a zero bound would cut every chunk to nothing and the driver
    /// clamps it to one item rather than spinning.
    pub(crate) const fn new(max_items: usize, max_weight: u64) -> Self {
        Self {
            max_items,
            max_weight,
            min_items: 1,
        }
    }

    /// Keep at least `min_items` items per chunk (capped by `max_items`): the weight bound does not
    /// cut a chunk shorter, so a chunk always has enough items to keep a worker pool busy until its
    /// last item.
    pub(crate) const fn with_min_items(mut self, min_items: usize) -> Self {
        self.min_items = if min_items < self.max_items {
            min_items
        } else {
            self.max_items
        };
        self
    }

    /// Index one past the last item of the chunk starting at `start`. Always `> start` while
    /// items remain.
    fn boundary<T>(&self, items: &[T], start: usize, weigh: &impl Fn(&T) -> u64) -> usize {
        let mut weight = 0u64;
        for (offset, item) in items[start..].iter().enumerate() {
            if offset > 0 && offset >= self.max_items {
                return start + offset;
            }
            weight = weight.saturating_add(weigh(item));
            if weight >= self.max_weight && offset + 1 >= self.min_items {
                return start + offset + 1;
            }
        }
        items.len()
    }
}

/// Drive `items` through `process` in chunks cut by `cut`, handing each chunk's results to
/// `absorb` and dropping them before the next chunk begins.
///
/// `process` is the parallel interior (rayon inside); `absorb` is serial and is the only place a
/// chunk's results are visible. See the module docs for why the split is load-bearing.
#[cfg(test)]
pub(crate) fn drive_chunks<T, R>(
    items: &[T],
    cut: ChunkCut,
    weigh: impl Fn(&T) -> u64,
    mut process: impl FnMut(&[T]) -> Vec<R>,
    mut absorb: impl FnMut(Vec<R>),
) {
    drive_chunks_governed(
        &mut (),
        items,
        || Some(cut),
        |(), item| weigh(item),
        |(), chunk| process(chunk),
        |(), produced| absorb(produced),
    );
}

/// [`drive_chunks`] with the two things the primary scan needs and the resolve pass does not:
/// a caller state threaded *through* the driver, and a cut re-decided before every chunk.
///
/// **Why `ctx` instead of captured state.** The scan's `process` needs `&Store` (rayon workers read
/// blobs and the index through it) while its `absorb` needs `&mut Store` (it drains each result's
/// staged `FileEntry` into the file map). Two closures cannot capture those two borrows at once, so
/// the driver owns the state and lends each half the borrow it needs. `C = ()` recovers the plain
/// [`drive_chunks`] shape.
///
/// **Why `next_cut` is a closure.** It is the drive loop's admission point: it samples the memory
/// gate, narrows the cut when the process is over its ceiling, and returns `None` to stop the drive
/// entirely (cancellation). Deciding the cut per chunk is what makes the bound *actuating* rather
/// than merely advisory — see [`crate::scanner_drive`].
#[cfg(test)]
pub(crate) fn drive_chunks_governed<C, T, R>(
    ctx: &mut C,
    items: &[T],
    mut next_cut: impl FnMut() -> Option<ChunkCut>,
    weigh: impl Fn(&C, &T) -> u64,
    mut process: impl FnMut(&C, &[T]) -> Vec<R>,
    mut absorb: impl FnMut(&mut C, Vec<R>),
) {
    let mut start = 0usize;
    while start < items.len() {
        let Some(cut) = next_cut() else {
            return;
        };
        let end = {
            let ctx: &C = ctx;
            cut.boundary(items, start, &|item: &T| weigh(ctx, item))
        };
        let produced = process(ctx, &items[start..end]);
        absorb(ctx, produced);
        start = end;
    }
}

/// `drive_chunks_governed` with `absorb` overlapped with `process`: chunk N is absorbed on one
/// dedicated scoped thread while chunk N+1 is processed on the calling thread, so the workers
/// `process` fans out to do not idle through staging or a commit.
///
/// - `open` runs on the absorb thread and builds its state `S`, so `S` need not be `Send`;
///   `absorb` sees every chunk's results in chunk order; `close` consumes the state and its
///   result is returned. `absorb` runs inside the caller's current tracing span.
/// - `next_cut` stays on the calling thread and is asked before every chunk, so admission control
///   and cancellation (`None`) behave as in the serial driver; on `None` the chunks already
///   processed are absorbed and the drive returns.
/// - Memory: the hand-off channel has no buffer (a rendezvous), so a produced chunk waits in the
///   driver until the absorber takes it. At most two chunks' results are live: the one being
///   absorbed and the one that finished processing (or is processing) behind it.
/// - A panic in `absorb`, `open` or `close` is re-raised on the calling thread once the drive
///   stops; a panic in `process` unwinds the calling thread after the absorber has drained.
#[cfg(any(feature = "code-intel-js", feature = "code-intel-stack", test))]
pub(crate) fn drive_chunks_pipelined<T, R, S, O>(
    items: &[T],
    mut next_cut: impl FnMut() -> Option<ChunkCut>,
    weigh: impl Fn(&T) -> u64,
    mut process: impl FnMut(&[T]) -> Vec<R>,
    open: impl FnOnce() -> S + Send,
    mut absorb: impl FnMut(&mut S, Vec<R>) + Send,
    close: impl FnOnce(S) -> O + Send,
) -> O
where
    R: Send,
    O: Send,
{
    std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Vec<R>>(0);
        let span = tracing::Span::current();
        let absorber = scope.spawn(move || {
            let _entered = span.enter();
            let mut state = open();
            for produced in receiver {
                absorb(&mut state, produced);
            }
            close(state)
        });
        let mut start = 0usize;
        while start < items.len() {
            let Some(cut) = next_cut() else {
                break;
            };
            let end = cut.boundary(items, start, &weigh);
            let produced = process(&items[start..end]);
            if sender.send(produced).is_err() {
                break;
            }
            start = end;
        }
        drop(sender);
        absorber.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// [`drive_chunks_pipelined`] for a caller whose last step on a chunk's results is not `Send`.
///
/// The results of chunk N are staged on one dedicated scoped thread (`stage` borrows them, state
/// `S` is built by `open` on that thread) while chunk N+1 is processed on the calling thread. The
/// staged results then travel back to the calling thread, which hands them by value to `harvest`
/// in chunk order and drops what `harvest` leaves; `harvest` therefore may be a non-`Send`
/// `FnMut`, and a chunk's results are still consumed by it exactly once.
///
/// - `next_cut` stays on the calling thread, as in the other drivers; on `None` the chunks
///   already processed are staged and harvested and the drive returns.
/// - Memory: the hand-off to the stager is a rendezvous and the stager returns a chunk before it
///   accepts the next, so the calling thread harvests chunk N as soon as chunk N+1 is handed
///   over. At most two chunks' results are live: the one being staged and the one finished (or being processed)
///   behind it.
/// - A panic in `stage`, `open` or `close` is re-raised on the calling thread once the drive
///   stops; a panic in `process` or `harvest` unwinds the calling thread after the stager has
///   drained.
#[expect(
    clippy::too_many_arguments,
    reason = "the drive is parameterised by its seven closures and the items; a struct would only rename them"
)]
pub(crate) fn drive_chunks_staged<T, R, S, O>(
    items: &[T],
    mut next_cut: impl FnMut() -> Option<ChunkCut>,
    weigh: impl Fn(&T) -> u64,
    mut process: impl FnMut(&[T]) -> Vec<R>,
    open: impl FnOnce() -> S + Send,
    mut stage: impl FnMut(&mut S, &[R]) + Send,
    mut harvest: impl FnMut(Vec<R>),
    close: impl FnOnce(S) -> O + Send,
) -> O
where
    R: Send,
    O: Send,
{
    std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Vec<R>>(0);
        let (returned_sender, returned) = std::sync::mpsc::channel::<Vec<R>>();
        let span = tracing::Span::current();
        let stager = scope.spawn(move || {
            let _entered = span.enter();
            let mut state = open();
            for produced in receiver {
                stage(&mut state, &produced);
                if returned_sender.send(produced).is_err() {
                    break;
                }
            }
            close(state)
        });
        let mut start = 0usize;
        while start < items.len() {
            let Some(cut) = next_cut() else {
                break;
            };
            let end = cut.boundary(items, start, &weigh);
            let produced = process(&items[start..end]);
            if sender.send(produced).is_err() {
                break;
            }
            // The stager takes a chunk only after it has returned the previous one, so everything
            // before the chunk just sent is waiting here.
            returned.try_iter().for_each(&mut harvest);
            start = end;
        }
        drop(sender);
        // The stager returns every chunk it staged and then drops its end, so this drains them all
        // (in order) and ends once it has finished.
        returned.iter().for_each(&mut harvest);
        stager.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// How the next chunk of an overlapped drive is shaped.
pub(crate) struct ChunkPlan<P> {
    /// Where to cut the chunk; weight is not measured, so only the item bound applies.
    pub(crate) items: usize,
    /// Caller data handed to `process` for this chunk alone.
    pub(crate) params: P,
    /// Whether the chunk after this one may start while this one is still processing.
    pub(crate) overlap: bool,
}

/// Most chunks processing at once in [`drive_epoch`]: the one that is finishing and the
/// one that fills the workers it leaves idle.
pub(crate) const OVERLAP_DEPTH: usize = 2;

/// What an absorb asks of an overlapped drive that is still launching chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    /// Keep launching chunks.
    Continue,
    /// Launch no more chunks in this epoch: drain the ones in flight and return, so the caller holds
    /// nothing borrowed by `process` and may change what it read.
    Quiesce,
}

/// Where one epoch of an overlapped drive ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EpochEnd {
    /// Items cut into chunks, every one of them absorbed.
    pub(crate) consumed: usize,
    /// `next_chunk` returned `None`: the drive is over, whatever items remain.
    pub(crate) stopped: bool,
}

/// `drive_chunks_governed` without the chunk barrier: when a plan allows it, the next chunk
/// starts on its own thread while the previous one is still running, so the workers that run out of
/// items at the tail of a chunk (and the ones waiting on its closing commits) pick up the next
/// chunk's items instead of idling. `absorb` runs on the calling thread, in chunk order, while the
/// next chunk processes.
///
/// - `process` runs on a scoped thread per chunk, so it is `Fn + Sync` and holds no mutable caller
///   state; `absorb` is the only place a chunk's results are visible and sees them in chunk order.
/// - `next_chunk` runs on the calling thread before every launch, so admission control and
///   cancellation (`None`) behave as in the serial driver; on `None` the chunks already launched
///   are absorbed and the drive returns. A plan with `overlap == false` makes the following chunk
///   wait for this one to be absorbed, and itself waits for every earlier chunk to be absorbed, so
///   a narrowed chunk runs alone and the drive keeps its worker ceiling.
/// - Memory: at most [`OVERLAP_DEPTH`] chunks' results are live, plus nothing else the serial
///   drive did not already hold.
/// - A panic in `process` is re-raised on the calling thread once the chunks in flight have
///   finished; a panic in `absorb` unwinds the calling thread the same way.
#[cfg(test)]
pub(crate) fn drive_chunks_overlapped<T, R, P>(
    items: &[T],
    next_chunk: impl FnMut() -> Option<ChunkPlan<P>>,
    process: impl Fn(&[T], P) -> Vec<R> + Sync,
    mut absorb: impl FnMut(Vec<R>),
) where
    T: Sync,
    R: Send,
    P: Send,
{
    drive_epoch(items, next_chunk, process, |produced| {
        absorb(produced);
        Flow::Continue
    });
}

/// `drive_chunks_overlapped` for a caller that must change what `process` reads between stretches
/// of the drive: `absorb` answers [`Flow::Quiesce`] and the drive stops launching, absorbs every chunk
/// still in flight and returns where it stood. Every thread `process` ran on has finished by then, so
/// the caller owns what they borrowed again; it applies its changes and calls this on the items that
/// remain.
pub(crate) fn drive_epoch<T, R, P>(
    items: &[T],
    mut next_chunk: impl FnMut() -> Option<ChunkPlan<P>>,
    process: impl Fn(&[T], P) -> Vec<R> + Sync,
    mut absorb: impl FnMut(Vec<R>) -> Flow,
) -> EpochEnd
where
    T: Sync,
    R: Send,
    P: Send,
{
    std::thread::scope(|scope| {
        let process = &process;
        let mut in_flight: std::collections::VecDeque<std::thread::ScopedJoinHandle<'_, Vec<R>>> =
            std::collections::VecDeque::new();
        let mut start = 0usize;
        let mut overlap = false;
        let mut stopped = false;
        let mut quiescing = false;
        // A plan that does not allow overlap, drawn while an earlier chunk is still running, waits
        // here until every earlier chunk is absorbed: it leaves workers idle, so it runs alone.
        let mut deferred: Option<ChunkPlan<P>> = None;
        loop {
            let room = in_flight.len() < OVERLAP_DEPTH && (in_flight.is_empty() || overlap);
            if room && !stopped && !quiescing && start < items.len() {
                let plan = match deferred.take() {
                    Some(plan) => plan,
                    None => match next_chunk() {
                        Some(plan) => plan,
                        None => {
                            stopped = true;
                            continue;
                        }
                    },
                };
                if !plan.overlap && !in_flight.is_empty() {
                    deferred = Some(plan);
                    let handle = in_flight.pop_front().expect("a chunk is in flight");
                    let flow = absorb(handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
                    quiescing |= flow == Flow::Quiesce;
                    continue;
                }
                let end = ChunkCut::new(plan.items, u64::MAX).boundary(items, start, &|_: &T| 0);
                let chunk = &items[start..end];
                let params = plan.params;
                let span = tracing::Span::current();
                overlap = plan.overlap;
                in_flight.push_back(scope.spawn(move || {
                    let _entered = span.enter();
                    process(chunk, params)
                }));
                start = end;
                continue;
            }
            let Some(handle) = in_flight.pop_front() else {
                break;
            };
            let flow = absorb(handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
            quiescing |= flow == Flow::Quiesce;
        }
        EpochEnd {
            consumed: start,
            stopped,
        }
    })
}

#[cfg(test)]
#[path = "chunk_drive_pipelined_tests.rs"]
mod pipelined_tests;

#[cfg(test)]
#[path = "chunk_drive_epoch_tests.rs"]
mod epoch_tests;
#[cfg(test)]
#[path = "chunk_drive_overlapped_tests.rs"]
mod overlapped_tests;
#[cfg(test)]
#[path = "chunk_drive_staged_tests.rs"]
mod staged_tests;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Run the driver, returning the length of every chunk it cut.
    fn chunk_lengths<T>(items: &[T], cut: ChunkCut, weigh: impl Fn(&T) -> u64) -> Vec<usize> {
        let mut lengths = Vec::new();
        drive_chunks(
            items,
            cut,
            weigh,
            |chunk| {
                lengths.push(chunk.len());
                Vec::<()>::new()
            },
            |_| {},
        );
        lengths
    }

    /// The defect the weight bound exists for: a handful of edge-heavy items must force a chunk
    /// boundary that the count bound would sail straight past.
    #[test]
    fn the_weight_budget_cuts_chunks_the_count_bound_would_not() {
        let heavy: Vec<u64> = vec![4 * 1024 * 1024; 8];
        let cut = ChunkCut::new(1024, 8 * 1024 * 1024);

        let lengths = chunk_lengths(&heavy, cut, |bytes| *bytes);

        assert_eq!(
            lengths,
            vec![2, 2, 2, 2],
            "eight 4 MiB items under an 8 MiB budget must cut every two items, not once at 1024"
        );
    }

    /// The count bound still governs the common case, where per-item weight is negligible.
    #[test]
    fn the_count_bound_governs_when_items_are_light() {
        let light: Vec<u64> = vec![16; 10];
        let lengths = chunk_lengths(&light, ChunkCut::new(4, 8 * 1024 * 1024), |bytes| *bytes);
        assert_eq!(lengths, vec![4, 4, 2]);
    }

    /// A single item heavier than the entire budget must still make progress rather than
    /// producing an empty chunk forever.
    #[test]
    fn an_item_heavier_than_the_budget_forms_a_chunk_of_one() {
        let items: Vec<u64> = vec![u64::MAX, 1, 1];
        let lengths = chunk_lengths(&items, ChunkCut::new(1024, 1024), |bytes| *bytes);
        assert_eq!(lengths, vec![1, 2]);
    }

    /// Chunking is a scheduling change only: every item is processed exactly once, in order.
    #[test]
    fn every_item_is_processed_exactly_once_in_order() {
        let items: Vec<u32> = (0..37).collect();
        let mut seen: Vec<u32> = Vec::new();
        drive_chunks(
            &items,
            ChunkCut::new(5, 64),
            |_| 8,
            |chunk| chunk.to_vec(),
            |produced| seen.extend(produced),
        );
        assert_eq!(seen, items);
    }

    /// The governed driver re-asks for a cut before every chunk, so a caller that narrows under
    /// pressure narrows the very next chunk rather than the next scan.
    #[test]
    fn a_governed_drive_re_cuts_before_every_chunk() {
        let items: Vec<u32> = (0..15).collect();
        let mut budget = 8usize;
        let mut lengths: Vec<usize> = Vec::new();
        drive_chunks_governed(
            &mut lengths,
            &items,
            || {
                let cut = ChunkCut::new(budget, u64::MAX);
                budget = (budget / 2).max(1);
                Some(cut)
            },
            |_, _| 0,
            |_, chunk| vec![chunk.len()],
            |lengths: &mut Vec<usize>, produced| lengths.extend(produced),
        );
        assert_eq!(lengths, vec![8, 4, 2, 1]);
    }

    /// `None` from the cut stops the drive where it stands — the scan's cancellation seam.
    #[test]
    fn a_governed_drive_stops_when_the_cut_is_withdrawn() {
        let items: Vec<u32> = (0..100).collect();
        let mut driven = 0usize;
        let mut cuts = 0usize;
        drive_chunks_governed(
            &mut driven,
            &items,
            || {
                cuts += 1;
                (cuts <= 2).then(|| ChunkCut::new(5, u64::MAX))
            },
            |_, _| 0,
            |_, chunk| vec![chunk.len()],
            |driven: &mut usize, produced| *driven += produced.iter().sum::<usize>(),
        );
        assert_eq!(driven, 10, "the drive must stop at the first withdrawn cut");
    }

    /// Counts live instances of itself so a test can observe the driver's real peak.
    struct LiveProbe;

    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    impl LiveProbe {
        fn new() -> Self {
            let live = LIVE.fetch_add(1, Ordering::Relaxed) + 1;
            PEAK.fetch_max(live, Ordering::Relaxed);
            Self
        }
    }

    impl Drop for LiveProbe {
        fn drop(&mut self) {
            LIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// The invariant itself: a chunk's results are never live past that chunk, so the peak live
    /// set is O(chunk) even when the item count is orders of magnitude larger.
    #[test]
    fn no_chunk_result_is_live_past_its_own_chunk() {
        LIVE.store(0, Ordering::Relaxed);
        PEAK.store(0, Ordering::Relaxed);
        let items: Vec<u32> = (0..512).collect();
        let cut = ChunkCut::new(16, u64::MAX);

        drive_chunks(
            &items,
            cut,
            |_| 1,
            |chunk| chunk.iter().map(|_| LiveProbe::new()).collect(),
            |produced| {
                assert_eq!(
                    LIVE.load(Ordering::Relaxed),
                    produced.len(),
                    "absorb must see exactly its own chunk's results and no earlier chunk's"
                );
            },
        );

        assert_eq!(
            LIVE.load(Ordering::Relaxed),
            0,
            "the last chunk's results must be dropped too"
        );
        assert_eq!(
            PEAK.load(Ordering::Relaxed),
            16,
            "peak live results must be the chunk size, not the 512 items driven"
        );
    }
}
