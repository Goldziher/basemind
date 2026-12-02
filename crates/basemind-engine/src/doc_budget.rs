//! A byte budget on the document extractions in flight.
//!
//! [`FootprintGate`](crate::backpressure::FootprintGate) reacts to memory already allocated, and its
//! sampler sees nothing in the first seconds of a scan: every worker finds the footprint low and
//! admits a large document, so a dozen of them (each priced at tens of times its size by
//! [`doc_cost`](crate::extract::doc_cost)) are extracting at once before the first allocation shows.
//! This budget counts the estimated cost of the documents admitted and makes the next one wait for
//! room, before it reads anything.

use std::sync::OnceLock;

use crate::extract::doc_cost::estimate_peak_from_len;
use crate::intel::resolve_stream_budget::{InFlightBudget, Slot};

const BYTES_PER_MIB: u64 = 1024 * 1024;

/// Estimated extraction bytes that may be in flight at once: 3 GiB, or half of `[resources]
/// max_footprint_mb` when that is set and lower, so the extractions leave the rest of the ceiling to
/// the scan's other work.
const DEFAULT_CAPACITY_BYTES: u64 = 3 << 30;

/// The capacity for a footprint ceiling of `limit_mb` (0 when the gate is off).
fn capacity_bytes(limit_mb: u64) -> u64 {
    match limit_mb {
        0 => DEFAULT_CAPACITY_BYTES,
        mb => DEFAULT_CAPACITY_BYTES.min(mb.saturating_mul(BYTES_PER_MIB) / 2),
    }
}

/// Wait until a document of `len` bytes and type `mime` fits beside the extractions in flight, then
/// hold its estimated cost until the returned slot drops. A document costing more than the whole
/// budget runs alone.
///
/// The first caller sets the capacity for the life of the process, like the process-wide document
/// semaphore. Never call it while holding the store lock: the wait is only for other extractions.
pub(crate) fn admit(len: u64, mime: &str, footprint_limit_mb: u64) -> Slot<'static> {
    static BUDGET: OnceLock<InFlightBudget> = OnceLock::new();
    BUDGET
        .get_or_init(|| InFlightBudget::new(capacity_bytes(footprint_limit_mb)))
        .acquire(estimate_peak_from_len(len, mime))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_capacity_is_three_gib_unless_the_footprint_ceiling_halves_to_less() {
        assert_eq!(capacity_bytes(0), 3 << 30);
        assert_eq!(capacity_bytes(64 * 1024), 3 << 30);
        assert_eq!(capacity_bytes(2048), 1024 * BYTES_PER_MIB);
    }

    #[test]
    fn a_document_that_does_not_fit_waits_for_the_one_in_flight() {
        let budget = Arc::new(InFlightBudget::new(100));
        let first = budget.acquire(70);
        let admitted = Arc::new(AtomicBool::new(false));
        let waiter = {
            let (budget, admitted) = (Arc::clone(&budget), Arc::clone(&admitted));
            std::thread::spawn(move || {
                let _slot = budget.acquire(70);
                admitted.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(100));
        assert!(!admitted.load(Ordering::SeqCst), "70 + 70 passes the capacity of 100");
        drop(first);
        waiter.join().expect("waiter");
        assert!(admitted.load(Ordering::SeqCst), "released room admits the waiter");
    }

    #[test]
    fn a_document_costing_more_than_the_budget_is_admitted_alone() {
        let budget = InFlightBudget::new(100);
        let huge = budget.acquire(10_000);
        let waiting = std::thread::scope(|scope| {
            let handle = scope.spawn(|| drop(budget.acquire(1)));
            std::thread::sleep(Duration::from_millis(100));
            let blocked = !handle.is_finished();
            drop(huge);
            handle.join().expect("small");
            blocked
        });
        assert!(waiting, "nothing runs beside a document that fills the whole budget");
    }
}
