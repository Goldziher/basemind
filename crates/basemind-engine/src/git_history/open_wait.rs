//! Opening the git-history index for a one-shot query that may queue behind another one.

use std::path::Path;
use std::time::{Duration, Instant};

use super::{GH_OPEN_BACKOFF, GIT_HISTORY_DIR, GitHistoryError, GitHistoryIndex, sweep_discarded};

impl GitHistoryIndex {
    /// [`GitHistoryIndex::open`] that keeps trying a `Locked` index for up to `wait`, for a one-shot
    /// query beside another one: that holder lets go when its command ends, so the query waits for
    /// the index instead of answering from a live walk. A lock still held after `wait` is the
    /// last attempt's `Locked`.
    pub fn open_within(basemind_dir: &Path, wait: Duration) -> Result<Self, GitHistoryError> {
        sweep_discarded(basemind_dir);
        let dir = basemind_dir.join(GIT_HISTORY_DIR);
        let deadline = Instant::now().checked_add(wait);
        loop {
            match Self::open_at(&dir) {
                Err(GitHistoryError::Fjall(fjall::Error::Locked))
                    if deadline.is_none_or(|deadline| Instant::now() < deadline) =>
                {
                    std::thread::sleep(GH_OPEN_BACKOFF);
                }
                outcome => return outcome,
            }
        }
    }
}
