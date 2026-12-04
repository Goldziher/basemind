//! Process-wide rayon pools, each built once on first use.
//!
//! A check-then-build pool lets concurrent first callers each spawn a whole pool and race to publish
//! one: the losers' workers are spawned for nothing, and on a machine near its thread limit a loser's
//! build can fail while the winner's pool is there to use. Here one lock covers the build and its
//! publication, and a failed build publishes nothing, so the next call builds again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// The pool in `cell`, built by `build` when `cell` is still empty. Concurrent first callers wait
/// for one build and share its pool; an `Err` from `build` is returned and leaves `cell` empty.
pub(crate) fn built_once<E>(
    cell: &'static OnceLock<rayon::ThreadPool>,
    build: impl FnOnce() -> Result<rayon::ThreadPool, E>,
) -> Result<&'static rayon::ThreadPool, E> {
    static BUILDING: Mutex<()> = Mutex::new(());
    if let Some(pool) = cell.get() {
        return Ok(pool);
    }
    let _building = BUILDING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(pool) = cell.get() {
        return Ok(pool);
    }
    let pool = build()?;
    Ok(cell.get_or_init(|| pool))
}

/// Log once at `warn` when a caller asked for `requested` workers of the process-wide `pool` named
/// `name` but the pool built for an earlier caller has another width. `0` asks for the automatic
/// size and never mismatches. `warned` is the call site's own flag, so each pool warns once.
pub(crate) fn warn_once_on_width_mismatch(
    warned: &AtomicBool,
    name: &str,
    requested: usize,
    pool: &rayon::ThreadPool,
) {
    let applied = pool.current_num_threads();
    if requested == 0 || requested == applied || warned.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::warn!(
        pool = name,
        requested,
        applied,
        "the {name} pool is process-wide and was sized by an earlier caller: {applied} workers apply, not the {requested} requested"
    );
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use super::*;

    fn one_worker() -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
        rayon::ThreadPoolBuilder::new().num_threads(1).build()
    }

    #[test]
    fn concurrent_first_callers_share_one_build() {
        static CELL: OnceLock<rayon::ThreadPool> = OnceLock::new();
        static BUILDS: AtomicUsize = AtomicUsize::new(0);
        const CALLERS: usize = 4;
        let start = Arc::new(Barrier::new(CALLERS));
        let callers: Vec<_> = (0..CALLERS)
            .map(|_| {
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    built_once(&CELL, || {
                        BUILDS.fetch_add(1, Ordering::SeqCst);
                        // Holds the build open so an unserialized caller would start its own.
                        std::thread::sleep(Duration::from_millis(50));
                        one_worker()
                    })
                    .expect("the pool builds")
                })
            })
            .collect();
        let pools: Vec<&'static rayon::ThreadPool> = callers
            .into_iter()
            .map(|caller| caller.join().expect("caller"))
            .collect();
        assert_eq!(BUILDS.load(Ordering::SeqCst), 1);
        assert!(pools.iter().all(|pool| std::ptr::eq(*pool, pools[0])));
    }

    #[test]
    fn a_width_mismatch_sets_the_warned_flag_once_and_a_match_or_auto_does_not() {
        let pool = one_worker().expect("pool");
        let warned = AtomicBool::new(false);

        warn_once_on_width_mismatch(&warned, "test", 0, &pool);
        warn_once_on_width_mismatch(&warned, "test", 1, &pool);
        assert!(!warned.load(Ordering::SeqCst), "auto and a matching width stay silent");

        warn_once_on_width_mismatch(&warned, "test", 3, &pool);
        assert!(warned.load(Ordering::SeqCst), "a differing width warns");
    }

    #[test]
    fn a_failed_build_leaves_the_cell_empty_for_a_retry() {
        static CELL: OnceLock<rayon::ThreadPool> = OnceLock::new();
        let failed = built_once(&CELL, || Err::<rayon::ThreadPool, _>("refused"));
        assert_eq!(failed.err(), Some("refused"));
        assert!(CELL.get().is_none());
        let pool = built_once(&CELL, one_worker).expect("the retry builds");
        assert_eq!(pool.current_num_threads(), 1);
    }
}
