use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

#[test]
fn a_held_lock_refuses_a_second_acquire_until_the_guard_drops() {
    let dir = tempfile::tempdir().unwrap();
    let lock = FlockLock;
    let guard = lock
        .acquire(dir.path(), LockHolder::Scan, Some(Duration::ZERO))
        .expect("a free lock is granted");
    let refused = lock.acquire(dir.path(), LockHolder::Rescan, Some(Duration::ZERO));
    assert!(matches!(refused, Err(StoreError::Locked { .. })), "{:?}", refused.err());
    drop(guard);
    lock.acquire(dir.path(), LockHolder::Rescan, Some(Duration::ZERO))
        .expect("the lock is free after the guard drops");
}

#[test]
fn a_timed_acquire_waits_for_the_holder_to_release() {
    let dir = tempfile::tempdir().unwrap();
    let guard = FlockLock
        .acquire(dir.path(), LockHolder::Scan, Some(Duration::ZERO))
        .unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(guard);
    });
    FlockLock
        .acquire(dir.path(), LockHolder::Rescan, Some(Duration::from_secs(10)))
        .expect("the lock is granted once the holder releases");
    releaser.join().unwrap();
}

/// A lock that counts its acquires and releases, and can refuse.
struct Recording {
    acquired: AtomicUsize,
    released: std::sync::Arc<AtomicUsize>,
    refuse: bool,
}

struct Released(std::sync::Arc<AtomicUsize>);

impl WorkspaceLockGuard for Released {}

impl Drop for Released {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl WorkspaceLock for Recording {
    fn acquire(
        &self,
        basemind_dir: &Path,
        _holder: LockHolder,
        _wait: Option<Duration>,
    ) -> Result<Box<dyn WorkspaceLockGuard>, StoreError> {
        self.acquired.fetch_add(1, Ordering::SeqCst);
        if self.refuse {
            return Err(StoreError::Locked {
                path: basemind_dir.join(".lock"),
                holder: None,
            });
        }
        Ok(Box::new(Released(self.released.clone())))
    }
}

#[test]
fn a_custom_lock_is_used_through_the_trait_object() {
    let released = std::sync::Arc::new(AtomicUsize::new(0));
    let lock: Box<dyn WorkspaceLock> = Box::new(Recording {
        acquired: AtomicUsize::new(0),
        released: released.clone(),
        refuse: false,
    });
    let guard = lock.acquire(Path::new("/w"), LockHolder::Serve, None).unwrap();
    assert_eq!(released.load(Ordering::SeqCst), 0);
    drop(guard);
    assert_eq!(released.load(Ordering::SeqCst), 1);

    let refusing = Recording {
        acquired: AtomicUsize::new(0),
        released,
        refuse: true,
    };
    let refused = refusing.acquire(Path::new("/w"), LockHolder::Serve, None);
    assert!(matches!(refused, Err(StoreError::Locked { .. })));
    assert_eq!(refusing.acquired.load(Ordering::SeqCst), 1);
}

#[test]
fn a_timed_acquire_waits_out_a_wait_shorter_than_the_retry_interval() {
    let dir = tempfile::tempdir().unwrap();
    let _held = FlockLock
        .acquire(dir.path(), LockHolder::Scan, Some(Duration::ZERO))
        .unwrap();
    let wait = RETRY_INTERVAL / 2;
    let started = Instant::now();
    let refused = FlockLock.acquire(dir.path(), LockHolder::Rescan, Some(wait));
    assert!(matches!(refused, Err(StoreError::Locked { .. })), "{:?}", refused.err());
    assert!(
        started.elapsed() >= wait,
        "returned after {:?}, before {wait:?}",
        started.elapsed()
    );
}

#[test]
fn a_timed_acquire_of_an_unrepresentable_wait_waits_for_the_holder_instead_of_overflowing() {
    let dir = tempfile::tempdir().unwrap();
    let guard = FlockLock
        .acquire(dir.path(), LockHolder::Scan, Some(Duration::ZERO))
        .unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(guard);
    });
    FlockLock
        .acquire(dir.path(), LockHolder::Rescan, Some(Duration::MAX))
        .expect("the lock is granted once the holder releases");
    releaser.join().unwrap();
}
