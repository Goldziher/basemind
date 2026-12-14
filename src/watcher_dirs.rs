//! The directories the Linux watcher holds a non-recursive inotify watch on.
//!
//! Split out of `watcher.rs` at the module-size cap. The set is kept so a directory that goes away
//! releases the watches of its whole subtree, and so a directory already armed is not walked again
//! on every event it produces.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use notify::{RecursiveMode, Watcher};
#[cfg(target_os = "linux")]
use notify_debouncer_full::NoCache;
use tracing::{debug, warn};

use crate::watch_health::WatchHealth;

/// What [`DirWatches`] arms and releases through: the debouncer in production, a recorder in tests.
#[cfg(any(target_os = "linux", test))]
pub(super) trait DirRegistry {
    fn watch_dir(&mut self, dir: &Path) -> Result<(), notify::Error>;
    fn unwatch_dir(&mut self, dir: &Path);
}

#[cfg(target_os = "linux")]
impl<W: notify::Watcher> DirRegistry for notify_debouncer_full::Debouncer<W, NoCache> {
    fn watch_dir(&mut self, dir: &Path) -> Result<(), notify::Error> {
        self.watch(dir, RecursiveMode::NonRecursive)
    }

    fn unwatch_dir(&mut self, dir: &Path) {
        let _ = self.unwatch(dir);
    }
}

/// The directories the Linux watcher holds a non-recursive watch on. Kept so a directory that goes
/// away releases the watches of its whole subtree, and so a directory already armed is not walked
/// again on every event it produces.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(super) struct DirWatches {
    pub(super) watched: BTreeSet<PathBuf>,
    /// Directories the inotify watch limit refused a watch, so their edits go unseen. Retried
    /// whenever their subtree is armed again.
    pub(super) refused: BTreeSet<PathBuf>,
}

#[cfg(any(target_os = "linux", test))]
impl DirWatches {
    /// Whether the watch limit left any directory unwatched.
    pub(super) fn has_unwatched(&self) -> bool {
        !self.refused.is_empty()
    }

    /// The topmost unwatched directories: rescanning one covers every unwatched directory beneath it.
    pub(super) fn unwatched_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        // Sorted, so a directory's descendants follow it directly.
        for dir in &self.refused {
            if !roots.last().is_some_and(|top| dir.starts_with(top)) {
                roots.push(dir.clone());
            }
        }
        roots
    }

    /// Bring the watch set in line with the batch's `paths`: release first, then arm, so a
    /// directory renamed within the tree drops the watch that still reports under its old name
    /// before its new name is armed.
    pub(super) fn sync(
        &mut self,
        registry: &mut impl DirRegistry,
        filter: &crate::scanner_filter::IndexFilter,
        paths: &[PathBuf],
    ) {
        for p in paths {
            let is_dir = std::fs::symlink_metadata(p).is_ok_and(|meta| meta.is_dir());
            if !is_dir {
                self.release_tree(registry, p);
            }
        }
        for p in paths {
            self.arm_tree(registry, filter, p);
        }
    }

    /// Re-derive the watches under `dir` from disk once the OS dropped events beneath it: release
    /// every watched directory there that is gone, arm every watchable one not yet armed.
    pub(super) fn resync(
        &mut self,
        registry: &mut impl DirRegistry,
        filter: &crate::scanner_filter::IndexFilter,
        dir: &Path,
    ) {
        let gone: Vec<PathBuf> = self
            .watched
            .range(dir.to_path_buf()..)
            .take_while(|p| p.starts_with(dir))
            .filter(|p| !std::fs::symlink_metadata(p).is_ok_and(|meta| meta.is_dir()))
            .cloned()
            .collect();
        for dir in gone {
            registry.unwatch_dir(&dir);
            self.watched.remove(&dir);
        }
        let refused_gone: Vec<PathBuf> = self
            .refused
            .range(dir.to_path_buf()..)
            .take_while(|p| p.starts_with(dir))
            .filter(|p| !std::fs::symlink_metadata(p).is_ok_and(|meta| meta.is_dir()))
            .cloned()
            .collect();
        for path in refused_gone {
            self.refused.remove(&path);
        }
        if !self.watched.contains(dir) && !filter.is_watchable_dir(dir) {
            return;
        }
        self.register_subtree(registry, filter, dir);
    }

    /// Release the watch on `gone` and on every watched directory beneath it.
    pub(super) fn release_tree(&mut self, registry: &mut impl DirRegistry, gone: &Path) {
        let beneath: Vec<PathBuf> = self
            .watched
            .range(gone.to_path_buf()..)
            .take_while(|p| p.starts_with(gone))
            .cloned()
            .collect();
        for dir in beneath {
            registry.unwatch_dir(&dir);
            self.watched.remove(&dir);
        }
        let refused: Vec<PathBuf> = self
            .refused
            .range(gone.to_path_buf()..)
            .take_while(|p| p.starts_with(gone))
            .cloned()
            .collect();
        for dir in refused {
            self.refused.remove(&dir);
        }
    }

    /// Arm `dir` and every watchable directory beneath it, unless `dir` is already armed.
    pub(super) fn arm_tree(
        &mut self,
        registry: &mut impl DirRegistry,
        filter: &crate::scanner_filter::IndexFilter,
        dir: &Path,
    ) {
        if self.watched.contains(dir) || !filter.is_watchable_dir(dir) {
            return;
        }
        self.register_subtree(registry, filter, dir);
    }

    /// Register every watchable directory at or under `dir` not yet watched.
    pub(super) fn register_subtree(
        &mut self,
        registry: &mut impl DirRegistry,
        filter: &crate::scanner_filter::IndexFilter,
        dir: &Path,
    ) {
        for sub in filter.subtree_dirs(dir) {
            if !self.watched.contains(&sub) {
                self.register(registry, sub);
            }
        }
    }

    /// Register a watch on `dir`. A failure is not fatal: the directory may be gone since the walk
    /// found it, or the inotify watch limit refused it, which is recorded in `refused` and reported
    /// once per pass through [`publish`](Self::publish) rather than once per directory.
    pub(super) fn register(&mut self, registry: &mut impl DirRegistry, dir: PathBuf) {
        match registry.watch_dir(&dir) {
            Ok(()) => {
                self.refused.remove(&dir);
                self.watched.insert(dir);
            }
            Err(e) if crate::watch_health::is_watch_limit(&e) => {
                debug!(path = %dir.display(), "inotify watch limit reached; directory not watched");
                self.refused.insert(dir);
            }
            Err(e) => warn!(path = %dir.display(), error = %e, "inotify watch registration failed"),
        }
    }

    /// Publish the watches held and the directories refused to `health`.
    pub(super) fn publish(&self, health: &WatchHealth) {
        health.record(self.watched.len(), self.refused.len());
    }
}
