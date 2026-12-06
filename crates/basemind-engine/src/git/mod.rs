//! Thin gitoxide wrapper.
//!
//! Everything that touches `gix` lives in this module. The rest of the crate sees plain
//! `String` / `PathBuf` / small structs so we can swap the underlying git library later
//! without rewriting half of the codebase.

mod changes;
mod commit;
pub use changes::RevFileChange;
pub use commit::TouchingSpan;
#[cfg(test)]
pub(crate) use commit::{FILE_LISTINGS, TOUCHING_TESTS};
mod diff;
mod eol_config;
mod export;
mod git_form;
mod provider;
#[cfg(test)]
mod provider_tests;
mod remote;
mod signature;
mod stats;
mod status;
mod status_cache;
mod tracked;
mod worktree;
use commit::{build_commit_info, commit_files, decode_path};
pub use diff::{DIFF_SIDE_MAX_BYTES, FileDiff};
pub use provider::{BlameOpts, GitProvider, TreeEntry};
pub use remote::{normalize_remote_url, path_scope_key, scope_key};
pub use stats::FileStat;
pub use tracked::TrackedFiles;
pub use worktree::{BranchInfo, WorktreeInfo};

use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum GitError {
    #[error("not inside a git repository (starting from {0})")]
    NotARepo(PathBuf),
    #[error("git discover error: {0}")]
    Discover(String),
    #[error("rev parse failed for {rev}: {msg}")]
    RevParse { rev: String, msg: String },
    #[error("git error reading {what}: {msg}")]
    Read { what: String, msg: String },
    /// Blame refused: the file exceeds the configured byte/line cap. Tunable via
    /// `BASEMIND_BLAME_MAX_BYTES` (default 1 MiB) and `BASEMIND_BLAME_MAX_LINES` (default 5 000).
    #[error("blame skipped: {path} is too large ({bytes} bytes, {lines} lines)")]
    BlameTooLarge {
        path: crate::path::RelPath,
        bytes: u64,
        lines: u64,
    },
    /// A working-tree read was asked for a path that leaves the repository.
    #[error("{0} is outside this repository")]
    OutsideRepo(crate::path::RelPath),
    /// A working-tree file could not be converted to the form git stores for it: a filter driver
    /// failed, or the line-ending or attribute configuration could not be read.
    #[error("cannot convert the working-tree file {path} to its git form: {msg}")]
    Convert { path: crate::path::RelPath, msg: String },
    /// The operation needs a work tree and this repository is bare: there is no index, no checkout
    /// and nothing untracked to report. An unavailable result, not a fault of the repository.
    #[error("{operation} is unavailable for a bare repository: it has no work tree")]
    NoWorkTree { operation: &'static str },
    #[error("git error: {0}")]
    Other(String),
}

/// Thread-safe wrapper around a gix repository.
///
/// `gix::Repository` is `!Sync` (it has interior `RefCell`s for object/index caches). gix
/// expects each thread to own its own `Repository`, obtained via `.to_thread_local()` on a
/// `ThreadSafeRepository`. We hold the thread-safe form here and freshen a per-call
/// `Repository` inside each method — that lets us pass `&Repo` across rayon thread
/// boundaries without `Send`/`Sync` errors.
pub struct Repo {
    inner: gix::ThreadSafeRepository,
    /// The work tree root; for a bare repository, the repository directory itself (see
    /// [`Repo::has_work_tree`]), so every path derived from it stays inside the repository.
    workdir: PathBuf,
    /// Whether `workdir` is a real work tree. False for a bare repository.
    has_work_tree: bool,
    /// The path [`Repo::discover`] was asked about, canonicalized. Discovery **ascends**, so this is
    /// `workdir` for a checkout root and a strict descendant of it for any subdirectory. Recorded so
    /// consumers whose cost scales with the whole repository — the git-history build above all — can
    /// tell "the caller IS this repo" from "the caller inherited an ancestor repo" without
    /// re-running (or changing) discovery. See [`Repo::origin_is_workdir`].
    origin: PathBuf,
    /// The clone's `shallow` file, in the common git directory so every worktree reads the same one.
    /// [`Repo::is_shallow`] looks at it on every call: `git fetch --unshallow` deletes it while a
    /// daemon holds this `Repo`.
    shallow_file: PathBuf,
    /// The working-tree status last computed, served until the index, `HEAD` or the watcher says
    /// otherwise.
    status_cache: status_cache::StatusCache,
}

#[derive(Debug, Default, Clone)]
pub struct WorkingTreeStatus {
    pub staged_added: Vec<crate::path::RelPath>,
    pub staged_modified: Vec<crate::path::RelPath>,
    pub staged_deleted: Vec<crate::path::RelPath>,
    pub modified: Vec<crate::path::RelPath>,
    pub untracked: Vec<crate::path::RelPath>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Added => "added",
            ChangeKind::Modified => "modified",
            ChangeKind::Deleted => "deleted",
            ChangeKind::Renamed => "renamed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CommitInfo {
    pub sha: String,
    pub short_sha: String,
    pub summary: String,
    pub author: String,
    /// Author email (`user@host`), empty when the commit has none. Like `author`, decoded by the
    /// commit's `encoding` header when it is not UTF-8.
    pub author_email: String,
    pub author_time_unix: i64,
    /// Full commit message body (everything after the summary line), empty for summary-only
    /// commits. Carried for git-history full-text search; not persisted in `CommitMeta`.
    pub body: String,
    /// Files this commit changed against every parent the clone holds: for a merge, only the files
    /// that differ from each parent, as `git log --cc` lists them (a file taken unchanged from one
    /// branch was changed by that branch's own commits). A root commit, or a shallow clone's boundary
    /// commit, lists every file it holds as added. Empty when `include_files = false` was used.
    pub files: Vec<(crate::path::RelPath, ChangeKind)>,
    /// The path this commit renamed the file named by the walk to, set only by a path-scoped walk
    /// (`touching_span`) when the commit also has the file's previous name. `None` for a commit
    /// that did not rename the file, and for an answer from the git-history index, whose stored
    /// commit metadata does not carry it; symbol history detects a rename at the boundary on
    /// demand instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<crate::path::RelPath>,
}

/// One contiguous diff hunk between two file revisions. Line counts are 1-based.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Hunk {
    pub kind: HunkKind,
    pub old_line_start: u32,
    pub old_line_count: u32,
    pub new_line_start: u32,
    pub new_line_count: u32,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HunkKind {
    Added,
    Removed,
    Modified,
}

impl HunkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            HunkKind::Added => "added",
            HunkKind::Removed => "removed",
            HunkKind::Modified => "modified",
        }
    }
}

/// A single blame hunk: a run of consecutive lines all introduced by one commit.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BlameHunk {
    pub commit_sha: String,
    pub short_sha: String,
    /// 1-based line where the hunk starts in the blamed file.
    pub start_line: u32,
    /// Number of lines covered by this hunk (>= 1).
    pub len: u32,
    /// 1-based line where the hunk starts in the source commit (before any renames/offsets).
    pub source_start_line: u32,
    pub author: String,
    pub author_time_unix: i64,
    pub summary: String,
    /// Set when the file was renamed at `commit_sha` — name in the commit's tree.
    pub source_path: Option<crate::path::RelPath>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BlameResult {
    pub path: crate::path::RelPath,
    pub suspect_sha: String,
    pub hunks: Vec<BlameHunk>,
    /// Set when blame was cut short — currently only fires for shallow clones where gix
    /// hits its "could not find existing iterator over a tree" error walking past the
    /// shallow boundary. Hunks contain whatever was resolvable before the cut. `String`
    /// (not `&'static str`) because this struct is round-tripped through the on-disk
    /// blame cache via serde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RepoInfo {
    pub workdir: PathBuf,
    pub head_sha: Option<String>,
    pub head_short_sha: Option<String>,
    pub branch: Option<String>,
}

/// Resolve a (possibly relative) git plumbing path against `workdir` and canonicalize it, so
/// comparisons (git-dir vs common-dir) are robust to relative storage and the macOS
/// `/tmp`→`/private/tmp` symlink. Falls back to the un-canonicalized absolute path when the target
/// does not exist on disk.
fn anchor_git_path(workdir: &Path, path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workdir.join(path)
    };
    abs.canonicalize().unwrap_or(abs)
}

/// Canonicalize when the path exists, else keep it as-is. Comparisons between a caller-supplied root
/// and a gix-reported workdir need this on macOS, where `/tmp` is a symlink to `/private/tmp`.
fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Byte cap for gix's per-`Repository` delta-base (pack) cache, overridable with
/// `BASEMIND_GIT_DELTA_CACHE_BYTES` (`0` disables the cache entirely).
///
/// gix's default when `core.deltaBaseCacheLimit` is unset is a `StaticLinkedList<64>` capped at
/// **96 MiB** — and that is *per thread-local `Repository`*, i.e. per rayon worker during a
/// git-history build. On a 32-core host that is ~3 GiB of decoded delta bases nothing in basemind
/// accounts for. Setting the key switches gix to a byte-capped LRU (`MemoryCappedHashmap`) at this
/// size, so the same host tops out near 256 MiB. 8 MiB comfortably holds a source-tree delta chain
/// (chains are ≲50 deep and the bases are source blobs); the cost of undersizing it is re-decoding,
/// not wrong answers.
pub const DELTA_BASE_CACHE_BYTES: usize = 8 * 1024 * 1024;

fn delta_base_cache_bytes() -> usize {
    crate::config::engine::with(|config| config.git.delta_cache_bytes)
}

/// Open options carrying basemind's resource bounds, applied to every repository we open at either
/// trust level. Only the caches are touched: discovery, trust and permissions keep gix's defaults,
/// so this changes what a repository *costs*, never what it *resolves to*.
/// `extra` adds further CLI-precedence overrides (the end-of-line spellings of [`eol_config`]).
fn bounded_open_options(extra: &[String]) -> impl FnOnce(gix::open::Options, gix::sec::Trust) -> gix::open::Options {
    let mut overrides = vec![format!("core.deltaBaseCacheLimit={}", delta_base_cache_bytes())];
    overrides.extend_from_slice(extra);
    // ~keep CLI precedence, not API: an API override sits with the globals and a repository-local
    // ~keep `core.deltaBaseCacheLimit` would outrank it, which would let an untrusted checkout raise
    // ~keep the bound we set for our own protection.
    move |options, _trust| options.cli_overrides(overrides)
}

fn discover_with(start: &Path, extra: &[String]) -> Result<gix::ThreadSafeRepository, GitError> {
    gix::ThreadSafeRepository::discover_opts(
        start,
        gix::discover::upwards::Options::default(),
        bounded_open_options(extra),
    )
    .map_err(|_| GitError::NotARepo(start.to_path_buf()))
}

impl Repo {
    /// Walk up from `start` looking for `.git`. Returns `NotARepo` if discovery fails.
    ///
    /// Ascent is deliberate and load-bearing (`config::discover_root_with_basemind` relies on it to
    /// lift a command run from a subdirectory to the repository root). Callers whose work scales
    /// with the whole repository must therefore consult [`Repo::origin_is_workdir`] rather than
    /// assume `start` is the repository.
    pub fn discover(start: &Path) -> Result<Self, GitError> {
        let mut inner = discover_with(start, &[])?;
        let local = inner.to_thread_local();
        let config = local.config_snapshot();
        let eol = eol_config::overrides(|key| config.string(key).map(|value| value.to_string()));
        if !eol.is_empty() {
            inner = discover_with(start, &eol)?;
        }
        Ok(Self::from_discovered(inner, canonical(start)))
    }

    /// Open the bare repository at `path` (a `*.git` directory or a `--mirror` clone). Unlike
    /// [`Repo::discover`] it does not ascend: `path` is the repository. History, blame, tree
    /// listing and revision diffs work; operations that need a work tree answer
    /// [`GitError::NoWorkTree`].
    pub fn open_bare(path: &Path) -> Result<Self, GitError> {
        let trust = gix::sec::Trust::from_path_ownership(path).unwrap_or(gix::sec::Trust::Reduced);
        let options = bounded_open_options(&[])(gix::open::Options::default_for_level(trust), trust);
        let inner =
            gix::ThreadSafeRepository::open_opts(path, options).map_err(|_| GitError::NotARepo(path.to_path_buf()))?;
        if inner.work_dir().is_some() {
            return Err(GitError::Other(format!(
                "{} is not a bare repository; use Repo::discover",
                path.display()
            )));
        }
        Ok(Self::from_discovered(inner, canonical(path)))
    }

    /// Wrap a repository the caller already opened, bare or not. `origin` is the work tree (or the
    /// repository directory when bare). The repository keeps the caller's open options, so the
    /// resource bounds of [`Repo::discover`] apply only if the caller set them.
    pub fn from_gix(inner: gix::ThreadSafeRepository) -> Self {
        let origin = inner
            .work_dir()
            .map_or_else(|| inner.git_dir().to_path_buf(), Path::to_path_buf);
        Self::from_discovered(inner, canonical(&origin))
    }

    fn from_discovered(inner: gix::ThreadSafeRepository, origin: PathBuf) -> Self {
        let local = inner.to_thread_local();
        let has_work_tree = inner.work_dir().is_some();
        let workdir = inner
            .work_dir()
            .map_or_else(|| canonical(inner.git_dir()), Path::to_path_buf);
        let shallow_file = local
            .shallow_file()
            .unwrap_or_else(|_| local.common_dir().join("shallow"));
        Self {
            inner,
            workdir,
            has_work_tree,
            origin,
            shallow_file,
            status_cache: status_cache::StatusCache::default(),
        }
    }

    /// True when this repository has a work tree; false for a bare repository, where
    /// [`Repo::workdir`] is the repository directory and the status operations are unavailable.
    pub fn has_work_tree(&self) -> bool {
        self.has_work_tree
    }

    pub(crate) fn require_work_tree(&self, operation: &'static str) -> Result<(), GitError> {
        if self.has_work_tree {
            Ok(())
        } else {
            Err(GitError::NoWorkTree { operation })
        }
    }

    /// The work tree root; for a bare repository, the repository directory
    /// (see [`Repo::has_work_tree`]).
    pub fn workdir(&self) -> &Path {
        &self.workdir
    }

    /// The path discovery started from — the workspace root, for every basemind caller.
    pub fn origin(&self) -> &Path {
        &self.origin
    }

    /// True when discovery did **not** have to ascend: the path the caller asked about IS this
    /// repository's working directory.
    ///
    /// False means the caller's directory carries no `.git` of its own and inherited an ancestor
    /// repository. That is a perfectly good answer for "what revision is this file at" but a
    /// catastrophic one for anything sized by the repository: a subdirectory workspace of a monorepo
    /// would index — and drive gix's pack decoding over — the entire monorepo's object database
    /// (issue #62, where a 4.4k-file subdirectory inherited 101 655 objects / 275 MiB of packs).
    pub fn origin_is_workdir(&self) -> bool {
        self.workdir == self.origin || canonical(&self.workdir) == self.origin
    }

    /// The working directory of the **main** worktree for this repository.
    ///
    /// For a normal checkout or the main worktree this is just [`Self::workdir`]. For a *linked*
    /// worktree (`git worktree add`, where `.git` is a file pointing at
    /// `<main>/.git/worktrees/<name>`) this resolves back to `<main>` — the directory that owns the
    /// shared object store. basemind uses this to place the content-addressed blob cache in ONE
    /// location shared by every worktree of the same clone, so byte-identical files are extracted +
    /// embedded once rather than once per worktree.
    ///
    /// `gix`'s `common_dir()` returns the main `.git` directory even from a linked worktree; the
    /// main worktree root is its parent. The path may be stored relative in git's plumbing, so it is
    /// anchored on this worktree and canonicalized. Falls back to this worktree's own workdir if the
    /// common dir has no parent (defensive — should not happen for a non-bare repo).
    pub fn main_worktree_root(&self) -> PathBuf {
        let common_abs = anchor_git_path(&self.workdir, self.local().common_dir());
        common_abs
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.workdir.clone())
    }

    /// True when this repository is a **linked** worktree (created by `git worktree add`), i.e. its
    /// per-worktree git dir (`<main>/.git/worktrees/<name>`) differs from the shared common dir
    /// (`<main>/.git`). The main worktree and a plain checkout return `false`. Used to decide whether
    /// to share the blob cache with the main worktree.
    pub fn is_linked_worktree(&self) -> bool {
        let local = self.local();
        anchor_git_path(&self.workdir, local.git_dir()) != anchor_git_path(&self.workdir, local.common_dir())
    }

    /// True when this clone has ANY linked worktree registered (`<common_dir>/worktrees/` is
    /// non-empty), observable identically from the main worktree or any linked one. basemind uses
    /// this to disable auto-GC of the shared blob cache: a sweep from any single worktree only sees
    /// its own references and could reap blobs a sibling still needs. The dedup win doesn't depend on
    /// GC (it only reclaims orphaned disk); a worktree-spanning GC is a follow-up.
    pub fn has_linked_worktrees(&self) -> bool {
        let common = anchor_git_path(&self.workdir, self.local().common_dir());
        std::fs::read_dir(common.join("worktrees"))
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false)
    }

    /// True when the underlying clone is shallow (its `shallow` file lists boundary commits). History
    /// walks may terminate at the shallow boundary; MCP tools mark responses as `truncated` instead
    /// of erroring. Read afresh on every call, so a clone unshallowed or deepened while this `Repo`
    /// is held answers as it now is.
    pub fn is_shallow(&self) -> bool {
        std::fs::metadata(&self.shallow_file).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    }

    /// The clone's `shallow` file: the boundary commits whose parents it lacks, empty when it is
    /// not shallow. A fetch that deepens the clone changes it, wherever the oldest commit sits.
    pub fn shallow_boundary(&self) -> Vec<u8> {
        std::fs::read(&self.shallow_file).unwrap_or_default()
    }

    /// True when the commit `sha` names has a parent this clone holds. False for a root commit, for
    /// a shallow clone's boundary commit, and for a `sha` that is not a commit here.
    pub fn has_readable_parent(&self, sha: &str) -> bool {
        let local = self.local();
        let Ok(id) = local.rev_parse_single(sha) else {
            return false;
        };
        local.find_commit(id.detach()).is_ok_and(|commit| {
            commit
                .parent_ids()
                .any(|parent| local.find_commit(parent.detach()).is_ok())
        })
    }

    /// Borrow a per-thread `Repository` view of the wrapped thread-safe repo.
    pub fn local(&self) -> gix::Repository {
        self.inner.to_thread_local()
    }

    /// Decode a run of commits through ONE thread-local `Repository`, preserving input order.
    ///
    /// [`Repo::commit_record`] takes `self.local()` per call, which the git-history rebuild used to
    /// invoke once per commit — a fresh odb handle, and with it a fresh delta-base cache, for every
    /// one of a monorepo's 200k commits. That guarantees a 0% cache hit rate on exactly the workload
    /// the cache exists for, and churns an allocation per commit. Batching lets the cache live long
    /// enough to pay for itself and caps concurrent handles at one per rayon worker.
    pub fn commit_records(&self, shas: &[&str]) -> Vec<Option<CommitInfo>> {
        let local = self.local();
        shas.iter()
            .map(|sha| {
                let id = local.rev_parse_single(*sha).ok()?.detach();
                build_commit_info(&local, id, true)
            })
            .collect()
    }

    /// Resolve any rev-spec (HEAD, branch name, partial sha, HEAD~3) to a 40-hex sha.
    pub fn resolve_rev(&self, rev: &str) -> Result<String, GitError> {
        let local = self.local();
        let id = local.rev_parse_single(rev).map_err(|e| GitError::RevParse {
            rev: rev.to_string(),
            msg: e.to_string(),
        })?;
        Ok(id.to_string())
    }

    /// List forward-slash relative paths of every blob recorded in the staging index.
    pub fn list_paths_staged(&self) -> Result<Vec<String>, GitError> {
        let local = self.local();
        let index = local.index().map_err(|e| GitError::Read {
            what: "git index".to_string(),
            msg: e.to_string(),
        })?;
        let mut out = Vec::with_capacity(index.entries().len());
        for entry in index.entries() {
            let path = entry.path(&index);
            if let Ok(s) = std::str::from_utf8(path) {
                out.push(s.to_string());
            }
        }
        Ok(out)
    }

    /// List forward-slash relative paths of every blob in the tree at `rev_sha`.
    pub fn list_paths_rev(&self, rev_sha: &str) -> Result<Vec<String>, GitError> {
        let local = self.local();
        let tree = resolve_tree(&local, rev_sha)?;
        let recorder = tree.traverse().breadthfirst.files().map_err(|e| GitError::Read {
            what: format!("tree {rev_sha}"),
            msg: e.to_string(),
        })?;
        let mut out = Vec::with_capacity(recorder.len());
        for entry in recorder {
            if !entry.mode.is_blob_or_symlink() {
                continue;
            }
            if let Ok(s) = std::str::from_utf8(&entry.filepath) {
                out.push(s.to_string());
            }
        }
        Ok(out)
    }

    /// Return the worktree-relative roots of every submodule declared in `.gitmodules`.
    /// Paths use forward slashes; the list is empty when `.gitmodules` is absent, malformed,
    /// or has no entries. Errors from gix are downgraded to an empty list — submodule
    /// awareness is a hint to the scanner, not a hard requirement.
    pub fn submodule_paths(&self) -> Vec<crate::path::RelPath> {
        let local = self.local();
        let iter = match local.submodules() {
            Ok(Some(it)) => it,
            _ => return Vec::new(),
        };
        let mut out = Vec::new();
        for sm in iter {
            let path = match sm.path() {
                Ok(path) => crate::path::RelPath::from(<gix::bstr::BString as AsRef<[u8]>>::as_ref(&path)),
                Err(_) => continue,
            };
            if !path.is_empty() {
                out.push(path);
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Read the staged blob content for `rel` (forward-slash). `None` = not in the index.
    pub fn read_blob_staged(&self, rel: &str) -> Result<Option<Vec<u8>>, GitError> {
        let local = self.local();
        let index = local.index().map_err(|e| GitError::Read {
            what: "git index".to_string(),
            msg: e.to_string(),
        })?;
        let Some(entry) = staged_entry(&index, rel) else {
            return Ok(None);
        };
        let object = local.find_object(entry.id).map_err(|e| GitError::Read {
            what: format!("blob {rel}"),
            msg: e.to_string(),
        })?;
        Ok(Some(object.data.clone()))
    }

    /// Sizes of the staged blobs of `rels` (forward-slash), read from object headers so no blob body
    /// is inflated: the blob [`Repo::read_blob_staged`] reads, a conflicted path's first stage. A
    /// path the index does not list, or whose object is missing, is left out.
    pub fn staged_blob_sizes<'a>(&self, rels: impl IntoIterator<Item = &'a str>) -> Result<Vec<u64>, GitError> {
        let local = self.local();
        let index = local.index().map_err(|e| GitError::Read {
            what: "git index".to_string(),
            msg: e.to_string(),
        })?;
        Ok(rels
            .into_iter()
            .filter_map(|rel| staged_entry(&index, rel))
            .filter_map(|entry| local.find_header(entry.id).ok())
            .map(|header| header.size())
            .collect())
    }

    /// Sizes of the blobs of `rels` at `rev_sha`, read from object headers so no blob body is
    /// inflated. A path absent at that rev, or whose object is missing, is left out.
    pub fn rev_blob_sizes<'a>(
        &self,
        rev_sha: &str,
        rels: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<u64>, GitError> {
        let local = self.local();
        let tree = resolve_tree(&local, rev_sha)?;
        Ok(rels
            .into_iter()
            .filter_map(|rel| tree.lookup_entry_by_path(rel).ok().flatten())
            .filter_map(|entry| local.find_header(entry.object_id()).ok())
            .map(|header| header.size())
            .collect())
    }

    /// Read the blob content for `rel` at `rev_sha`. `None` = path doesn't exist at that rev.
    pub fn read_blob_at_rev(&self, rev_sha: &str, rel: impl AsRef<Path>) -> Result<Option<Vec<u8>>, GitError> {
        Ok(self.read_blob_at_rev_with_oid(rev_sha, rel)?.map(|(bytes, _)| bytes))
    }

    /// Like `read_blob_at_rev` but also returns the blob's git OID. Callers caching parsed
    /// outlines key on `(oid, lang)` to skip re-parsing identical blobs across commits.
    pub fn read_blob_at_rev_with_oid(
        &self,
        rev_sha: &str,
        rel: impl AsRef<Path>,
    ) -> Result<Option<(Vec<u8>, gix::ObjectId)>, GitError> {
        let local = self.local();
        let tree = resolve_tree(&local, rev_sha)?;
        let rel_ref = rel.as_ref();
        let rel_display = rel_ref.display();
        let entry = match tree.lookup_entry_by_path(rel_ref).map_err(|e| GitError::Read {
            what: format!("{rev_sha}:{rel_display}"),
            msg: e.to_string(),
        })? {
            Some(e) => e,
            None => return Ok(None),
        };
        let oid = entry.object_id();
        let object = entry.object().map_err(|e| GitError::Read {
            what: format!("{rev_sha}:{rel_display}"),
            msg: e.to_string(),
        })?;
        let blob = object.try_into_blob().map_err(|e| GitError::Read {
            what: format!("{rev_sha}:{rel_display}"),
            msg: format!("not a blob: {e}"),
        })?;
        Ok(Some((blob.data.clone(), oid)))
    }

    /// Porcelain-style status: bucketed by stage vs working tree, including untracked files.
    /// An untracked directory is one entry or one per file, as `status.showUntrackedFiles` says.
    pub fn status_porcelain(&self) -> Result<WorkingTreeStatus, GitError> {
        self.require_work_tree("the working-tree status")?;
        self.cached_status(status_cache::Listing::Porcelain, None)
    }

    /// [`status_porcelain`](Self::status_porcelain) with every untracked file listed on its own,
    /// whatever the configuration collapses: the form a status narrowed to a directory needs, since
    /// a collapsed entry for an ancestor says nothing about the paths under it.
    pub fn status_per_file(&self) -> Result<WorkingTreeStatus, GitError> {
        self.require_work_tree("the working-tree status")?;
        self.cached_status(status_cache::Listing::PerFile, Some(gix::status::UntrackedFiles::Files))
    }

    /// Forgets the cached working-tree statuses. The file watcher calls it for each batch of
    /// edits, which the index and `HEAD` do not show until something stages or commits them.
    pub fn invalidate_status(&self) {
        self.status_cache.invalidate();
    }

    /// How many working-tree statuses were computed rather than served from the cache.
    pub fn status_computations(&self) -> u64 {
        self.status_cache.computations()
    }

    fn cached_status(
        &self,
        listing: status_cache::Listing,
        untracked: Option<gix::status::UntrackedFiles>,
    ) -> Result<WorkingTreeStatus, GitError> {
        let local = self.local();
        self.status_cache
            .get_or_compute(&local, listing, || Self::status_listing(&local, untracked))
    }

    fn status_listing(
        local: &gix::Repository,
        untracked: Option<gix::status::UntrackedFiles>,
    ) -> Result<WorkingTreeStatus, GitError> {
        let mut out = WorkingTreeStatus::default();

        let platform = status::platform(local, "status")?;
        let platform = match untracked {
            Some(untracked) => platform.untracked_files(untracked),
            None => platform,
        };
        let iter = platform.into_iter(None).map_err(|e| GitError::Read {
            what: "status".to_string(),
            msg: e.to_string(),
        })?;
        for item in iter {
            let item = match item {
                Ok(i) => i,
                Err(_) => continue,
            };
            classify_status_item(&item, &mut out);
        }
        Ok(out)
    }

    /// Recent commits across the repo, newest first.
    pub fn log_paths(&self, max_commits: usize, include_files: bool) -> Result<Vec<CommitInfo>, GitError> {
        self.log_paths_at(&self.head_hex()?, max_commits, include_files)
    }

    /// Recent commits that touch `rel`, newest first.
    ///
    /// History is by exact path and **stops at renames** — a commit that renamed the file
    /// into `rel` is included, but older commits under the file's former name are not. This
    /// differs from [`Repo::blame_file`], which follows renames. Pass the pre-rename path
    /// explicitly to see the earlier history.
    pub fn log_for_path(&self, rel: impl AsRef<Path>, max_commits: usize) -> Result<Vec<CommitInfo>, GitError> {
        self.log_for_path_at(&self.head_hex()?, rel, max_commits)
    }

    /// The current HEAD as 40-char hex.
    fn head_hex(&self) -> Result<String, GitError> {
        let local = self.local();
        let id = local.head_id().map_err(|e| GitError::Read {
            what: "HEAD".to_string(),
            msg: e.to_string(),
        })?;
        Ok(id.to_string())
    }

    /// Blame the given file at the given suspect rev, optionally clamped to a 1-based
    /// inclusive line range. Returns one [`BlameHunk`] per consecutive run of lines that
    /// share a source commit. Author info is fetched once per unique commit to keep cost
    /// linear in the number of distinct commits, not in the number of hunks.
    pub fn blame_file(
        &self,
        suspect_sha: &str,
        path: &crate::path::RelPath,
        line_range: Option<(u32, u32)>,
    ) -> Result<BlameResult, GitError> {
        use gix::bstr::BStr;

        let local = self.local();

        let (size_bytes, line_count) = blob_size_and_line_count(&local, suspect_sha, path).unwrap_or((0, 0));
        let (max_bytes, max_lines) =
            crate::config::engine::with(|config| (config.git.blame_max_bytes, config.git.blame_max_lines));
        if size_bytes > max_bytes || line_count > max_lines {
            return Err(GitError::BlameTooLarge {
                path: path.clone(),
                bytes: size_bytes,
                lines: line_count,
            });
        }

        let suspect = local
            .rev_parse_single(suspect_sha)
            .map_err(|e| GitError::RevParse {
                rev: suspect_sha.to_string(),
                msg: e.to_string(),
            })?
            .detach();

        let mut options = gix::repository::blame_file::Options {
            diff_algorithm: Some(gix::diff::blob::Algorithm::Histogram),
            ranges: gix::blame::BlameRanges::default(),
            since: None,
            rewrites: Some(gix::diff::Rewrites::default()),
        };
        if let Some((lo, hi)) = line_range {
            options.ranges = gix::blame::BlameRanges::from_one_based_inclusive_range(lo..=hi)
                .map_err(|e| GitError::Other(format!("invalid blame range {lo}..={hi}: {e}")))?;
        }

        let outcome = match local.blame_file(BStr::new(path.as_bytes()), suspect, options) {
            Ok(o) => o,
            Err(e) => {
                if self.is_shallow() && looks_like_shallow_blame_error(&e) {
                    return Ok(BlameResult {
                        path: path.clone(),
                        suspect_sha: suspect_sha.to_string(),
                        hunks: Vec::new(),
                        truncated_reason: Some("shallow_clone".to_string()),
                    });
                }
                return Err(GitError::Read {
                    what: format!("blame {suspect_sha}:{path}"),
                    msg: e.to_string(),
                });
            }
        };

        let mut author_cache: ahash::AHashMap<gix::ObjectId, (String, i64, String)> = ahash::AHashMap::new();
        let mut hunks = Vec::with_capacity(outcome.entries.len());
        for entry in &outcome.entries {
            let (author, time, summary) = author_cache
                .entry(entry.commit_id)
                .or_insert_with(|| {
                    let commit = match local.find_commit(entry.commit_id) {
                        Ok(c) => c,
                        Err(_) => return ("?".to_string(), 0, String::new()),
                    };
                    let author = commit
                        .author()
                        .ok()
                        .map(|a| signature::author_text(&commit, &a).0)
                        .unwrap_or_else(|| "?".to_string());
                    let time = commit
                        .author()
                        .ok()
                        .and_then(|a| a.time().ok())
                        .map(|t| t.seconds)
                        .unwrap_or(0);
                    let summary = commit
                        .message()
                        .ok()
                        .map(|m| m.summary().to_string())
                        .unwrap_or_default();
                    (author, time, summary)
                })
                .clone();
            let sha = entry.commit_id.to_string();
            let short_sha = sha[..7.min(sha.len())].to_string();
            let source_path = entry
                .source_file_name
                .as_ref()
                .map(|b| crate::path::RelPath::from(b.as_slice()));
            hunks.push(BlameHunk {
                commit_sha: sha,
                short_sha,
                start_line: entry.start_in_blamed_file + 1,
                len: entry.len.get(),
                source_start_line: entry.start_in_source_file + 1,
                author,
                author_time_unix: time,
                summary,
                source_path,
            });
        }
        hunks.sort_by_key(|h| h.start_line);

        Ok(BlameResult {
            path: path.clone(),
            suspect_sha: suspect_sha.to_string(),
            hunks,
            truncated_reason: None,
        })
    }

    /// Diff the commit at `commit_sha` against its first parent. Returns the per-file
    /// (path, change-kind) list. **No caching** — call through `GitCache::commit_files`
    /// in hot paths. Public so the cache layer can drive it.
    pub fn commit_files_uncached(&self, commit_sha: &str) -> Result<Vec<(crate::path::RelPath, ChangeKind)>, GitError> {
        let local = self.local();
        let id = local
            .rev_parse_single(commit_sha)
            .map_err(|e| GitError::RevParse {
                rev: commit_sha.to_string(),
                msg: e.to_string(),
            })?
            .detach();
        Ok(commit_files(&local, id).unwrap_or_default())
    }

    /// The path `rel` had before `commit_sha` renamed it, or `None` when that commit did not
    /// rename it into `rel`. The parent comparison is the rename-aware tree diff, so this is what
    /// symbol history follows back across a file rename; an ordinary change costs one tree-entry
    /// lookup and no diff.
    pub fn renamed_from(
        &self,
        commit_sha: &str,
        rel: &crate::path::RelPath,
    ) -> Result<Option<crate::path::RelPath>, GitError> {
        let local = self.local();
        let Some(id) = local.rev_parse_single(commit_sha).ok().map(|id| id.detach()) else {
            return Err(GitError::RevParse {
                rev: commit_sha.to_string(),
                msg: "does not resolve to a commit".to_string(),
            });
        };
        Ok(commit::renamed_from(&local, id, rel.as_bytes()))
    }

    /// Repo overview: workdir, HEAD sha (short + long), and branch name. Safe on an unborn
    /// HEAD (fresh `git init`, no commit): `head_sha` is `None` while `branch` still resolves.
    /// Staged status is intentionally omitted — this is a cheap identity snapshot; use
    /// `working_tree_status` for index/worktree state (correct even before the first commit).
    pub fn info(&self) -> Result<RepoInfo, GitError> {
        let local = self.local();
        let head_id = local.head_id().ok();
        let head_sha = head_id.as_ref().map(|id| id.to_string());
        let head_short_sha = head_sha.as_ref().map(|s| s[..7.min(s.len())].to_string());
        let branch = local
            .head_name()
            .ok()
            .flatten()
            .and_then(|n| std::str::from_utf8(n.shorten()).ok().map(|s| s.to_string()));
        Ok(RepoInfo {
            workdir: self.workdir.clone(),
            head_sha,
            head_short_sha,
            branch,
        })
    }
}

/// Default blame size cap in bytes (1 MiB) — protects against vendored bundles + lockfiles.
pub const BLAME_DEFAULT_MAX_BYTES: u64 = 1 << 20;
/// Default blame line cap (5 000) — protects against generated single-line monsters that
/// pass the byte cap.
pub const BLAME_DEFAULT_MAX_LINES: u64 = 5_000;

/// Read the suspect-rev blob and compute `(bytes, lines)` for the size-cap pre-check.
/// Failure is non-fatal — we return `None` and let the blame call fail with its own error.
fn blob_size_and_line_count(local: &gix::Repository, rev: &str, path: &crate::path::RelPath) -> Option<(u64, u64)> {
    let id = local.rev_parse_single(rev).ok()?.detach();
    let tree = local.find_commit(id).ok()?.tree().ok()?;
    let entry = tree.lookup_entry_by_path(path).ok()??;
    let obj = entry.object().ok()?;
    if obj.kind != gix::object::Kind::Blob {
        return None;
    }
    let data = &obj.data;
    let bytes = data.len() as u64;
    let nls = memchr::memchr_iter(b'\n', data).count() as u64;
    let lines = if bytes == 0 {
        0
    } else if data.last() == Some(&b'\n') {
        nls
    } else {
        nls + 1
    };
    Some((bytes, lines))
}

/// The index entry of `rel` (forward-slash) a staged read takes: its first stage, which is stage 0,
/// or for a conflicted path the lowest stage it has (1, the merge base, when there is one). The
/// index sorts a path's entries by stage.
fn staged_entry<'i>(index: &'i gix::index::State, rel: &str) -> Option<&'i gix::index::Entry> {
    let stages = index.entry_range(gix::bstr::BStr::new(rel))?;
    index.entries().get(stages.start)
}

/// Heuristic match for gix's shallow-related blame failures. The exact wording lives in
/// gix internals and could change between versions; we match on the symptom phrase rather
/// than a typed error to stay resilient across point releases.
fn looks_like_shallow_blame_error<E: std::fmt::Display>(err: &E) -> bool {
    let msg = err.to_string();
    msg.contains("Could not find existing iterator over a tree")
        || msg.contains("Could not find commit")
        || msg.contains("shallow")
}

/// The tree `rev_sha` names, through any annotated tag or commit on the way.
fn resolve_tree<'r>(local: &'r gix::Repository, rev_sha: &str) -> Result<gix::Tree<'r>, GitError> {
    let object = local
        .rev_parse_single(rev_sha)
        .map_err(|e| GitError::RevParse {
            rev: rev_sha.to_string(),
            msg: e.to_string(),
        })?
        .object()
        .map_err(|e| GitError::Read {
            what: rev_sha.to_string(),
            msg: e.to_string(),
        })?;
    object.peel_to_tree().map_err(|_| GitError::Read {
        what: rev_sha.to_string(),
        msg: "not a commit, tag or tree".to_string(),
    })
}

fn classify_status_item(item: &gix::status::Item, out: &mut WorkingTreeStatus) {
    use gix::status::Item;
    match item {
        Item::IndexWorktree(iw) => classify_index_worktree(iw, out),
        Item::TreeIndex(ti) => classify_tree_index(ti, out),
    }
}

fn classify_index_worktree(item: &gix::status::index_worktree::Item, out: &mut WorkingTreeStatus) {
    use gix::status::index_worktree::Item as I;
    match item {
        I::Modification { rela_path, .. } => {
            out.modified.push(crate::path::RelPath::from(rela_path.as_slice()));
        }
        I::DirectoryContents { entry, .. } => {
            out.untracked
                .push(crate::path::RelPath::from(entry.rela_path.as_slice()));
        }
        I::Rewrite {
            source, dirwalk_entry, ..
        } => {
            out.modified
                .push(crate::path::RelPath::from(dirwalk_entry.rela_path.as_slice()));
            let _ = source;
        }
    }
}

fn classify_tree_index(change: &gix::diff::index::Change, out: &mut WorkingTreeStatus) {
    use gix::diff::index::Change as C;
    match change {
        C::Addition { location, .. } => {
            if let Some(p) = decode_path(location) {
                out.staged_added.push(p);
            }
        }
        C::Deletion { location, .. } => {
            if let Some(p) = decode_path(location) {
                out.staged_deleted.push(p);
            }
        }
        C::Modification { location, .. } => {
            if let Some(p) = decode_path(location) {
                out.staged_modified.push(p);
            }
        }
        C::Rewrite { location, .. } => {
            if let Some(p) = decode_path(location) {
                out.staged_modified.push(p);
            }
        }
    }
}
