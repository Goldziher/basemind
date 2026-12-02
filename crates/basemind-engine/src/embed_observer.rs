//! A hook through which an embedding application sees how long each model call took.
//!
//! The engine emits no metrics itself: an embedder installs one function with
//! [`set_batch_observer`], and the engine calls it with the wall time of every embedding batch.
//! Nothing but the duration crosses the hook, so no text, path or model name can leak through it.

use std::sync::OnceLock;
use std::time::Duration;

static OBSERVER: OnceLock<fn(Duration)> = OnceLock::new();

/// Install the function called with the wall time of each embedding batch. The first call wins;
/// later ones are ignored, so a process has one observer.
pub fn set_batch_observer(observer: fn(Duration)) {
    let _ = OBSERVER.set(observer);
}

/// Report one finished embedding batch to the installed observer, if any.
#[cfg(feature = "intelligence")]
pub(crate) fn observe_batch(elapsed: Duration) {
    if let Some(observer) = OBSERVER.get() {
        observer(elapsed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEEN_MILLIS: AtomicU64 = AtomicU64::new(0);

    fn remember(elapsed: Duration) {
        SEEN_MILLIS.store(elapsed.as_millis() as u64, Ordering::SeqCst);
    }

    #[cfg(feature = "intelligence")]
    #[test]
    fn an_installed_observer_receives_the_batch_duration_and_a_second_install_is_ignored() {
        set_batch_observer(remember);
        set_batch_observer(|_| unreachable!("the first observer stays"));
        observe_batch(Duration::from_millis(42));
        assert_eq!(SEEN_MILLIS.load(Ordering::SeqCst), 42);
    }
}
