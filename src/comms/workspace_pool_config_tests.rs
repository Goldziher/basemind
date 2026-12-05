//! The pool's bounds come from the [`PoolConfig`] it is built with. Included from
//! `workspace_pool.rs`, whose fixtures `super` resolves to.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::pool_config::{DEFAULT_READ_STACK_IDLE_TTL, DEFAULT_SCAN_SLOTS, default_build_slots};

use super::tests::{canonical, workspace_with_sources};
use super::*;

/// A slot count other than `default`.
fn non_default(default: usize) -> usize {
    if default == 2 { 3 } else { 2 }
}

/// Run `test` in a child of this test binary and insist it ran and passed.
///
/// The scan and build slots are process-wide and the first pool built wins, so a test that must see
/// a non-default count has to be the first pool in a fresh process. `module_path!` keeps the child's
/// `--exact` filter in step with the module this file is included as.
fn run_in_a_fresh_process(test: &str, marker: &str) {
    let module = module_path!();
    let path = module.split_once("::").map_or(module, |(_, rest)| rest);
    let name = format!("{path}::{test}");
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env(marker, "1")
        .output()
        .expect("spawn the child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{test} failed in its child process:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Five workspaces through a pool of two hot entries: the least recently used are evicted one by one,
/// and an evicted workspace's writer lock is released so another process may open it.
#[test]
fn five_workspaces_through_a_hot_cap_of_two_evict_the_least_recently_used_and_free_their_locks() {
    store::init_isolated_cache();
    let pool = WorkspacePool::with_config(PoolConfig::default().with_hot_cap(2));
    let roots: Vec<tempfile::TempDir> = (0..5).map(|_| workspace_with_sources()).collect();

    for root in &roots {
        pool.rescan(root.path(), None, false, false, &ScanCancel::default())
            .expect("scan workspace");
        assert!(pool.len() <= 2, "the pool never holds more than its hot cap");
    }

    let hot: Vec<PathBuf> = pool.accessed().into_iter().map(|workspace| workspace.root).collect();
    assert_eq!(hot.len(), 2);
    assert!(hot.contains(&canonical(&roots[3])), "the second most recent stays hot");
    assert!(hot.contains(&canonical(&roots[4])), "the most recent stays hot");

    for evicted in &roots[..3] {
        let dir = store::workspace_cache_dir(&canonical(evicted));
        assert!(
            matches!(store::probe_writer_lock(&dir), store::WriterProbe::Free),
            "an evicted workspace's writer lock is released"
        );
    }
    for hot_root in &roots[3..] {
        let dir = store::workspace_cache_dir(&canonical(hot_root));
        assert!(
            matches!(store::probe_writer_lock(&dir), store::WriterProbe::Held { .. }),
            "a hot workspace keeps its writer lock"
        );
    }
}

#[test]
fn the_pool_takes_its_bounds_from_the_config_it_is_built_with() {
    let config = PoolConfig::default()
        .with_hot_cap(7)
        .with_warm_read_stack_cap(5)
        .with_read_stack_idle_ttl(Duration::from_secs(30));

    let pool = WorkspacePool::with_config(config);

    assert_eq!(pool.config, config);
}

#[test]
fn a_pool_built_from_a_hot_cap_alone_keeps_the_default_idle_clock() {
    let pool = WorkspacePool::new(3);

    assert_eq!(pool.config.hot_cap, 3);
    assert_eq!(pool.config.read_stack_idle_ttl, DEFAULT_READ_STACK_IDLE_TTL);
}

/// A pool's `build_slots` sizes the read-stack build gate every hosted build takes a permit of, and
/// a later pool does not resize it.
#[test]
fn the_pools_build_slots_size_the_read_stack_build_gate() {
    const MARKER: &str = "BASEMIND_TEST_POOL_BUILD_SLOTS_CHILD";
    if std::env::var_os(MARKER).is_none() {
        run_in_a_fresh_process("the_pools_build_slots_size_the_read_stack_build_gate", MARKER);
        return;
    }

    let configured = non_default(default_build_slots());
    let pool = WorkspacePool::with_config(PoolConfig::default().with_build_slots(configured));
    assert_eq!(pool.config.build_slots, configured);
    assert_eq!(
        crate::mcp::background_pool::build_slots(),
        configured,
        "the pool configures the process-wide build slots"
    );
    let gate = &*crate::comms::read_stack_gate::READ_STACK_BUILD_GATE;
    assert_eq!(
        gate.available(),
        configured,
        "the read-stack build gate holds one permit per build slot"
    );

    let later = if configured == 1 { 2 } else { 1 };
    let _later = WorkspacePool::with_config(PoolConfig::default().with_build_slots(later));
    assert_eq!(
        crate::mcp::background_pool::build_slots(),
        configured,
        "the first pool wins"
    );
    assert_eq!(gate.available(), configured, "the gate keeps the first pool's size");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let held: Vec<_> = {
            let mut held = Vec::new();
            for _ in 0..configured {
                held.push(gate.acquire().await);
            }
            held
        };
        assert_eq!(gate.available(), 0, "every configured build slot is taken");
        assert!(
            gate.acquire_timeout(Duration::from_millis(50)).await.is_none(),
            "a build past the configured slots waits for a permit"
        );
        drop(held);
    });
    assert_eq!(gate.available(), configured, "permits return when the builds end");
}

/// A pool's `scan_slots` sizes the gate every daemon scan takes a permit of: at most that many scans
/// hold a blocking thread, the rest wait, and a later pool does not resize it.
#[test]
fn the_pools_scan_slots_size_the_daemon_scan_gate() {
    const MARKER: &str = "BASEMIND_TEST_POOL_SCAN_SLOTS_CHILD";
    if std::env::var_os(MARKER).is_none() {
        run_in_a_fresh_process("the_pools_scan_slots_size_the_daemon_scan_gate", MARKER);
        return;
    }

    let configured = non_default(DEFAULT_SCAN_SLOTS);
    let pool = WorkspacePool::with_config(PoolConfig::default().with_scan_slots(configured));
    assert_eq!(pool.config.scan_slots, configured);
    let slots = crate::comms::scan_slots::rescan_slots();
    assert_eq!(
        slots.available(),
        configured,
        "the daemon's scan gate holds one permit per scan slot"
    );

    let later = if configured == 1 { 2 } else { 1 };
    let _later = WorkspacePool::with_config(PoolConfig::default().with_scan_slots(later));
    assert_eq!(
        crate::comms::scan_slots::rescan_slots().available(),
        configured,
        "the first pool wins"
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .expect("runtime");
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    runtime.block_on(async {
        let tasks: Vec<_> = (0..configured + 2)
            .map(|_| {
                let (running, peak, release) = (Arc::clone(&running), Arc::clone(&peak), Arc::clone(&release));
                tokio::spawn(crate::comms::scan_slots::on_blocking_slot(slots, move || {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    let (open, opened) = &*release;
                    let mut open = open.lock().expect("release");
                    while !*open {
                        open = opened.wait(open).expect("release");
                    }
                    running.fetch_sub(1, Ordering::SeqCst);
                }))
            })
            .collect();
        for _ in 0..1000 {
            if running.load(Ordering::SeqCst) == configured {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            running.load(Ordering::SeqCst),
            configured,
            "every configured slot holds a scan"
        );
        assert_eq!(slots.available(), 0, "a scan past the slots waits at the gate");
        *release.0.lock().expect("release") = true;
        release.1.notify_all();
        for task in tasks {
            task.await.expect("join").expect("the scan ran");
        }
    });
    assert_eq!(
        peak.load(Ordering::SeqCst),
        configured,
        "at most the configured scan slots ran at once"
    );
}
