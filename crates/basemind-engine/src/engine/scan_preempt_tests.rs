//! Tests for [`super`]: a client-waited named-path rescan preempts a client-less background pass.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::pool_config::PoolConfig;
use crate::store;

const SCAN_WAIT: Duration = Duration::from_secs(30);
const PATIENCE: Duration = Duration::from_secs(20);

/// A workspace of `files` small Rust sources.
fn workspace(files: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let status = crate::testing::git_command()
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("run git init");
    assert!(status.success());
    for index in 0..files {
        std::fs::write(
            dir.path().join(format!("f{index}.rs")),
            format!("pub fn f{index}() -> u32 {{ {index} }}\n"),
        )
        .expect("write source");
    }
    dir
}

fn pool() -> WorkspacePool {
    store::init_isolated_cache();
    WorkspacePool::with_config(PoolConfig::default().with_hot_cap(4).with_scan_wait(SCAN_WAIT))
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_named_client_rescan_cancels_the_background_pass_holding_the_store() {
    let pool = pool();
    let ws = workspace(2);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let hold = entry.preemption.hold(ScanClass::Background, &background);
    assert!(hold.is_some());

    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            let started = Instant::now();
            let named = Some(vec![ws.path().join("f0.rs")]);
            let outcome = pool.rescan(ws.path(), named, false, false, &ScanCancel::new());
            (outcome, started.elapsed())
        });
        wait_until("the client to ask the background pass to stop", || {
            background.is_cancelled()
        });
        // The pass ends: its registration and the lock it held go.
        drop(hold);
        drop(guard);
        let (outcome, waited) = client.join().expect("client thread");
        let (stats, cancelled) = outcome.expect("the client rescan ran");
        assert!(!cancelled);
        assert!(stats.updated >= 1, "the named file was indexed: {stats:?}");
        assert!(
            waited < SCAN_WAIT,
            "the client did not wait out `scan_wait`: {waited:?}"
        );
    });
}

/// The embedding catch-up runs as background passes over named paths; a whole-tree client behind one
/// must stop it, not wait out `scan_wait` for the batch.
#[test]
fn a_whole_tree_client_rescan_cancels_a_named_background_pass_holding_the_store() {
    let pool = pool();
    let ws = workspace(2);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let hold = entry.preemption.hold(ScanClass::Background, &background);
    assert!(hold.is_some());

    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            let started = Instant::now();
            let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::new());
            (outcome, started.elapsed())
        });
        wait_until("the whole-tree client to ask the named pass to stop", || {
            background.is_cancelled()
        });
        drop(hold);
        drop(guard);
        let (outcome, waited) = client.join().expect("client thread");
        outcome.expect("the client rescan ran");
        assert!(
            waited < SCAN_WAIT,
            "the client did not wait out `scan_wait`: {waited:?}"
        );
    });
}

#[test]
fn preempting_for_a_whole_tree_client_leaves_a_whole_tree_holder_alone() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let whole = ScanCancel::new();
    let hold = entry.preemption.hold_pass(ScanClass::Background, &whole, true);
    entry.preemption.preempt_named();
    assert!(!whole.is_cancelled(), "a whole-tree pass is joined, not stopped");
    drop(hold);

    let named = ScanCancel::new();
    let _hold = entry.preemption.hold_pass(ScanClass::Background, &named, false);
    entry.preemption.preempt_named();
    assert!(named.is_cancelled(), "a pass over named paths is stopped");
}

#[test]
fn a_client_pass_is_never_registered_as_preemptible() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let client = ScanCancel::new();

    assert!(entry.preemption.hold(ScanClass::Client, &client).is_none());
    entry.preemption.preempt();
    assert!(!client.is_cancelled());
}

#[test]
fn a_background_pass_waits_for_the_clients_ahead_of_it() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let waiting = entry.preemption.client_wait();
    let got_it = AtomicBool::new(false);

    std::thread::scope(|scope| {
        let background = scope.spawn(|| {
            let guard = entry.lock_store(ScanClass::Background, false, false, SCAN_WAIT, || false);
            got_it.store(true, Ordering::SeqCst);
            guard.is_ok()
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !got_it.load(Ordering::SeqCst),
            "the background pass took the store past a waiting client"
        );
        drop(waiting);
        assert!(background.join().expect("background thread"));
    });
}

#[test]
fn a_background_pass_preempted_by_a_client_resumes_and_finishes_the_tree() {
    const FILES: usize = 1500;
    let pool = pool();
    let ws = workspace(FILES);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let drain = ScanCancel::new();

    std::thread::scope(|scope| {
        let background = scope.spawn(|| pool.rescan_background(ws.path(), None, true, false, false, &drain));
        wait_until("the background pass to hold the store", || {
            entry
                .preemption
                .holder
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        });
        let named = Some(vec![ws.path().join("f0.rs")]);
        let (_, client_cancelled) = pool
            .rescan(ws.path(), named, false, false, &ScanCancel::new())
            .expect("the client rescan ran");
        assert!(!client_cancelled);

        let (stats, cancelled) = background.join().expect("background thread").expect("background pass");
        assert!(
            !cancelled,
            "a preempted pass resumes, it does not report itself cancelled"
        );
        assert!(!drain.is_cancelled());
        let indexed = entry
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .index
            .files
            .len();
        assert_eq!(
            indexed, FILES,
            "every file is indexed once the pass has resumed ({stats:?})"
        );
    });
}

#[test]
fn a_drained_background_pass_is_reported_cancelled_and_not_resumed() {
    let pool = pool();
    let ws = workspace(2);
    let drain = ScanCancel::new();
    drain.cancel();

    let (stats, cancelled) = pool
        .rescan_background(ws.path(), None, true, false, false, &drain)
        .expect("the pass returns");
    assert!(cancelled);
    assert_eq!(stats.scanned, 0);
}

fn ran(stats: ScanStats, cancelled: bool) -> PassEnd {
    PassEnd::ran(stats, cancelled)
}

fn counted(scanned: usize, updated: usize) -> ScanStats {
    ScanStats {
        scanned,
        updated,
        ..ScanStats::default()
    }
}

fn busy() -> WorkspacePoolError {
    WorkspacePoolError::Busy {
        waiting_on: "another scan of this workspace".to_owned(),
        waited: Duration::from_secs(30),
    }
}

/// A preemption: the attempt's own token tripped, the drain's not.
fn preempted(pass: &ScanCancel, stats: ScanStats) -> Result<PassEnd, WorkspacePoolError> {
    pass.cancel();
    Ok(ran(stats, true))
}

#[test]
fn resumed_passes_add_up_their_counts() {
    let first = ScanStats {
        scanned: 10,
        updated: 4,
        removed: 1,
        docs_degraded: 1,
        docs_text_fallback: 2,
        doc_timeouts: 3,
        ..ScanStats::default()
    };
    let second = ScanStats {
        scanned: 6,
        removed: 2,
        docs_degraded: 1,
        docs_text_fallback: 1,
        doc_timeouts: 1,
        escalated_to_full: Some(store::FullScanReason::RebuildPending),
        ..ScanStats::default()
    };
    let total = accumulate(first, &ran(second, false));
    assert_eq!((total.scanned, total.updated, total.removed), (16, 4, 3));
    assert_eq!(
        (total.docs_degraded, total.docs_text_fallback, total.doc_timeouts),
        (2, 3, 4)
    );
    assert!(total.escalated_to_full.is_some());

    let kept = accumulate(total, &ran(ScanStats::default(), false));
    assert!(
        kept.escalated_to_full.is_some(),
        "an earlier escalation is not forgotten"
    );
}

#[test]
fn a_coalesced_attempt_adds_nothing_to_the_total() {
    let earlier = counted(5, 2);
    let total = accumulate(earlier, &PassEnd::coalesced(counted(900, 400)));
    assert_eq!((total.scanned, total.updated), (5, 2));

    let alone = accumulate(ScanStats::default(), &PassEnd::coalesced(counted(900, 400)));
    assert_eq!(
        (alone.scanned, alone.updated),
        (0, 0),
        "a pass that only coalesced changed nothing"
    );
}

#[test]
fn a_pass_preempted_more_often_than_the_old_cap_still_finishes_with_every_count() {
    let drain = ScanCancel::new();
    let mut attempts = 0usize;
    let outcome = resume_background(
        &drain,
        |pass| {
            attempts += 1;
            if attempts <= 100 {
                preempted(pass, counted(1, 1))
            } else {
                Ok(ran(counted(1, 0), false))
            }
        },
        |_| unreachable!("nothing timed out"),
    );
    let (stats, cancelled) = outcome.expect("the pass ends");
    assert!(!cancelled, "preemption is not the drain");
    assert_eq!((stats.scanned, stats.updated), (101, 100));
    assert_eq!(attempts, 101);
}

#[test]
fn a_timeout_on_the_lock_after_a_preemption_is_retried_with_a_growing_wait_and_keeps_the_counts() {
    let drain = ScanCancel::new();
    let mut calls = 0usize;
    let mut waits = Vec::new();
    let outcome = resume_background(
        &drain,
        |pass| {
            calls += 1;
            match calls {
                1 => preempted(pass, counted(7, 3)),
                2..=4 => Err(busy()),
                _ => Ok(ran(counted(2, 1), false)),
            }
        },
        |wait| waits.push(wait),
    );
    let (stats, cancelled) = outcome.expect("the pass ends");
    assert!(!cancelled);
    assert_eq!(
        (stats.scanned, stats.updated),
        (9, 4),
        "the preempted attempt's counts survive the timeouts"
    );
    assert_eq!(
        waits,
        vec![BUSY_BACKOFF_START, BUSY_BACKOFF_START * 2, BUSY_BACKOFF_START * 4]
    );
}

#[test]
fn the_retry_wait_stops_growing_at_its_ceiling() {
    let drain = ScanCancel::new();
    let mut calls = 0usize;
    let mut waits = Vec::new();
    let outcome = resume_background(
        &drain,
        |_| {
            calls += 1;
            if calls <= 12 {
                Err(busy())
            } else {
                Ok(ran(counted(1, 0), false))
            }
        },
        |wait| waits.push(wait),
    );
    assert!(outcome.is_ok());
    assert_eq!(waits.iter().max().copied(), Some(BUSY_BACKOFF_MAX));
}

#[test]
fn a_pass_that_times_out_on_its_first_attempt_retries_instead_of_returning_busy() {
    let drain = ScanCancel::new();
    let mut calls = 0usize;
    let outcome = resume_background(
        &drain,
        |_| {
            calls += 1;
            if calls == 1 {
                Err(busy())
            } else {
                Ok(ran(counted(3, 3), false))
            }
        },
        |_| {},
    );
    assert_eq!(outcome.expect("retried").0.updated, 3);
}

#[test]
fn the_drain_ends_the_retries_and_keeps_the_counts() {
    let drain = ScanCancel::new();
    let mut calls = 0usize;
    let outcome = resume_background(
        &drain,
        |pass| {
            calls += 1;
            if calls == 1 {
                return preempted(pass, counted(4, 4));
            }
            drain.cancel();
            Err(busy())
        },
        |_| {},
    );
    let (stats, cancelled) = outcome.expect("the drain ends the pass");
    assert!(cancelled, "only the drain reports cancelled");
    assert_eq!(stats.updated, 4);
}

#[test]
fn a_failure_after_committed_work_carries_that_work() {
    let drain = ScanCancel::new();
    let mut calls = 0usize;
    let outcome = resume_background(
        &drain,
        |pass| {
            calls += 1;
            if calls == 1 {
                return preempted(pass, counted(8, 5));
            }
            Err(WorkspacePoolError::RootRefused {
                root: PathBuf::from("/"),
                message: "refused".to_owned(),
            })
        },
        |_| {},
    );
    match outcome {
        Err(WorkspacePoolError::AfterPartialPass { partial, source }) => {
            assert_eq!((partial.scanned, partial.updated), (8, 5));
            assert!(matches!(*source, WorkspacePoolError::RootRefused { .. }));
        }
        other => panic!("expected a failure carrying the partial counts: {other:?}"),
    }
}

#[test]
fn a_failure_before_any_work_is_returned_as_it_is() {
    let outcome = resume_background(
        &ScanCancel::new(),
        |_| {
            Err(WorkspacePoolError::RootRefused {
                root: PathBuf::from("/"),
                message: "refused".to_owned(),
            })
        },
        |_| {},
    );
    assert!(
        matches!(outcome, Err(WorkspacePoolError::RootRefused { .. })),
        "{outcome:?}"
    );
}

#[test]
fn a_whole_tree_client_rescan_that_times_out_names_the_background_holder_and_how_long_it_held() {
    store::init_isolated_cache();
    let ws = workspace(1);
    let pool = WorkspacePool::with_config(
        PoolConfig::default()
            .with_hot_cap(4)
            .with_scan_wait(Duration::from_millis(100)),
    );
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let _guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let _hold = entry.preemption.hold(ScanClass::Background, &background);
    std::thread::sleep(Duration::from_millis(50));

    let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::new());
    match outcome {
        Err(WorkspacePoolError::Busy { waiting_on, .. }) => {
            assert!(waiting_on.contains("another scan of this workspace"), "{waiting_on}");
            assert!(
                waiting_on.contains("background pass that has held it for"),
                "{waiting_on}"
            );
        }
        other => panic!("expected Busy naming the holder: {other:?}"),
    }
}

#[test]
fn a_timeout_behind_a_client_holder_names_no_background_pass() {
    store::init_isolated_cache();
    let ws = workspace(1);
    let pool = WorkspacePool::with_config(
        PoolConfig::default()
            .with_hot_cap(4)
            .with_scan_wait(Duration::from_millis(50)),
    );
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let _guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);

    match pool.rescan(ws.path(), None, false, false, &ScanCancel::new()) {
        Err(WorkspacePoolError::Busy { waiting_on, .. }) => assert_eq!(waiting_on, "another scan of this workspace"),
        other => panic!("expected the generic Busy: {other:?}"),
    }
}

#[test]
fn a_whole_tree_client_rescan_behind_a_whole_tree_background_pass_answers_busy_after_the_grace() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let _guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let _hold = entry.preemption.hold_pass(ScanClass::Background, &background, true);

    let started = Instant::now();
    let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::new());
    let waited = started.elapsed();

    match outcome {
        Err(WorkspacePoolError::Busy {
            waiting_on,
            waited: reported,
        }) => {
            assert!(waiting_on.contains("whole-tree background pass"), "{waiting_on}");
            assert!(
                reported >= WHOLE_TREE_JOIN_GRACE,
                "the Busy reports the wait it made: {reported:?}"
            );
        }
        other => panic!("expected Busy naming the whole-tree pass: {other:?}"),
    }
    assert!(
        waited < SCAN_WAIT / 2,
        "answered within the grace, not `scan_wait`: {waited:?}"
    );
    assert!(!background.is_cancelled(), "a whole-tree rescan does not preempt");
}

#[test]
fn a_whole_tree_client_rescan_joins_a_whole_tree_background_pass_that_ends_within_the_grace() {
    let pool = pool();
    let ws = workspace(2);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let background = ScanCancel::new();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
    let hold = entry.preemption.hold_pass(ScanClass::Background, &background, true);

    std::thread::scope(|scope| {
        let client = scope.spawn(|| pool.rescan(ws.path(), None, false, false, &ScanCancel::new()));
        // A whole-tree client is not counted while it waits for a whole-tree pass, so only time
        // tells that it is waiting: it must not have answered Busy before the pass ended.
        std::thread::sleep(Duration::from_millis(200));
        drop(hold);
        drop(guard);
        client.join().expect("client thread").expect("the client rescan ran");
    });
}

#[test]
fn a_named_client_rescan_keeps_the_full_wait_behind_a_whole_tree_background_pass() {
    let pool = WorkspacePool::with_config(
        PoolConfig::default()
            .with_hot_cap(4)
            .with_scan_wait(Duration::from_millis(1500)),
    );
    store::init_isolated_cache();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let _pass = entry.preemption.begin_whole_tree_pass();
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);

    let started = Instant::now();
    let outcome = entry.lock_store(ScanClass::Client, true, false, Duration::from_millis(1500), || false);
    assert!(
        matches!(outcome, Err((WaitEnd::TimedOut, waited)) if waited == Duration::from_millis(1500)),
        "a named rescan waits its whole bound"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(1400),
        "{:?}",
        started.elapsed()
    );
    drop(guard);
}

/// A whole-tree background pass that is preempted by a named client (or sits out a retry) holds no
/// lock for a while, but is still the pass a whole-tree client must not repeat.
#[test]
fn a_whole_tree_client_rescan_answers_busy_within_the_grace_while_the_background_pass_is_between_attempts() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let _pass = entry.preemption.begin_whole_tree_pass();
    assert!(
        entry
            .preemption
            .holder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none(),
        "the pass holds no lock"
    );

    let started = Instant::now();
    let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::new());
    let waited = started.elapsed();

    match outcome {
        Err(WorkspacePoolError::Busy {
            waiting_on,
            waited: reported,
        }) => {
            assert!(waiting_on.contains("whole-tree background pass"), "{waiting_on}");
            assert!(reported >= WHOLE_TREE_JOIN_GRACE, "{reported:?}");
        }
        other => panic!("expected Busy, not a second walk of the tree: {other:?}"),
    }
    assert!(
        waited < SCAN_WAIT / 2,
        "answered within the grace, not `scan_wait`: {waited:?}"
    );
}

/// A pass that registered after the client began waiting is seen: the client's wait was no longer
/// than `scan_wait` when it arrived, so the grace must be applied on every poll.
#[test]
fn a_whole_tree_client_rescan_waiting_behind_a_named_scan_answers_busy_once_a_whole_tree_pass_appears() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);

    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            let started = Instant::now();
            let outcome = pool.rescan(ws.path(), None, false, false, &ScanCancel::new());
            (outcome, started.elapsed())
        });
        wait_until("the client to wait for the store", || {
            entry.preemption.clients_waiting()
        });
        let _pass = entry.preemption.begin_whole_tree_pass();
        let (outcome, waited) = client.join().expect("client thread");
        assert!(matches!(outcome, Err(WorkspacePoolError::Busy { .. })), "{outcome:?}");
        assert!(waited < SCAN_WAIT / 2, "{waited:?}");
    });
    drop(guard);
}

/// A whole-tree background pass is outstanding from its first attempt, whatever it does between
/// attempts, and no longer once it ends.
#[test]
fn a_whole_tree_background_pass_is_outstanding_until_it_ends() {
    let pool = pool();
    let ws = workspace(8);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    assert!(!entry.preemption.whole_tree_outstanding());

    let seen = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let guard = entry.store.lock().unwrap_or_else(PoisonError::into_inner);
        let background =
            scope.spawn(|| pool.rescan_background(ws.path(), None, false, false, false, &ScanCancel::new()));
        wait_until("the background pass to be registered", || {
            let outstanding = entry.preemption.whole_tree_outstanding();
            seen.store(outstanding, Ordering::SeqCst);
            outstanding
        });
        drop(guard);
        background.join().expect("background thread").expect("the pass ran");
    });
    assert!(
        seen.load(Ordering::SeqCst),
        "the pass was registered while it waited for the lock"
    );
    assert!(!entry.preemption.whole_tree_outstanding(), "the pass ended");
}

#[test]
fn a_named_background_pass_is_not_a_whole_tree_pass() {
    let pool = pool();
    let ws = workspace(1);
    let entry = pool.get_or_open(ws.path()).expect("open entry");
    let named = Some(vec![ws.path().join("f0.rs")]);
    pool.rescan_background(ws.path(), named, false, false, false, &ScanCancel::new())
        .expect("the pass ran");
    assert!(!entry.preemption.whole_tree_outstanding());
    assert!(is_whole_tree(false, None));
    assert!(is_whole_tree(false, Some(&[])));
    assert!(is_whole_tree(true, Some(&[ws.path().join("f0.rs")])));
    assert!(!is_whole_tree(false, Some(&[ws.path().join("f0.rs")])));
}
