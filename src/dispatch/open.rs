//! How a process opens the workspace it serves: the engine's [`OpenOptions`] with this process's
//! hooks, and the git-history handle it may hold.

use std::path::Path;
use std::sync::Arc;

use super::history_sync;
#[cfg(feature = "memory")]
use super::identity;
use crate::engine::workspace::OpenOptions;

/// The engine's open options for a host with the given switches, wired to this process's
/// git-history sync and agent identity.
pub(crate) fn open_options(background: bool, read_only: bool, lazy_cache: bool) -> OpenOptions {
    let options = OpenOptions::default()
        .background(background)
        .read_only(read_only)
        .lazy_cache(lazy_cache)
        .history_sync(Some(history_sync::request));
    #[cfg(feature = "memory")]
    let options = options.memory_owner(identity::resolve_agent_id);
    options
}

/// The git-history handle this process gets, if any. Fjall's directory lock is exclusive — even a
/// read-only open takes it — so `git-history.fjall/` has exactly one holder machine-wide, and the
/// only question here is whether that holder is us or the daemon:
///
/// * **a daemon is up**: the DAEMON holds the database. A session it hosts reads it in process
///   through the daemon's handle. Any other session (a CLI command on a view the daemon does not
///   host) gets no handle and live-walks: it cannot win the lock, and trying would burn the retry
///   ladder on every invocation. The CLI asks whether a daemon is up, which is one `stat` when
///   there is none (see [`crate::comms::singleton::daemon_is_up`]).
/// * **no daemon** (a standalone process, or a non-`comms` build): this process holds the
///   database and builds it in-process, as before. Nobody else can, and history tools would
///   otherwise permanently live-walk.
/// * **read-only fallback** (another process owns the write lock, no daemon): no handle — history
///   tools live-walk, visibly (`partial: true`, and the CLI's `notice`). A one-shot CLI command
///   beside such a long-lived process does not try the database at all. Beside another one-shot
///   query it waits up to [`crate::store_lock::QUERY_WAIT`] for the index, so concurrent readers
///   queue and answer alike.
pub(crate) fn open_git_history(
    history_dir: &Path,
    has_repo: bool,
    background: bool,
    read_only: bool,
) -> Option<Arc<crate::git_history::GitHistoryIndex>> {
    if !has_repo || !crate::git_history::index_enabled() {
        return None;
    }
    #[cfg(all(feature = "comms", any(unix, windows)))]
    if crate::comms::singleton::daemon_is_up() {
        // ~keep The daemon holds the database and fjall's lock is exclusive even to a reader
        // ~keep (fjall `locked_file.rs` `try_lock`), so a session it does not host live-walks.
        return None;
    }
    // ~keep A one-shot query never syncs, so an index it would open empty would stay empty.
    if read_only || (!background && !crate::git_history::GitHistoryIndex::exists(history_dir)) {
        return None;
    }
    // ~keep A long-lived writer (`serve`, `watch`) holds the index for as long as it runs: live-walk
    // ~keep at once instead of waiting on it. A one-shot query beside this one holds it for one
    // ~keep command, so that case waits its turn (bounded) and answers from the index.
    let opened = if background {
        crate::git_history::GitHistoryIndex::open(history_dir)
    } else if !crate::store_lock::writer_lock_is_held(history_dir) {
        crate::git_history::GitHistoryIndex::open_once(history_dir)
    } else if crate::store_lock::held_by_query(history_dir) {
        crate::git_history::GitHistoryIndex::open_within(history_dir, crate::store_lock::QUERY_WAIT)
    } else {
        return None;
    };
    match opened {
        Ok(index) => Some(Arc::new(index)),
        Err(error) => {
            tracing::warn!(?error, "git-history index unavailable; tools will live-walk");
            None
        }
    }
}
