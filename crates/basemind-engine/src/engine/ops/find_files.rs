//! `find_files`: `run_list_files` without a query, `run_find_files` with one. Both enumerate the
//! workspace's files (the code map, the document tier, and the files git tracks that neither holds)
//! and share the same limit/cursor/token-budget pagination shape; `run_find_files` additionally
//! scores each candidate with `nucleo-matcher`, and with `within_one_edit` for a query that names
//! nothing as typed, before paginating.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::engine::MapCache;
use crate::engine::budget::{apply_budget, apply_budget_toon, budget};
use crate::engine::changed::admits;
use crate::engine::cursor::Cursor;
use crate::engine::error::EngineError;
use crate::engine::filters::{Filters, Tally, grep_selects_no_file, language_of_doc, parse_path, selects_no_file};
use crate::engine::rev_source::RevSource;
use crate::engine::scope::ChangeScope;
use crate::engine::types::files::{
    FileHit, FileList, FilesResponse, FindFilesParams, FindFilesToolParams, IndexedFilter, ListFilesParams, ListedFile,
    SizedFile,
};
use crate::engine::workspace::Workspace;
use crate::path::RelPath;
use crate::path_filter::PathFilter;

/// Files one `find_files` page holds when the caller passes no `limit`.
pub(crate) const LIST_LIMIT_DEFAULT: u32 = 200;
/// Upper bound on a `find_files` `limit`; a larger one is clamped and flagged `limit_clamped`.
pub(crate) const LIST_LIMIT_MAX: u32 = 5000;

/// Resolve the effective `find_files` page limit and report whether the caller's requested limit
/// was clamped to [`LIST_LIMIT_MAX`]: surfaced to the client rather than silently truncating
/// (bug #17).
fn effective_list_limit(requested: Option<u32>) -> (usize, bool) {
    let asked = requested.unwrap_or(LIST_LIMIT_DEFAULT);
    let clamped = asked > LIST_LIMIT_MAX;
    (asked.min(LIST_LIMIT_MAX) as usize, clamped)
}

impl Workspace {
    /// `find_files`: a fuzzy file-name search, or a listing without `query`; code and documents.
    pub fn find_files(&self, p: FindFilesToolParams) -> Result<FilesResponse, EngineError> {
        if p.min_lines == Some(0) {
            return Err(EngineError::invalid_argument(
                "`find_files`: `min_lines` must be at least 1; omit it to list files of any size.",
            ));
        }
        let snapshot = self.store_read().revision_snapshot;
        let revision = RevSource::of(self, "find_files")?;
        let scope = crate::engine::changed::resolve(self, "find_files", p.changed.as_deref())?;
        let mut response = self.find_files_in(p, scope.as_ref())?;
        response.scope_importers_unknown = scope
            .as_ref()
            .map(|scope| scope.importers_unknown().to_vec())
            .unwrap_or_default();
        response.scope_files = scope.map(|scope| scope.len());
        if let Some(revision) = revision {
            let store = self.store_read();
            if store.revision_snapshot != snapshot
                || crate::scanner_source::certified_view_revision(&store)? != Some(revision.revision())
            {
                return Err(EngineError::index_unavailable(format!(
                    "`find_files`: view `{}` changed during the search; reopen it after the revision scan completes.",
                    store.view
                )));
            }
        }
        Ok(response)
    }

    /// [`find_files`](Self::find_files) over the files `scope` admits.
    fn find_files_in(&self, p: FindFilesToolParams, scope: Option<&ChangeScope>) -> Result<FilesResponse, EngineError> {
        let path = parse_path("find_files", p.path.as_deref())?;
        if let Some(min_lines) = p.min_lines {
            return run_large_files(self, p, path.as_ref(), min_lines, scope);
        }
        match p.query.filter(|query| !query.trim().is_empty()) {
            Some(query) => run_find_files(
                self,
                FindFilesParams {
                    query,
                    path,
                    language: p.language,
                    limit: p.limit,
                    max_tokens: budget(p.max_tokens),
                    cursor: p.cursor,
                    indexed: p.indexed,
                },
                scope,
            ),
            None => run_list_files(
                self,
                ListFilesParams {
                    path,
                    language: p.language,
                    limit: p.limit,
                    max_tokens: budget(p.max_tokens),
                    cursor: p.cursor,
                    indexed: p.indexed,
                },
                scope,
            ),
        }
    }
}

/// The response for a cursor minted on another in-RAM snapshot: restart from the top.
fn invalidated(ws: &Workspace, limit_clamped: bool, sized: bool) -> Result<FilesResponse, EngineError> {
    Ok(FilesResponse {
        total: None,
        limit_clamped,
        budgeted: false,
        files: FileList {
            rows: Vec::new(),
            sized,
        },
        next_cursor: None,
        cursor_invalidated: true,
        scope_files: None,
        scope_importers_unknown: Vec::new(),
        notice: ws.lifecycle_notice(),
    })
}

/// The git index's file list and the unindexed share of it, as last read. Reused while the index
/// checksum and the code map's generation are unchanged, so a `find_files` call, or each page of
/// one, does not walk every index entry again.
#[derive(Default)]
pub struct TrackedCache {
    tracked: crate::git::TrackedFiles,
    generation: u32,
    unindexed: Arc<Vec<RelPath>>,
}

/// Files git tracks that neither the code map, the document tier nor the list-only set holds (images, fonts, data the
/// scan does not parse, and files the scan was told to leave out), in the index's path order, with a
/// stamp of the git index they were read from. Empty outside a git repository, and when the
/// workspace is a directory inside one: git's paths are then not relative to the workspace root.
///
/// The stamp joins the cursor's snapshot ([`snapshot`]), so a page asked for after `git add` or
/// `git rm` changed the listing is refused as stale instead of skipping or repeating rows.
fn unindexed_tracked(
    ws: &Workspace,
    cache: &MapCache,
    generation: u32,
) -> Result<(Arc<Vec<RelPath>>, u32), EngineError> {
    let Some(repo) = ws.repo.as_ref() else {
        return Ok((Arc::default(), 0));
    };
    if !repo.origin_is_workdir() {
        return Ok((Arc::default(), 0));
    }
    if let Some(revision) = RevSource::of(ws, "find_files")? {
        return unindexed_in_revision(cache, repo, revision.revision());
    }
    let mut held = ws.tracked.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fresh = repo.tracked_files_since(held.tracked.checksum.as_ref());
    match fresh {
        Ok(Some(tracked)) => held.tracked = tracked,
        Ok(None) if held.generation == generation => return Ok((Arc::clone(&held.unindexed), stamp(&held.tracked))),
        Ok(None) => {}
        Err(_) => return Ok((Arc::default(), 0)),
    }
    let unindexed: Vec<RelPath> = held
        .tracked
        .files
        .iter()
        .filter(|path| !cache.contains(path) && !cache.contains_doc(path) && cache.listed_entry(path).is_none())
        .cloned()
        .collect();
    held.generation = generation;
    held.unindexed = Arc::new(unindexed);
    Ok((Arc::clone(&held.unindexed), stamp(&held.tracked)))
}

/// [`unindexed_tracked`] for a revision view: the files of the revision's own tree, not of today's git
/// index, that the view holds nowhere. The stamp is the start of the commit id.
fn unindexed_in_revision(
    cache: &MapCache,
    repo: &crate::git::Repo,
    sha: &str,
) -> Result<(Arc<Vec<RelPath>>, u32), EngineError> {
    let mut unindexed: Vec<RelPath> = repo
        .list_paths_rev(sha)?
        .into_iter()
        .map(RelPath::from)
        .filter(|path| !cache.contains(path) && !cache.contains_doc(path) && cache.listed_entry(path).is_none())
        .collect();
    unindexed.sort();
    let stamp = sha
        .get(..8)
        .and_then(|head| u32::from_str_radix(head, 16).ok())
        .unwrap_or(0);
    Ok((Arc::new(unindexed), stamp))
}

/// The first four bytes of the git index checksum; `0` when the index has none.
fn stamp(tracked: &crate::git::TrackedFiles) -> u32 {
    tracked.checksum.as_ref().map_or(0, |checksum| {
        let bytes = checksum.as_bytes();
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    })
}

/// A listing cursor's snapshot: the code map's generation with the git index's stamp folded in.
fn snapshot(generation: u32, stamp: u32) -> u32 {
    generation ^ stamp
}

/// Body of `find_files` without a query: enumerate the workspace's files with optional `path` and
/// `language` filters, then paginate. A file git tracks that is not
/// indexed has no language, so a `language` filter leaves it out.
fn run_list_files(
    ws: &Workspace,
    params: ListFilesParams,
    scope: Option<&ChangeScope>,
) -> Result<FilesResponse, EngineError> {
    ws.wait_map_ready();
    let (limit, limit_clamped) = effective_list_limit(params.limit);
    let lang_filter = params.language.as_deref();
    let cache = ws.cache.load_full();
    let generation = ws.cache_generation.load(Ordering::Relaxed);
    let (tracked, stamp) = if lang_filter.is_none() {
        unindexed_tracked(ws, &cache, generation)?
    } else {
        (Arc::default(), 0)
    };
    let generation = snapshot(generation, stamp);

    let skip = match params.cursor.as_ref() {
        Some(c) => {
            let (offset, snapshot_id) = c.decode_in_memory()?;
            if snapshot_id != generation {
                return invalidated(ws, limit_clamped, false);
            }
            offset as usize
        }
        None => 0,
    };
    let store = ws.store_read();

    let path_filter = params.path.as_ref();

    // Code map first, then the document tier (markdown, config, data, PDFs ...), then the tracked
    // files neither holds, each in sorted order. The index map iterates in hash order, which
    // differs per process; a cursor is an offset into this listing, so the order must be stable.
    let mut code_sorted: Vec<_> = store.index.files.iter().collect();
    code_sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let (want_indexed, want_listed) = (
        IndexedFilter::lists_indexed(params.indexed),
        IndexedFilter::lists_listed(params.indexed),
    );
    let code = code_sorted
        .into_iter()
        .filter(|_| want_indexed)
        .map(|(p, e)| (p, Some(e.language.clone()), None));
    let doc_paths = std::sync::Arc::clone(&cache.doc_paths);
    let docs = doc_paths
        .iter()
        .filter(|_| want_indexed)
        .map(|p| (p, Some(language_of_doc(p)), None));
    let want_tracked_only = IndexedFilter::lists_tracked_only(params.indexed);
    let others = tracked.iter().filter(|_| want_tracked_only).map(|p| (p, None, None));
    let listed = cache
        .listed
        .iter()
        .filter(|_| want_listed)
        .map(|(p, entry)| (p, None, Some(entry)));

    let mut files: Vec<FileHit> = Vec::with_capacity(limit.min(256));
    let mut total: usize = 0;
    let mut seen: usize = 0;
    for (p, language, listed_entry) in code.chain(docs).chain(others).chain(listed) {
        let path_ok = path_filter.is_none_or(|filter| filter.matches(p.as_bytes()));
        let lang_ok = lang_filter.is_none_or(|l| language.as_deref() == Some(l));
        if !(path_ok && lang_ok && admits(scope, p)) {
            continue;
        }
        if seen < skip {
            seen += 1;
            continue;
        }
        seen += 1;
        total += 1;
        if files.len() < limit {
            files.push(hit_for(p, listed_entry));
        }
    }
    if total == 0 && skip == 0 {
        let filters = Filters {
            tool: "find_files",
            path: path_filter,
            language: lang_filter,
        };
        let listed = || {
            let mut tally = Tally::default();
            for (path, entry) in store.index.files.iter() {
                tally.see(&filters, path.as_bytes(), &entry.language);
            }
            for path in doc_paths.iter() {
                tally.see(&filters, path.as_bytes(), &language_of_doc(path));
            }
            tally
        };
        if let Some(refusal) = selects_no_file(ws, &filters, listed, None) {
            return Err(refusal);
        }
    }
    respond(
        ws,
        FileList {
            rows: files,
            sized: false,
        },
        total,
        skip,
        limit_clamped,
        generation,
        params.max_tokens,
    )
}

/// The row for `path`: a list-only file carries its kind and size, any other is its path.
fn hit_for(path: &RelPath, listed: Option<&crate::config::list_only::ListedEntry>) -> FileHit {
    match listed {
        Some(entry) => FileHit::Listed(ListedFile::new(path.clone(), entry)),
        None => FileHit::Path(path.clone()),
    }
}

/// The page of `files` (`total` of them from `skip` on), held to `max_tokens`; `sized` for a
/// `min_lines` page.
fn respond(
    ws: &Workspace,
    files: FileList,
    total: usize,
    skip: usize,
    limit_clamped: bool,
    generation: u32,
    max_tokens: Option<u32>,
) -> Result<FilesResponse, EngineError> {
    let sized = files.sized;
    // A list is written as TOON, a `min_lines` map as JSON (ADR-0053).
    let budget = if sized {
        apply_budget(files.rows, max_tokens, ws.token_estimate())
    } else {
        apply_budget_toon(files.rows, max_tokens, ws.token_estimate())
    };
    let files = budget.items;
    let next_cursor = (total > files.len()).then(|| Cursor::encode_in_memory((skip + files.len()) as u64, generation));
    Ok(FilesResponse {
        total: next_cursor.is_some().then_some(total),
        limit_clamped,
        budgeted: budget.budgeted,
        files: FileList { rows: files, sized },
        next_cursor,
        cursor_invalidated: false,
        scope_files: None,
        scope_importers_unknown: Vec::new(),
        notice: ws.lifecycle_notice(),
    })
}

/// Body of `find_files` with a query: fuzzy subsequence match over the workspace's files
/// (fzf/fd-style), ranked by `nucleo-matcher` score, with optional `path` / `language`
/// pre-filters. A query no path contains as typed may be a typo: files it names up to one edit
/// ([`within_one_edit`]) rank first.
///
/// Sourced from the `MapCache` file view (already sorted, in-RAM, no store lock needed) — the
/// `wait_map_ready()` call above guarantees it is populated before this runs. Paths that
/// aren't valid UTF-8 are skipped — `nucleo-matcher` scores `str`, not raw bytes.
fn run_find_files(
    ws: &Workspace,
    params: FindFilesParams,
    scope: Option<&ChangeScope>,
) -> Result<FilesResponse, EngineError> {
    ws.wait_map_ready();
    let (limit, limit_clamped) = effective_list_limit(params.limit);
    let path_filter = params.path.as_ref();
    let lang_filter = params.language.as_deref();
    let cache = ws.cache.load_full();
    let generation = ws.cache_generation.load(Ordering::Relaxed);
    let (tracked, stamp) = if lang_filter.is_none() {
        unindexed_tracked(ws, &cache, generation)?
    } else {
        (Arc::default(), 0)
    };
    let generation = snapshot(generation, stamp);

    let skip = match params.cursor.as_ref() {
        Some(c) => {
            let (offset, snapshot_id) = c.decode_in_memory()?;
            if snapshot_id != generation {
                return invalidated(ws, limit_clamped, false);
            }
            offset as usize
        }
        None => 0,
    };

    // Language and path are all the fuzzy-file search needs, and both live in the symbol-free file
    // view — so this whole scan reads no outline and touches no blob. The document tier (markdown,
    // JSON, YAML, PDFs ...) is not code-mapped, and the tracked files neither holds have no
    // language, but a file finder must cover them too.
    let (want_indexed, want_listed) = (
        IndexedFilter::lists_indexed(params.indexed),
        IndexedFilter::lists_listed(params.indexed),
    );
    let code = cache
        .file_metas()
        .filter(|_| want_indexed)
        .map(|(p, meta)| (p, Some(meta.language.to_string())));
    let docs = cache
        .doc_paths
        .iter()
        .filter(|_| want_indexed)
        .map(|p| (p, Some(language_of_doc(p))));
    let want_tracked_only = IndexedFilter::lists_tracked_only(params.indexed);
    let others = tracked.iter().filter(|_| want_tracked_only).map(|p| (p, None));
    let listed = cache.listed.iter().filter(|_| want_listed).map(|(p, _)| (p, None));
    let candidates: Vec<&RelPath> = code
        .chain(docs)
        .chain(others)
        .chain(listed)
        .filter(|(p, language)| {
            lang_filter.is_none_or(|l| language.as_deref() == Some(l))
                && path_filter.is_none_or(|filter| filter.matches(p.as_bytes()))
        })
        .map(|(p, _)| p)
        .collect();
    // The filters are refused on their own; a scope that admits none of their files is an answer.
    let none_passed = candidates.is_empty();
    let candidates: Vec<&RelPath> = candidates.into_iter().filter(|p| admits(scope, p)).collect();

    if none_passed {
        let filters = Filters {
            tool: "find_files",
            path: path_filter,
            language: lang_filter,
        };
        let listed = || {
            let mut tally = Tally::default();
            for (path, meta) in cache.file_metas() {
                tally.see(&filters, path.as_bytes(), &meta.language);
            }
            for path in cache.doc_paths.iter() {
                tally.see(&filters, path.as_bytes(), &language_of_doc(path));
            }
            tally
        };
        if let Some(refusal) = selects_no_file(ws, &filters, listed, None) {
            return Err(refusal);
        }
    }
    let mut scored = score(&params.query, &candidates);
    rank_and_cut(&mut scored);

    // ~keep: `total` mirrors `list_files`'s convention: matches remaining from `skip` onward
    // ~keep: (not the grand total across all pages), so `total > limit` / `total > files.len()`
    // ~keep: read the same way.
    let total = scored.len().saturating_sub(skip);
    let page: Vec<FileHit> = scored
        .into_iter()
        .skip(skip)
        .take(limit)
        .map(|(_, path)| hit_for(path, cache.listed_entry(path)))
        .collect();
    respond(
        ws,
        FileList {
            rows: page,
            sized: false,
        },
        total,
        skip,
        limit_clamped,
        generation,
        params.max_tokens,
    )
}

/// Body of `find_files` with `min_lines`: the code files of at least `min_lines` lines that pass the
/// `path`, `language` and (fuzzy) `query` filters, largest first, each with its line and byte
/// count. Only the code map knows a file's lines, so documents and unindexed files are left out.
fn run_large_files(
    ws: &Workspace,
    p: FindFilesToolParams,
    path_filter: Option<&PathFilter>,
    min_lines: u32,
    scope: Option<&ChangeScope>,
) -> Result<FilesResponse, EngineError> {
    ws.wait_map_ready();
    let (limit, limit_clamped) = effective_list_limit(p.limit);
    let cache = ws.cache.load_full();
    let generation = ws.cache_generation.load(Ordering::Relaxed);
    let skip = match p.cursor.as_ref() {
        Some(c) => {
            let (offset, snapshot_id) = c.decode_in_memory()?;
            if snapshot_id != generation {
                return invalidated(ws, limit_clamped, true);
            }
            offset as usize
        }
        None => 0,
    };
    let lang_filter = p.language.as_deref();
    let mut selected = false;
    let mut rows: Vec<(&RelPath, u32, u64)> = cache
        .file_metas()
        .filter(|(path, meta)| {
            let passes = lang_filter.is_none_or(|l| &*meta.language == l)
                && path_filter.is_none_or(|filter| filter.matches(path.as_bytes()));
            selected |= passes;
            passes && meta.lines >= min_lines && admits(scope, path)
        })
        .map(|(path, meta)| (path, meta.lines, meta.size_bytes))
        .collect();
    if !selected {
        let filters = Filters {
            tool: "find_files",
            path: path_filter,
            language: lang_filter,
        };
        if let Some(refusal) = grep_selects_no_file(ws, &cache, &filters) {
            return Err(refusal);
        }
    }
    if let Some(query) = p.query.as_deref().filter(|query| !query.trim().is_empty()) {
        let paths: Vec<&RelPath> = rows.iter().map(|(path, ..)| *path).collect();
        let mut scored = score(query, &paths);
        rank_and_cut(&mut scored);
        let kept: ahash::AHashSet<&RelPath> = scored.into_iter().map(|(_, path)| path).collect();
        rows.retain(|(path, ..)| kept.contains(path));
    }
    rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let total = rows.len().saturating_sub(skip);
    let page: Vec<FileHit> = rows
        .into_iter()
        .skip(skip)
        .take(limit)
        .map(|(path, lines, bytes)| {
            FileHit::Sized(SizedFile {
                path: path.clone(),
                lines,
                bytes,
            })
        })
        .collect();
    respond(
        ws,
        FileList {
            rows: page,
            sized: true,
        },
        total,
        skip,
        limit_clamped,
        generation,
        budget(p.max_tokens),
    )
}

/// Every candidate `query` matches, with its score. A fuzzy subsequence match scores what nucleo
/// gives it. When no candidate holds `query` as typed (case aside), a file the query names up to one
/// edit outranks every fuzzy match: a transposed or dropped letter otherwise matches nothing, or
/// only paths that happen to hold the letters in order. A query nucleo reads as more than one plain
/// atom (whitespace, or a `!`, `^`, `$` or `'` operator) names no one file, so it gets no typo pass.
pub(crate) fn score<'a>(query: &str, candidates: &[&'a RelPath]) -> Vec<(u32, &'a RelPath)> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut utf32_buf: Vec<char> = Vec::new();
    let needle = query.to_ascii_lowercase();
    let finder = memchr::memmem::Finder::new(needle.as_bytes());
    let mut lowered: Vec<u8> = Vec::new();
    let mut literal = false;
    let mut scored: Vec<(u32, &RelPath)> = Vec::new();
    for &path in candidates {
        let Some(path_str) = path.as_str() else {
            continue;
        };
        if !literal {
            lowered.clear();
            lowered.extend(path_str.bytes().map(|b| b.to_ascii_lowercase()));
            literal = finder.find(&lowered).is_some();
        }
        if let Some(score) = pattern.score(Utf32Str::new(path_str, &mut utf32_buf), &mut matcher) {
            scored.push((score, path));
        }
    }
    let operators = |c: char| c.is_whitespace() || matches!(c, '!' | '^' | '$' | '\'');
    if literal || needle.len() < TYPO_MIN_CHARS || needle.contains(operators) {
        return scored;
    }
    let typo_score = scored
        .iter()
        .map(|(score, _)| *score)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut at: ahash::AHashMap<&RelPath, usize> = scored.iter().enumerate().map(|(i, (_, path))| (*path, i)).collect();
    for &path in candidates {
        if names_with_typo(needle.as_bytes(), path.as_bytes()) {
            match at.get(path) {
                Some(&i) => scored[i].0 = typo_score,
                None => {
                    at.insert(path, scored.len());
                    scored.push((typo_score, path));
                }
            }
        }
    }
    scored
}

/// Shortest query a typo is looked for in: a shorter one is one edit away from too many names.
const TYPO_MIN_CHARS: usize = 4;

/// Whether `query` (ASCII-lowercased) names the file at `path` up to one edit: against the file
/// name, the file name without its extension, or, for a query holding `/`, the path's last segments.
/// Compared byte by byte, ASCII case aside, and without allocating: it runs on every candidate.
fn names_with_typo(query: &[u8], path: &[u8]) -> bool {
    let segments = memchr::memchr_iter(b'/', query).count() + 1;
    let tail_start = memchr::memrchr_iter(b'/', path)
        .nth(segments - 1)
        .map_or(0, |slash| slash + 1);
    let name_start = memchr::memrchr(b'/', path).map_or(0, |slash| slash + 1);
    let name = &path[name_start..];
    let stem = memchr::memrchr(b'.', name).map_or(name, |dot| &name[..dot]);
    [&path[tail_start..], name, stem]
        .iter()
        .any(|target| within_one_edit(query, target))
}

/// Whether `a` turns into `b` with at most one edit, ASCII case aside: two adjacent bytes swapped,
/// or one byte inserted, dropped or replaced. A length difference over one is refused first.
fn within_one_edit(a: &[u8], b: &[u8]) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() - short.len() > 1 {
        return false;
    }
    let same = |x: &[u8], y: &[u8]| x.eq_ignore_ascii_case(y);
    let Some(i) = short.iter().zip(long).position(|(x, y)| !x.eq_ignore_ascii_case(y)) else {
        return true;
    };
    if short.len() == long.len() {
        let swapped = i + 1 < short.len()
            && short[i].eq_ignore_ascii_case(&long[i + 1])
            && short[i + 1].eq_ignore_ascii_case(&long[i]);
        let rest = if swapped { i + 2 } else { i + 1 };
        same(&short[rest..], &long[rest..])
    } else {
        same(&short[i..], &long[i + 1..])
    }
}

/// A candidate must score at least this fraction of the best candidate's score to be returned.
/// nucleo accepts any subsequence, so a short query matches thousands of paths at a score a small
/// fraction of the best; returning them only fills the page with noise.
///
/// Calibrated with the `find` eval (`benchmarks/eval/gen_find.py`, 90 tasks over code and
/// documents, limit 10): precision rises monotonically with the floor (0.44 at 50, 0.62 at 85,
/// 0.70 at 95) while recall, hit@1 and MRR stay flat until 95; at 100 (ties with the top score
/// only) one correct hit is lost. 85 keeps a ten-point margin from that cliff.
const RELATIVE_SCORE_FLOOR_PCT: u32 = 85;

/// Order candidates by descending score (path ascending on ties, so pages are deterministic) and
/// drop everything scoring below [`RELATIVE_SCORE_FLOOR_PCT`] percent of the top score.
fn rank_and_cut(scored: &mut Vec<(u32, &RelPath)>) {
    // ~keep: descending score, stable tie-break on path (ascending) so identically-scored
    // ~keep: entries have a deterministic order across calls/pages.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    if let Some(&(top, _)) = scored.first() {
        let floor = (u64::from(top) * u64::from(RELATIVE_SCORE_FLOOR_PCT) / 100) as u32;
        let keep = scored.partition_point(|(s, _)| *s >= floor);
        scored.truncate(keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revision_workspace() -> (tempfile::TempDir, Workspace) {
        use crate::api::{Engine, EngineConfig, WorkspaceSpec};
        use crate::engine::rev_source::tests::{commit, empty_repo};

        let root = empty_repo();
        commit(root.path(), &[("lib.rs", b"fn fixture() {}\n")], "first");
        let engine = Engine::new(EngineConfig::clone(&crate::config::engine::current())).unwrap();
        Workspace::open(&engine, WorkspaceSpec::path(root.path()))
            .unwrap()
            .index_revision("HEAD")
            .unwrap();
        let repo = crate::git::Repo::discover(root.path()).unwrap();
        let sha = repo.resolve_rev("HEAD").unwrap();
        let view = crate::store::view_name_for_rev(&sha[..7]);
        let reader = Workspace::open(&engine, WorkspaceSpec::path(root.path()).view(&view)).unwrap();
        (root, reader)
    }

    #[test]
    fn a_revision_fence_during_tracked_inventory_refuses_list_and_fuzzy_results() {
        let (_root, reader) = revision_workspace();
        assert!(RevSource::of(&reader, "find_files").unwrap().is_some());
        crate::scanner_source::mark_revision_in_progress(&reader.store_read().view_dir).unwrap();

        for request in ["{}", r#"{"query":"missing"}"#] {
            let result = reader.find_files_in(serde_json::from_str(request).unwrap(), None);
            assert!(matches!(result, Err(EngineError::IndexUnavailable(_))), "{request}");
        }
    }

    #[test]
    fn a_revision_fence_during_budgeting_refuses_the_completed_page() {
        #[derive(Debug)]
        struct Fence(std::path::PathBuf);

        impl crate::api::TokenEstimate for Fence {
            fn estimate_bytes(&self, bytes: u64) -> u64 {
                crate::scanner_source::mark_revision_in_progress(&self.0).unwrap();
                bytes
            }
        }

        for request in ["{}", r#"{"query":"lib"}"#, r#"{"min_lines":1}"#] {
            let (_root, reader) = revision_workspace();
            let parse = || serde_json::from_str(request).unwrap();
            assert!(!reader.find_files(parse()).unwrap().files.rows.is_empty(), "{request}");
            let view = reader.store_read().view_dir.clone();
            assert!(reader.set_token_estimate(Arc::new(Fence(view))));

            let result = reader.find_files(parse());
            assert!(
                crate::scanner_source::revision_snapshot(&reader.store_read().view_dir)
                    .unwrap()
                    .is_none()
            );
            assert!(matches!(result, Err(EngineError::IndexUnavailable(_))), "{request}");
        }
    }

    #[test]
    fn list_limit_under_cap_is_not_clamped() {
        let (limit, clamped) = effective_list_limit(Some(100));
        assert_eq!(limit, 100);
        assert!(!clamped, "a request under the cap must not be flagged clamped");
    }

    #[test]
    fn list_limit_at_cap_is_not_clamped() {
        let (limit, clamped) = effective_list_limit(Some(LIST_LIMIT_MAX));
        assert_eq!(limit, LIST_LIMIT_MAX as usize);
        assert!(!clamped, "a request exactly at the cap is honored, not clamped");
    }

    #[test]
    fn list_limit_over_cap_is_clamped_and_signalled() {
        let (limit, clamped) = effective_list_limit(Some(LIST_LIMIT_MAX + 1));
        assert_eq!(limit, LIST_LIMIT_MAX as usize, "limit is clamped to the cap");
        assert!(clamped, "exceeding the cap must set the clamp flag (bug #17)");
    }

    #[test]
    fn list_limit_default_when_absent() {
        let (limit, clamped) = effective_list_limit(None);
        assert_eq!(limit, LIST_LIMIT_DEFAULT as usize);
        assert!(!clamped);
    }

    #[test]
    fn cut_drops_far_below_top_and_orders_deterministically() {
        let [a, b, z, low] = ["a", "b", "z", "low"].map(RelPath::from);
        let mut v = vec![(100, &b), (100, &a), (85, &z), (84, &low)];
        rank_and_cut(&mut v);
        let paths: Vec<_> = v.iter().map(|(_, path)| path.to_string()).collect();
        assert_eq!(paths, ["a", "b", "z"], "85 is kept (>= floor), 84 is cut");
    }

    #[test]
    fn cut_keeps_everything_when_scores_are_close_and_handles_empty() {
        let [a, b] = ["a", "b"].map(RelPath::from);
        let mut v = vec![(10, &a), (9, &b)];
        rank_and_cut(&mut v);
        assert_eq!(v.len(), 2);
        let mut e: Vec<(u32, &RelPath)> = Vec::new();
        rank_and_cut(&mut e);
        assert!(e.is_empty());
    }

    fn chars(text: &str) -> &[u8] {
        text.as_bytes()
    }

    #[test]
    fn one_edit_is_a_swap_an_insertion_a_deletion_or_a_replacement() {
        for (typed, meant) in [
            ("buidl", "build"),
            ("sceurity", "security"),
            ("baner", "banner"),
            ("bannner", "banner"),
            ("bamner", "banner"),
            ("build", "build"),
        ] {
            assert!(within_one_edit(chars(typed), chars(meant)), "{typed} -> {meant}");
        }
        for (typed, meant) in [("bdiul", "build"), ("bnr", "banner"), ("tset", "testing")] {
            assert!(!within_one_edit(chars(typed), chars(meant)), "{typed} -> {meant}");
        }
    }

    #[test]
    fn a_typo_names_a_file_by_its_name_its_stem_or_its_last_segments() {
        assert!(names_with_typo(
            chars("blocking_cehck"),
            "tokio/src/util/blocking_check.rs".as_bytes()
        ));
        assert!(names_with_typo(chars("sceurity"), "SECURITY.md".as_bytes()));
        assert!(names_with_typo(
            chars("favcion-32"),
            "website/public/favicon-32.png".as_bytes()
        ));
        assert!(names_with_typo(
            chars("util/blocking_chekc.rs"),
            "tokio/src/util/blocking_check.rs".as_bytes()
        ));
        assert!(!names_with_typo(
            chars("blocking_cehck"),
            "tokio/src/util/blocking.rs".as_bytes()
        ));
    }

    #[test]
    fn a_typo_outranks_paths_that_only_hold_its_letters_in_order() {
        let paths = [
            "SECURITY.md",
            "tokio/src/runtime/scheduler/inject/synced.rs",
            "src/lib.rs",
        ]
        .map(RelPath::from);
        let candidates: Vec<&RelPath> = paths.iter().collect();
        let mut scored = score("SCEURITY", &candidates);
        rank_and_cut(&mut scored);
        assert_eq!(scored[0].1.to_string(), "SECURITY.md", "{scored:?}");

        // `synced` is one edit from `syncer`, but a path holds it as typed: not a typo.
        let paths = ["a/synced.rs", "b/syncer.rs"].map(RelPath::from);
        let candidates: Vec<&RelPath> = paths.iter().collect();
        let typed_right: Vec<String> = score("synced", &candidates)
            .iter()
            .map(|(_, path)| path.to_string())
            .collect();
        assert_eq!(typed_right, ["a/synced.rs"]);
    }

    #[test]
    fn a_query_with_nucleo_operators_gets_no_typo_pass() {
        let paths = ["src/test.rs", "src/lib.rs", "conf.rs"].map(RelPath::from);
        let candidates: Vec<&RelPath> = paths.iter().collect();
        let found = |query: &str| -> Vec<String> {
            score(query, &candidates)
                .iter()
                .map(|(_, path)| path.to_string())
                .collect()
        };
        assert!(
            !found("!test").contains(&"src/test.rs".to_string()),
            "a negated atom excludes the file it is one edit from: {:?}",
            found("!test")
        );
        assert!(
            !found("^test").contains(&"src/test.rs".to_string()),
            "{:?}",
            found("^test")
        );
        assert!(!found("conf$").contains(&"conf.rs".to_string()), "{:?}", found("conf$"));
    }
}
