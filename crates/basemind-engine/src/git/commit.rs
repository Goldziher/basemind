//! Commit / tree / line-diff helpers extracted from `git/mod.rs` (keeps both files under the
//! 1000-line cap). Everything here still lives behind the `git` module's gix boundary — callers
//! outside `git` see only the typed `Repo` methods and plain structs.
//!
//! Also hosts the typed commit-walk surface the git-history index builds on (`all_commit_shas`,
//! `new_commit_shas`, `commit_record`, `is_ancestor`, `has_commit`) so that `git_history` never
//! touches gix directly.

use super::*;

#[cfg(test)]
thread_local! {
    /// Commits whose changed files [`build_commit_info`] listed on this thread, so a test can tell a
    /// walk that lists files only where it must from one that lists them for every commit it passes.
    pub(crate) static FILE_LISTINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Commits [`Repo::touching_span`] tested against its path on this thread, so a test can tell a
    /// call that the git-history index answered from one that walked the history.
    pub(crate) static TOUCHING_TESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The commits of one span of a newest-first history that changed the entry at one path.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TouchingSpan {
    /// The commits that changed the path, newest first, each with its position in the whole
    /// newest-first history.
    pub commits: Vec<(usize, CommitInfo)>,
    /// The position and sha of the first commit left untested when the span ran out before the
    /// history did and before `take` commits matched; `None` when the walk ended for either of those.
    pub resume: Option<(usize, String)>,
}

pub(super) fn build_commit_info(local: &gix::Repository, id: gix::ObjectId, include_files: bool) -> Option<CommitInfo> {
    #[cfg(test)]
    if include_files {
        FILE_LISTINGS.with(|listed| listed.set(listed.get() + 1));
    }
    let commit = local.find_commit(id).ok()?;
    let sha = id.to_string();
    let short_sha = sha[..7.min(sha.len())].to_string();
    let message = commit.message().ok();
    let summary = message.as_ref().map(|m| m.summary().to_string()).unwrap_or_default();
    let body = message
        .as_ref()
        .and_then(|m| m.body())
        .map(|b| b.to_string())
        .unwrap_or_default();
    let author_ref = commit.author().ok()?;
    let (author, author_email) = super::signature::author_text(&commit, &author_ref);
    let author_time_unix = author_ref.time().ok().map(|t| t.seconds).unwrap_or(0);

    let files = if include_files {
        commit_files(local, id).unwrap_or_default()
    } else {
        Vec::new()
    };
    Some(CommitInfo {
        sha,
        short_sha,
        summary,
        author,
        author_email,
        author_time_unix,
        body,
        files,
    })
}

/// Whether [`build_commit_info`] would list `id`, without building the record: the commit reads and
/// has an author.
fn listable(local: &gix::Repository, id: gix::ObjectId) -> bool {
    local.find_commit(id).is_ok_and(|commit| commit.author().is_ok())
}

/// Diff `commit_id`'s tree against its parent(s) and return (path, change-kind) pairs.
///
/// A merge (including an octopus merge) lists only the files it changed against **every** parent,
/// as `git log --cc` does: a file the merge took unchanged from one branch was changed by that
/// branch's own commits, which the walk lists. Unlike `git log -- <path>`, the walk prunes no side
/// of a merge, so a commit on the side a merge did not keep is still listed. When a file is reported with
/// different statuses against different parents, the higher-severity kind wins (Added > Modified ≈
/// Renamed > Deleted). Only the parents this clone holds are compared against
/// ([`readable_parent_trees`]).
pub(super) fn commit_files(
    local: &gix::Repository,
    commit_id: gix::ObjectId,
) -> Option<Vec<(crate::path::RelPath, ChangeKind)>> {
    commit_files_with_stats(local, commit_id, None)
}

/// [`commit_files`], also pushing onto `stats` the line counts and rename source of each file the
/// first parent this clone holds lists as changed. A merge's list is cut to the files it changed
/// against every parent, so a file only the first parent changed has no stat. A root commit pushes
/// none: every file it holds is added, and counting the lines of a whole tree is not what a
/// per-commit change count means.
pub(super) fn commit_files_with_stats(
    local: &gix::Repository,
    commit_id: gix::ObjectId,
    mut stats: Option<&mut Vec<super::FileStat>>,
) -> Option<Vec<(crate::path::RelPath, ChangeKind)>> {
    let commit = local.find_commit(commit_id).ok()?;
    let tree = commit.tree().ok()?;
    let parents = readable_parent_trees(local, &commit);
    if parents.is_empty() {
        let mut recorder = tree.traverse().breadthfirst.files().ok()?;
        recorder.sort_by(|a, b| a.filepath.cmp(&b.filepath));
        let mut out = Vec::with_capacity(recorder.len());
        // The traversal records every directory on the way to a file; a directory is not a file
        // (as in `classify_tree_change`).
        for e in recorder.into_iter().filter(|e| !e.mode.is_tree()) {
            out.push((crate::path::RelPath::from(e.filepath.as_slice()), ChangeKind::Added));
        }
        return Some(out);
    }

    // Per path: the strongest kind seen so far, how many parents it differs from, and the last
    // parent (by its 1-based count) it was seen against.
    let mut changed: ahash::AHashMap<crate::path::RelPath, (ChangeKind, usize, usize)> = ahash::AHashMap::new();
    let mut compared = 0usize;
    for parent_tree in parents {
        let mut platform = match parent_tree.changes() {
            Ok(p) => p,
            Err(_) => continue,
        };
        compared += 1;
        let _ = platform.for_each_to_obtain_tree(&tree, |change| {
            let mut record = |path, kind| {
                let entry = changed.entry(path).or_insert((kind, 0, 0));
                if change_severity(kind) > change_severity(entry.0) {
                    entry.0 = kind;
                }
                // A path named twice against one parent (a move's source and a new file there)
                // still differs from that parent once.
                if entry.2 != compared {
                    entry.1 += 1;
                    entry.2 = compared;
                }
            };
            if let Some((path, kind)) = classify_tree_change(&change) {
                record(path, kind);
            }
            // A move names its destination as `renamed`; its source is gone from this commit's tree,
            // so it is listed as deleted too. Without it the history of the source's directory
            // missed the commit that moved the last file out of it.
            if let gix::object::tree::diff::Change::Rewrite {
                source_location,
                source_entry_mode,
                copy: false,
                ..
            } = &change
                && !source_entry_mode.is_tree()
                && let Some(source) = decode_path(source_location)
            {
                record(source, ChangeKind::Deleted);
            }
            if compared == 1
                && let Some(sink) = stats.as_deref_mut()
                && let Some(stat) = super::stats::change_stat(local, &change)
            {
                sink.push(stat);
            }
            Ok(gix::object::tree::diff::Action::Continue(()))
        });
    }
    let mut out: Vec<(crate::path::RelPath, ChangeKind)> = changed
        .into_iter()
        .filter(|(_, (_, parents, _))| *parents == compared)
        .map(|(path, (kind, _, _))| (path, kind))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Some(out)
}

/// The trees of `commit`'s parents that this clone holds. A shallow clone lacks the parents of its
/// boundary commits; [`commit_files`] and [`commit_touches_path`] both compare against only the
/// parents held, so a commit with none is a root commit to both (every file in its tree added), as
/// `git log` shows a shallow clone's boundary. The git-history index is built from the first and
/// the live walk filters on the second, so they agree on a shallow clone.
fn readable_parent_trees<'repo>(local: &'repo gix::Repository, commit: &gix::Commit<'repo>) -> Vec<gix::Tree<'repo>> {
    commit
        .parent_ids()
        .filter_map(|parent| local.find_commit(parent.detach()).ok()?.tree().ok())
        .collect()
}

/// Priority ordering used when the same file shows up with different kinds across multiple
/// parent diffs. Higher number = takes precedence. Added beats Modified because the file is
/// genuinely new from at least one merge leg's perspective.
fn change_severity(k: ChangeKind) -> u8 {
    match k {
        ChangeKind::Added => 3,
        ChangeKind::Renamed | ChangeKind::Modified => 2,
        ChangeKind::Deleted => 1,
    }
}

/// Whether `commit_id` touched the file at the exact path `rel`. Exact-path match — it does
/// **not** follow renames, so history built on it (`log_for_path`, `commits_touching`,
/// `symbol_history`) stops at a rename. Deliberate asymmetry with [`Repo::blame_file`], which
/// passes `Rewrites::default()` to gix and follows renames line-by-line.
pub(super) fn commit_touches_path(local: &gix::Repository, commit_id: gix::ObjectId, rel: &[u8]) -> bool {
    let components: Vec<&[u8]> = rel.split(|&b| b == b'/').filter(|c| !c.is_empty()).collect();
    if components.is_empty() {
        return false;
    }
    let Ok(commit) = local.find_commit(commit_id) else {
        return false;
    };
    let Ok(tree) = commit.tree() else {
        return false;
    };
    let current = entry_ident_at(&tree, &components);

    let parents = readable_parent_trees(local, &commit);
    if parents.is_empty() {
        return current.is_some();
    }
    // A merge touches the path only when it differs there from every parent: one that took the path
    // unchanged from a branch did not change it. No side is pruned, unlike `git log -- <path>`.
    parents
        .iter()
        .all(|parent| current != entry_ident_at(parent, &components))
}

/// `(blob oid, mode)` of the entry at the given path components in `tree`, or `None` when the
/// path is absent. `lookup_entry` follows the path component-by-component without recursing into
/// sibling subtrees, so this is O(path depth) tree reads — not a full tree diff. The mode is part
/// of the identity so a pure mode flip still registers as a change, matching a real diff.
fn entry_ident_at(tree: &gix::Tree<'_>, components: &[&[u8]]) -> Option<(gix::ObjectId, gix::object::tree::EntryMode)> {
    let entry = tree.lookup_entry(components.iter().copied()).ok().flatten()?;
    Some((entry.object_id(), entry.mode()))
}

/// The path `rel` had before `commit_id` renamed it, when that commit renamed the file into `rel`:
/// `rel` is present in the commit's tree and absent from every readable parent's, and the parent-to-
/// commit diff pairs the appearance with a deletion as a rewrite. A merge that took the path from
/// one branch did not rename it into the merge, whatever the other branch deleted. `None` for an
/// ordinary change (the file is in every parent) without running the diff, so a path's history pays
/// the rename detection only on the commits that created its name.
///
/// A copy is not a rename: `copy: true` rewrites name their source as still present.
pub(super) fn renamed_from(
    local: &gix::Repository,
    commit_id: gix::ObjectId,
    rel: &[u8],
) -> Option<crate::path::RelPath> {
    let components: Vec<&[u8]> = rel.split(|&b| b == b'/').filter(|c| !c.is_empty()).collect();
    if components.is_empty() {
        return None;
    }
    let commit = local.find_commit(commit_id).ok()?;
    let tree = commit.tree().ok()?;
    entry_ident_at(&tree, &components)?;
    let parents = readable_parent_trees(local, &commit);
    if parents.is_empty() {
        return None;
    }
    // A merge that already has the path from one branch took it from there, not by a rename. The
    // diff against a branch that lacks the path would pair its appearance with that branch's own
    // unrelated deletion, so the path must be absent from every readable parent before the diff.
    if parents
        .iter()
        .any(|parent| entry_ident_at(parent, &components).is_some())
    {
        return None;
    }
    for parent in &parents {
        let mut platform = parent.changes().ok()?;
        // A history that follows names does not take the checkout's `diff.renames` setting into
        // account: the walk is about the file, and git's defaults are rename tracking on.
        platform.options(|options| {
            options.track_rewrites(Some(gix::diff::Rewrites::default()));
        });
        let mut source = None;
        let _ = platform.for_each_to_obtain_tree(&tree, |change| {
            if let gix::object::tree::diff::Change::Rewrite {
                location,
                source_location,
                source_entry_mode,
                copy: false,
                ..
            } = &change
                && !source_entry_mode.is_tree()
                && <gix::bstr::BStr as AsRef<[u8]>>::as_ref(*location) == rel
            {
                source = decode_path(source_location);
                return Ok(gix::object::tree::diff::Action::Break(()));
            }
            Ok(gix::object::tree::diff::Action::Continue(()))
        });
        if source.is_some() {
            return source;
        }
    }
    None
}

/// Line-diff between two byte buffers using the histogram algorithm + slider heuristics.
/// Returns one `Hunk` per `imara_diff::Hunk` — runs without surrounding context lines,
/// because agents have direct access to the source via the outline tools — and whether a hunk line
/// was not valid UTF-8. Such a line is kept, its invalid bytes decoded as U+FFFD, so a hunk's text
/// always holds as many lines as its counts say.
pub(super) fn compute_hunks(old: &[u8], new: &[u8]) -> (Vec<Hunk>, bool) {
    use gix::diff::blob::{Algorithm, InternedInput, diff_with_slider_heuristics, sources};

    let input = InternedInput::new(sources::byte_lines(old), sources::byte_lines(new));
    let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);

    let old_lines = line_byte_offsets(old);
    let new_lines = line_byte_offsets(new);
    let mut out = Vec::with_capacity(diff.count_additions() as usize + diff.count_removals() as usize);
    let mut lossy = false;
    for hunk in diff.hunks() {
        let removed_count = hunk.before.end - hunk.before.start;
        let added_count = hunk.after.end - hunk.after.start;
        let kind = match (removed_count, added_count) {
            (0, _) => HunkKind::Added,
            (_, 0) => HunkKind::Removed,
            _ => HunkKind::Modified,
        };
        let mut removed = String::new();
        lossy |= push_lines(&mut removed, old, &old_lines, hunk.before.start..hunk.before.end);
        let mut added = String::new();
        lossy |= push_lines(&mut added, new, &new_lines, hunk.after.start..hunk.after.end);
        let text = if removed_count == 0 {
            added
        } else if added_count == 0 {
            removed
        } else {
            let mut s = String::with_capacity(removed.len() + added.len());
            for line in removed.lines() {
                s.push('-');
                s.push_str(line);
                s.push('\n');
            }
            for line in added.lines() {
                s.push('+');
                s.push_str(line);
                s.push('\n');
            }
            s
        };
        out.push(Hunk {
            kind,
            old_line_start: hunk.before.start + 1,
            old_line_count: removed_count,
            new_line_start: hunk.after.start + 1,
            new_line_count: added_count,
            text,
        });
    }
    (out, lossy)
}

/// Append the lines `lines` (0-based) of `buf` to `out`, each decoded lossily; true when one of
/// them was not valid UTF-8.
fn push_lines(out: &mut String, buf: &[u8], offsets: &[(u32, u32)], lines: std::ops::Range<u32>) -> bool {
    let mut lossy = false;
    for line in lines {
        if let Some(&(start, end)) = offsets.get(line as usize) {
            let text = String::from_utf8_lossy(&buf[start as usize..end as usize]);
            lossy |= matches!(text, std::borrow::Cow::Owned(_));
            out.push_str(&text);
        }
    }
    lossy
}

fn line_byte_offsets(buf: &[u8]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut s: u32 = 0;
    for (i, &b) in buf.iter().enumerate() {
        if b == b'\n' {
            out.push((s, (i + 1) as u32));
            s = (i + 1) as u32;
        }
    }
    if (s as usize) < buf.len() {
        out.push((s, buf.len() as u32));
    }
    out
}

/// The file a tree change names, and how it changed. A directory is not a file: the tree diff
/// reports every directory on the way to a changed file as modified, and those entries are left
/// out. An entry that turned from a file into a directory is the file's deletion, and the reverse
/// its addition.
pub(super) fn classify_tree_change(
    change: &gix::object::tree::diff::Change<'_, '_, '_>,
) -> Option<(crate::path::RelPath, ChangeKind)> {
    use gix::object::tree::diff::Change::*;
    let kind = match change {
        Addition { entry_mode, .. } | Deletion { entry_mode, .. } | Rewrite { entry_mode, .. }
            if entry_mode.is_tree() =>
        {
            return None;
        }
        Addition { .. } => ChangeKind::Added,
        Deletion { .. } => ChangeKind::Deleted,
        Rewrite { .. } => ChangeKind::Renamed,
        Modification {
            previous_entry_mode,
            entry_mode,
            ..
        } => match (previous_entry_mode.is_tree(), entry_mode.is_tree()) {
            (false, false) => ChangeKind::Modified,
            (true, false) => ChangeKind::Added,
            (false, true) => ChangeKind::Deleted,
            (true, true) => return None,
        },
    };
    Some((decode_path(change.location())?, kind))
}

pub(super) fn decode_path(bstr: &gix::bstr::BStr) -> Option<crate::path::RelPath> {
    Some(crate::path::RelPath::from(<gix::bstr::BStr as AsRef<[u8]>>::as_ref(
        bstr,
    )))
}

/// One step of a history walk, as a result. A commit the walk cannot read (missing or corrupt) is an
/// error: skipping it would end the history there, its ancestors never queued, with nothing to say
/// the list is short. A shallow clone's boundary is not such a step, since gix's walk honours
/// `.git/shallow` and never asks for the parents the clone lacks.
pub(super) fn walk_step<T, E: std::fmt::Display>(step: Result<T, E>) -> Result<T, GitError> {
    step.map_err(|error| GitError::Read {
        what: "rev walk".to_string(),
        msg: error.to_string(),
    })
}

impl Repo {
    /// [`Repo::log_paths`] walking back from `head_sha` instead of the current HEAD, so a cached
    /// result keyed by that sha describes exactly that history.
    pub fn log_paths_at(
        &self,
        head_sha: &str,
        max_commits: usize,
        include_files: bool,
    ) -> Result<Vec<CommitInfo>, GitError> {
        let local = self.local();
        let mut out = Vec::with_capacity(max_commits.min(1024));
        for info in Self::newest_first(&local, head_sha)?.take(max_commits) {
            let info = walk_step(info)?;
            if let Some(ci) = build_commit_info(&local, info.id, include_files) {
                out.push(ci);
            }
        }
        Ok(out)
    }

    /// [`Repo::log_for_path`] walking back from `head_sha` instead of the current HEAD.
    pub fn log_for_path_at(
        &self,
        head_sha: &str,
        rel: impl AsRef<Path>,
        max_commits: usize,
    ) -> Result<Vec<CommitInfo>, GitError> {
        let rel_bytes_buf: bstr::BString = bstr::BString::from(rel.as_ref().as_os_str().as_encoded_bytes());
        let rel: &[u8] = rel_bytes_buf.as_slice();
        let local = self.local();
        let mut out = Vec::new();
        for info in Self::newest_first(&local, head_sha)? {
            if out.len() >= max_commits {
                break;
            }
            let info = walk_step(info)?;
            if !commit_touches_path(&local, info.id, rel) {
                continue;
            }
            if let Some(ci) = build_commit_info(&local, info.id, false) {
                out.push(ci);
            }
        }
        Ok(out)
    }

    /// Resolve a rev-spec (sha / branch / HEAD) to a detached gix [`ObjectId`].
    fn resolve_oid(local: &gix::Repository, rev: &str) -> Option<gix::ObjectId> {
        local.rev_parse_single(rev).ok().map(|id| id.detach())
    }

    /// All commit shas reachable from HEAD, **newest-first** (40-char hex). Empty when HEAD is
    /// unborn. Used for the git-history full rebuild — the caller assigns dense ordinals.
    pub fn all_commit_shas(&self) -> Result<Vec<String>, GitError> {
        let local = self.local();
        let head = match local.head_id() {
            Ok(h) => h.detach(),
            Err(_) => return Ok(Vec::new()),
        };
        let walk = local
            .rev_walk([head])
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
            ))
            .all()
            .map_err(|e| GitError::Read {
                what: "rev walk".to_string(),
                msg: e.to_string(),
            })?;
        walk.map(|step| walk_step(step).map(|info| info.id.to_string()))
            .collect()
    }

    /// All commit shas reachable from `head` (a rev-spec, usually a sha captured earlier),
    /// **newest-first**: [`Repo::all_commit_shas`] for a head that does not move under the caller
    /// while it walks. An error when `head` does not resolve to a commit.
    pub fn all_commit_shas_from(&self, head: &str) -> Result<Vec<String>, GitError> {
        let local = self.local();
        Self::newest_first(&local, head)?
            .map(|step| walk_step(step).map(|info| info.id.to_string()))
            .collect()
    }

    /// How many commits HEAD reaches, counted by a walk that sorts nothing and reads no tree: what a
    /// full git-history rebuild stores, without its cost. `0` when HEAD is unborn.
    pub fn reachable_commit_count(&self) -> Result<usize, GitError> {
        let local = self.local();
        let Ok(head) = local.head_id() else {
            return Ok(0);
        };
        walk_step(local.rev_walk([head.detach()]).all())?.try_fold(0, |count, step| walk_step(step).map(|_| count + 1))
    }

    /// The commits at `skip..skip + take` of [`Repo::log_paths`]' list for `head`, with their
    /// changed files when `include_files`. The `skip` commits before them are walked without listing
    /// files, so a page deep in the history costs one walk to it and a file listing per commit on the
    /// page.
    pub fn log_window(
        &self,
        head: &str,
        skip: usize,
        take: usize,
        include_files: bool,
    ) -> Result<Vec<CommitInfo>, GitError> {
        let local = self.local();
        let mut kept = 0usize;
        let mut out = Vec::new();
        for step in Self::newest_first(&local, head)? {
            if out.len() >= take {
                break;
            }
            let id = walk_step(step)?.id;
            // Offsets count the commits the whole-list walks list: one that does not decode is
            // skipped there, so it is not counted here either.
            if !listable(&local, id) {
                continue;
            }
            kept += 1;
            if kept > skip
                && let Some(commit) = build_commit_info(&local, id, include_files)
            {
                out.push(commit);
            }
        }
        Ok(out)
    }

    /// The commits that changed the entry at exactly `rel`, among at most `span` commits of `head`'s
    /// newest-first history from position `from` on, stopping once `take` of them matched. The
    /// commits before `from` are walked without being tested, so a page deep in the history costs one
    /// walk to it and at most `span` path tests, however rarely the path changed.
    pub fn touching_span(
        &self,
        head: &str,
        rel: &crate::path::RelPath,
        from: usize,
        take: usize,
        span: usize,
    ) -> Result<TouchingSpan, GitError> {
        let local = self.local();
        let mut found = TouchingSpan::default();
        let mut tested = 0usize;
        for (position, step) in Self::newest_first(&local, head)?.enumerate() {
            let id = walk_step(step)?.id;
            if position < from {
                continue;
            }
            if tested == span {
                found.resume = Some((position, id.to_string()));
                break;
            }
            tested += 1;
            #[cfg(test)]
            TOUCHING_TESTS.with(|tests| tests.set(tests.get() + 1));
            if commit_touches_path(&local, id, rel.as_bytes())
                && let Some(commit) = build_commit_info(&local, id, false)
            {
                found.commits.push((position, commit));
                if found.commits.len() >= take {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The sha of commit `sha`'s first parent, `None` for a root commit or a parent a shallow clone
    /// does not hold.
    pub fn first_parent(&self, sha: &str) -> Result<Option<String>, GitError> {
        let local = self.local();
        let Some(id) = Self::resolve_oid(&local, sha) else {
            return Err(GitError::RevParse {
                rev: sha.to_string(),
                msg: "does not resolve to a commit".to_string(),
            });
        };
        let commit = local.find_commit(id).map_err(|e| GitError::Read {
            what: format!("commit {sha}"),
            msg: e.to_string(),
        })?;
        Ok(commit
            .parent_ids()
            .next()
            .map(|parent| parent.detach())
            .filter(|parent| local.has_object(parent))
            .map(|parent| parent.to_string()))
    }

    /// The walk of `head`'s history, newest commit first.
    fn newest_first<'repo>(local: &'repo gix::Repository, head: &str) -> Result<gix::revision::Walk<'repo>, GitError> {
        let Some(head) = Self::resolve_oid(local, head) else {
            return Err(GitError::RevParse {
                rev: head.to_string(),
                msg: "does not resolve to a commit".to_string(),
            });
        };
        local
            .rev_walk([head])
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
            ))
            .all()
            .map_err(|e| GitError::Read {
                what: "rev walk".to_string(),
                msg: e.to_string(),
            })
    }

    /// Commit shas reachable from HEAD but **not** from `hidden` (the previously-indexed head),
    /// newest-first. The incremental-append set. `hidden` that no longer resolves yields all
    /// commits (caller should have detected the rewrite via [`Repo::is_ancestor`] first).
    pub fn new_commit_shas(&self, hidden: &str) -> Result<Vec<String>, GitError> {
        let local = self.local();
        let head = match local.head_id() {
            Ok(h) => h.detach(),
            Err(_) => return Ok(Vec::new()),
        };
        Self::shas_hiding(&local, head, hidden)
    }

    /// Commit shas reachable from `head` (a rev-spec, usually a sha captured earlier) but **not**
    /// from `hidden`, newest-first: [`Repo::new_commit_shas`] for a head that does not move under
    /// the caller while it walks. An error when `head` does not resolve to a commit.
    pub fn new_commit_shas_from(&self, head: &str, hidden: &str) -> Result<Vec<String>, GitError> {
        let local = self.local();
        let Some(head_id) = Self::resolve_oid(&local, head) else {
            return Err(GitError::RevParse {
                rev: head.to_string(),
                msg: "does not resolve to a commit".to_string(),
            });
        };
        Self::shas_hiding(&local, head_id, hidden)
    }

    /// The walk from `head`, newest first, without the commits `hidden` reaches (none hidden when
    /// `hidden` does not resolve).
    fn shas_hiding(local: &gix::Repository, head: gix::ObjectId, hidden: &str) -> Result<Vec<String>, GitError> {
        let mut walk = local
            .rev_walk([head])
            .sorting(gix::revision::walk::Sorting::ByCommitTime(
                gix::traverse::commit::simple::CommitTimeOrder::NewestFirst,
            ));
        if let Some(hidden_id) = Self::resolve_oid(local, hidden) {
            walk = walk.with_hidden([hidden_id]);
        }
        let walk = walk.all().map_err(|e| GitError::Read {
            what: "rev walk (hidden)".to_string(),
            msg: e.to_string(),
        })?;
        walk.map(|step| walk_step(step).map(|info| info.id.to_string()))
            .collect()
    }

    /// Full record (header + per-file change list) for one commit sha. A merge lists only the files
    /// it changed against every parent (see `commit_files`). This is the exact relation the live
    /// history tools filter on, so the index inherits output parity.
    pub fn commit_record(&self, sha: &str) -> Option<CommitInfo> {
        let local = self.local();
        let id = Self::resolve_oid(&local, sha)?;
        build_commit_info(&local, id, true)
    }

    /// When the commit `sha` names was made (its committer time, not its author time), in unix
    /// seconds. `None` when `sha` does not resolve to a commit or the time does not parse.
    pub fn commit_time(&self, sha: &str) -> Option<i64> {
        let local = self.local();
        let id = Self::resolve_oid(&local, sha)?;
        local.find_commit(id).ok()?.time().ok().map(|time| time.seconds)
    }

    /// True when `ancestor` is an ancestor of (or equal to) `descendant`. Uses the commit-graph-
    /// backed merge-base: `a` is an ancestor of `b` iff `merge_base(a, b) == a`.
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> bool {
        let local = self.local();
        let (Some(and), Some(desc)) = (
            Self::resolve_oid(&local, ancestor),
            Self::resolve_oid(&local, descendant),
        ) else {
            return false;
        };
        if and == desc {
            return true;
        }
        local
            .merge_base(and, desc)
            .ok()
            .flatten()
            .is_some_and(|base| base.detach() == and)
    }

    /// The parents of the commit `sha` names, in order, as 40-char hex; `None` when `sha` does not
    /// resolve to a commit.
    pub fn parent_shas(&self, sha: &str) -> Option<Vec<String>> {
        let local = self.local();
        let id = Self::resolve_oid(&local, sha)?;
        let commit = local.find_commit(id).ok()?;
        Some(commit.parent_ids().map(|parent| parent.to_string()).collect())
    }

    /// True when the object named by `sha` exists in the repository.
    pub fn has_commit(&self, sha: &str) -> bool {
        let local = self.local();
        Self::resolve_oid(&local, sha).is_some()
    }
}
