//! Per-thread stack-graph state reused across files.
//!
//! Resolving one file builds a `StackGraph`, a `PartialPaths` arena set and a `Database`, grows
//! them to the file's size and drops them. Over a scan that is one allocate/grow/free cycle of
//! many arenas per file per worker. A worker instead keeps one [`Scratch`], empties it after each
//! file (the arenas keep their capacity) and reuses it for the next.
//!
//! The kept capacity is bounded: a scratch that a large file grew past
//! [`MAX_RETAINED_CAPACITY`] is dropped instead of kept, so reuse cannot pin gigabytes per worker.

use std::cell::RefCell;

use stack_graphs::graph::StackGraph;
use stack_graphs::partial::PartialPaths;
use stack_graphs::stitching::Database;

/// Most capacity (arena slots plus interned-string bytes, summed over every arena of a [`Scratch`])
/// a worker keeps between files. About 6 MB of arena memory at the largest slot size, so a 64-worker
/// pool pins under 400 MB; ordinary files stay far below it, and a file that exceeds it frees its
/// memory as it did before reuse.
pub(super) const MAX_RETAINED_CAPACITY: usize = 1 << 17;

/// The reusable arenas of one stack-graph resolution.
pub(super) struct Scratch {
    pub(super) graph: StackGraph,
    pub(super) partials: PartialPaths,
    pub(super) db: Database,
}

impl Scratch {
    pub(super) fn new() -> Self {
        Self {
            graph: StackGraph::new(),
            partials: PartialPaths::new(),
            db: Database::new(),
        }
    }

    /// Empties every arena, keeping the allocations.
    fn clear(&mut self) {
        self.graph.clear();
        self.partials.clear();
        self.db.clear();
    }

    /// Capacity [`Scratch::clear`] keeps, in the unit of [`MAX_RETAINED_CAPACITY`].
    pub(super) fn retained_capacity(&self) -> usize {
        self.graph.retained_capacity() + self.partials.retained_capacity() + self.db.retained_capacity()
    }
}

thread_local! {
    static SCRATCH: RefCell<Option<Scratch>> = const { RefCell::new(None) };
}

/// Run `f` with this thread's scratch, taking a fresh one when the thread has none. Afterwards the
/// scratch is emptied and kept for the next call, unless it grew past [`MAX_RETAINED_CAPACITY`].
///
/// `f` starts from an empty scratch whatever the previous call did, including when it failed. A
/// panic in `f` loses the scratch, so the next call starts from a fresh one.
pub(super) fn with_scratch<R>(f: impl FnOnce(&mut Scratch) -> R) -> R {
    let mut scratch = SCRATCH
        .with(|cell| cell.borrow_mut().take())
        .unwrap_or_else(Scratch::new);
    let result = f(&mut scratch);
    scratch.clear();
    if scratch.retained_capacity() <= MAX_RETAINED_CAPACITY {
        SCRATCH.with(|cell| *cell.borrow_mut() = Some(scratch));
    }
    result
}

/// Capacity this thread's kept scratch holds, or `None` when it keeps none. A test hook.
#[cfg(test)]
pub(super) fn kept_capacity() -> Option<usize> {
    SCRATCH.with(|cell| cell.borrow().as_ref().map(Scratch::retained_capacity))
}

/// Drop this thread's kept scratch.
pub(super) fn discard_kept() {
    SCRATCH.with(|cell| *cell.borrow_mut() = None);
}

/// Drop the kept scratch of every worker of the current rayon pool. A pool's threads outlive the
/// pass that grew their scratch, so a pass calls this when it finishes rather than leave the
/// arenas pinned for the rest of the process.
pub(super) fn discard_kept_on_all_workers() {
    rayon::broadcast(|_| discard_kept());
}
