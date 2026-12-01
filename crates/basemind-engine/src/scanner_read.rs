//! Opening one working-tree file for a scan read, with as few syscalls as the confinement rules
//! allow.
//!
//! A cold scan reads every candidate once, so each per-file syscall is multiplied by the file
//! count (100k files on a large monorepo). The read used to spend an `lstat` to refuse a symlink
//! and two `realpath` walks (one per path component each) to prove the file stayed under the
//! root, before the `open` and `fstat` that do the work. This module folds the symlink refusal into
//! the `open` (`O_NOFOLLOW`) and canonicalizes the root at most once per [`CACHE_TTL`]. The parent
//! directory is canonicalized on every read: a decision made for an earlier file must not vouch
//! for a directory that was swapped for a symlink since.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long the canonicalized root is trusted. A root swapped for a link elsewhere cannot admit a
/// file: the freshly canonicalized parent then no longer starts with the cached root, so the
/// window never widens what a read may reach.
const CACHE_TTL: Duration = Duration::from_secs(1);

/// Open `abs` for reading without ever blocking on it.
///
/// `O_NONBLOCK` makes opening a FIFO return at once (the caller's `fstat` then refuses it), and is
/// a no-op on regular files. With `follow_symlinks` off the final component is opened with
/// `O_NOFOLLOW`, so a symlink is refused by the open itself ([`is_symlink_refusal`]) instead of by
/// a separate `lstat`.
pub(crate) fn open_for_read(abs: &Path, follow_symlinks: bool) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let mut flags = libc::O_NONBLOCK;
        if !follow_symlinks {
            flags |= libc::O_NOFOLLOW;
        }
        std::fs::OpenOptions::new().read(true).custom_flags(flags).open(abs)
    }
    #[cfg(not(unix))]
    {
        if !follow_symlinks && !std::fs::symlink_metadata(abs)?.is_file() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        File::open(abs)
    }
}

/// Whether `error`, from [`open_for_read`] with symlinks not followed, is the refusal of a symlink.
pub(crate) fn is_symlink_refusal(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        error.kind() == io::ErrorKind::InvalidInput
    }
}

/// Whether `abs`, a file already known not to be a symlink, lies under the real path of `root`.
///
/// The file is not a link, so its real path is its parent's real path plus its own name: only the
/// parent directory is canonicalized, on every call, against the root's real path, which is cached
/// per thread. A path with no file name, or one that fails to canonicalize, is outside.
pub(crate) fn is_inside_root(root: &Path, abs: &Path) -> bool {
    thread_local! {
        static CACHE: std::cell::RefCell<ConfineCache> = std::cell::RefCell::new(ConfineCache::default());
    }
    CACHE.with(|cache| cache.borrow_mut().is_inside(root, abs, Instant::now()))
}

#[derive(Default)]
struct ConfineCache {
    root: Option<(PathBuf, PathBuf)>,
    stamped: Option<Instant>,
    canonicalized: u64,
}

impl ConfineCache {
    fn is_inside(&mut self, root: &Path, abs: &Path, now: Instant) -> bool {
        if abs.file_name().is_none() {
            return false;
        }
        let Some(parent) = abs.parent() else {
            return false;
        };
        if self
            .stamped
            .is_none_or(|at| now.saturating_duration_since(at) >= CACHE_TTL)
        {
            self.root = None;
            self.stamped = Some(now);
        }
        let Some(real_root) = Self::resolve(&mut self.canonicalized, &mut self.root, root) else {
            return false;
        };
        self.canonicalized += 1;
        parent
            .canonicalize()
            .is_ok_and(|real_parent| real_parent.starts_with(real_root))
    }

    /// The real path of `path`, from `slot` when it was resolved for the same `path`.
    fn resolve<'a>(canonicalized: &mut u64, slot: &'a mut Option<(PathBuf, PathBuf)>, path: &Path) -> Option<&'a Path> {
        if slot.as_ref().is_none_or(|(key, _)| key != path) {
            *canonicalized += 1;
            *slot = Some((path.to_path_buf(), path.canonicalize().ok()?));
        }
        slot.as_ref().map(|(_, real)| real.as_path())
    }
}

#[cfg(test)]
#[path = "scanner_read_tests.rs"]
mod tests;
