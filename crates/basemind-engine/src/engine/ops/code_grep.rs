//! Body of `code_grep`: a literal or regex search over every indexed code file and text document.

use std::cell::RefCell;
use std::io::Read;
use std::sync::atomic::Ordering;

use memchr::memmem::Finder;
use rayon::prelude::*;
use regex::Regex;

use super::{SEARCH_LIMIT_DEFAULT, search_limit};
use crate::engine::budget::{apply_budget_grep_rows, budget};
use crate::engine::cursor::Cursor;
use crate::engine::error::EngineError;
use crate::engine::files::{IndexedFiles, Sweep};
use crate::engine::filters::{Filters, parse_path};
use crate::engine::grep_text::{LINE_TEXT_MAX, annotate_symbols, clip_line, line_text};
use crate::engine::rev_source::{ContentSource, RevReadError};
use crate::engine::types::LifecycleNotice;
use crate::engine::types::grep::{
    CodeGrepParams, GREP_CONTEXT_MAX, GrepHit, GrepHits, GrepTruncation, SkippedBreakdown, WorkspaceGrepParams,
    WorkspaceGrepResponse,
};
use crate::engine::workspace::Workspace;
use crate::index::grep_bloom::GrepEntry;
use crate::path::RelPath;

/// Upper bound on the file content one `workspace_grep` call may read, summed from the sizes the
/// index already recorded at scan time.
///
/// The bound is on BYTES, not on files visited: grep is a full-corpus linear scan by definition, so
/// a files-visited cap would silently hide every match past the cut — and a rare identifier, which
/// is precisely what one greps for, is exactly what does not live in the first N files. The budget
/// exists only to keep a single call from reading an unbounded workspace (a repo of vendored
/// minified bundles), and it is derived from indexed sizes rather than from a wall-clock deadline so
/// that the cut point is deterministic. The wall-clock cut is [`GREP_TIME_BUDGET`], which resumes
/// from the number of files it actually counted, so it needs no deterministic cut point.
const GREP_BYTE_BUDGET: u64 = 2 * 1024 * 1024 * 1024;

/// Wall-clock budget of one `code_grep` sweep. Checked between counting steps, never inside one, so a
/// step already started finishes and the first step always runs: a call cannot return nothing and a
/// paging caller always advances. Past it the sweep stops, returns what it counted with a `notice`,
/// `truncated_reason: time_budget` and a `next_cursor` resuming at the first file not counted.
const GREP_TIME_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

impl Workspace {
    /// `code_grep`: content search over every indexed code file and text document.
    pub fn code_grep(&self, p: CodeGrepParams) -> Result<WorkspaceGrepResponse, EngineError> {
        self.code_grep_until(p, &|| false)
    }

    /// [`code_grep_until`](Self::code_grep_until) with the wall-clock budget `GREP_TIME_BUDGET`.
    pub fn code_grep_until(
        &self,
        p: CodeGrepParams,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<WorkspaceGrepResponse, EngineError> {
        let deadline = std::time::Instant::now() + GREP_TIME_BUDGET;
        self.code_grep_with_clock(p, cancelled, &|| std::time::Instant::now() >= deadline)
    }

    /// [`code_grep`](Self::code_grep) that reads no further file once `cancelled` says so, and then
    /// fails with [`EngineError::Cancelled`]: the sweep runs on rayon threads, which aborting the
    /// caller's task does not stop.
    pub(crate) fn code_grep_with_clock(
        &self,
        p: CodeGrepParams,
        cancelled: &(dyn Fn() -> bool + Sync),
        out_of_time: &dyn Fn() -> bool,
    ) -> Result<WorkspaceGrepResponse, EngineError> {
        if p.pattern.is_empty() {
            return Err(EngineError::invalid_argument(
                "`code_grep`: `pattern` is empty; pass the text to find.",
            ));
        }
        let context = p.context.unwrap_or(0);
        if context > GREP_CONTEXT_MAX {
            return Err(EngineError::invalid_argument(format!(
                "`code_grep`: `context` is at most {GREP_CONTEXT_MAX} lines (got {context}); read a longer span \
                 with `code_read`."
            )));
        }
        self.wait_map_ready();
        let scope = crate::engine::changed::resolve(self, "code_grep", p.changed.as_deref())?;
        let mut response = workspace_grep(
            self,
            WorkspaceGrepParams {
                pattern: p.pattern,
                language: p.language,
                path: p.path,
                limit: p.limit,
                max_tokens: budget(p.max_tokens),
                context,
                literal: !p.regex.unwrap_or(false),
                cursor: p.cursor,
            },
            scope.as_ref(),
            cancelled,
            out_of_time,
        )?;
        response.scope_importers_unknown = scope
            .as_ref()
            .map(|scope| scope.importers_unknown().to_vec())
            .unwrap_or_default();
        response.scope_files = scope.map(|scope| scope.len());
        Ok(response)
    }
}

/// Body of `code_grep`.
///
/// Scans the indexed files that pass the `path` / `language` filters in order, in
/// parallel steps, reads each as text (a byte that is not UTF-8 reads as `_`, see
/// [`crate::source_text`]; unreadable files are skipped and counted in `skipped_files`), and applies
/// the compiled regex. It stops once the files read hold more matches than `limit`, so a common
/// pattern reads only the files its page needs and `total` is then a lower bound
/// (`total_is_partial`); a rare one is still searched for across the whole window. Supports
/// in-memory pagination via `cursor` / `next_cursor` on the same
/// `encode_in_memory(offset, generation)` scheme as `list_files`.
fn workspace_grep(
    ws: &Workspace,
    params: WorkspaceGrepParams,
    scope: Option<&crate::engine::scope::ChangeScope>,
    cancelled: &(dyn Fn() -> bool + Sync),
    out_of_time: &dyn Fn() -> bool,
) -> Result<WorkspaceGrepResponse, EngineError> {
    let (limit, limit_clamped) = search_limit(params.limit, SEARCH_LIMIT_DEFAULT);
    let generation = ws.cache_generation.load(Ordering::Relaxed);

    let (skip_files, skip_hits) = match params.cursor.as_ref() {
        Some(c) => {
            let (offset, snapshot_id) = c.decode_in_memory()?;
            if snapshot_id != generation {
                return Ok(WorkspaceGrepResponse {
                    total: None,
                    total_is_partial: false,
                    truncated: false,
                    truncated_reason: None,
                    budgeted: false,
                    limit_clamped,
                    hits: GrepHits(Vec::new()),
                    stale: Vec::new(),
                    next_cursor: None,
                    skipped_files: 0,
                    skipped_reasons: SkippedBreakdown::default(),
                    cursor_invalidated: true,
                    scope_files: None,
                    scope_importers_unknown: Vec::new(),
                    notice: ws.lifecycle_notice(),
                });
            }
            unpack_cursor(offset)
        }
        None => (0, 0),
    };

    // A literal pattern is escaped into the regex the rest of the sweep (and the trigram prefilter)
    // already understands; the response still echoes what the caller typed.
    let source = if params.literal {
        regex::escape(&params.pattern)
    } else {
        params.pattern.clone()
    };
    // Line-anchored like every grep: without `multi_line`, `^`/`$` match at the file's ends only.
    let re = regex::RegexBuilder::new(&source)
        .multi_line(true)
        .crlf(true)
        .build()
        .map_err(|e| {
            EngineError::invalid_argument(format!(
                "invalid regex: {}. Drop `regex` to search for the pattern as literal text.",
                crate::engine::quote::excerpt(&e.to_string())
            ))
        })
        .map(LineRegex::new)?;

    let literal = (params.literal || regex::escape(&params.pattern) == params.pattern)
        .then(|| Finder::new(params.pattern.as_bytes()).into_owned());

    let path = parse_path("code_grep", params.path.as_deref())?;
    let filters = Filters {
        tool: "code_grep",
        path: path.as_ref(),
        language: params.language.as_deref(),
    };

    let cache = ws.cache.load_full();

    let selected = |path: &RelPath, language: &str| {
        filters.path.as_ref().is_none_or(|f| f.matches(path.as_bytes()))
            && filters.language.is_none_or(|l| language == l)
            && crate::engine::changed::admits(scope, path)
    };
    let documents = crate::engine::grep_text::text_documents(ws, &cache, &selected);
    // Grep needs only path, language and indexed size — every one of them in the symbol-free file
    // view — so the candidate scan never decodes an outline however large the corpus is. Code first,
    // then the text documents, so a cursor's file index means the same file on every page.
    let candidates: Vec<(&RelPath, &crate::engine::l1_cache::FileMeta)> = cache
        .file_metas()
        .filter(|(path, meta)| selected(path, &meta.language))
        .chain(documents.iter().map(|(path, meta)| (path, meta)))
        .collect();
    if candidates.is_empty()
        && let Some(refusal) = crate::engine::filters::grep_selects_no_file(ws, &cache, &filters)
    {
        return Err(refusal);
    }

    let window = candidates.get(skip_files.min(candidates.len())..).unwrap_or(&[]);
    let (scanned, byte_budget_hit) = apply_byte_budget(window);

    let root = ws.root.as_path();
    let content = ContentSource::of(ws, "code_grep")?;
    let files = IndexedFiles::of(ws).at_content(content.as_ref());
    let paths: Vec<&RelPath> = scanned.iter().map(|(path, _)| *path).collect();
    // Documents have no bloom row: they sit after the code files and are always read.
    let code_files = scanned.partition_point(|(_, meta)| !meta.hash_hex.is_empty());
    // A scan holds the store's write side for its whole run: waiting for it would stall the first grep
    // after a change for as long as the scan takes. Without the view the sweep reads every file, which
    // is always correct, so a busy store only costs the prefilter.
    // A revision view's blooms describe its commit, which the working tree at `root` need not match.
    let index = (bloom_prefilter_enabled() && content.is_none())
        .then(|| ws.try_store_read().ok().and_then(|store| store.read_index_view()))
        .flatten();
    // Files the per-file trigram blooms prove cannot match are never opened. They keep their slot in
    // `paths` (counted as zero), so window order, `file_idx` and every cursor are those of the full sweep.
    let skip_of = |range: std::ops::Range<usize>| -> Option<Vec<bool>> {
        let index = index.as_ref()?;
        let code = range.start.min(code_files)..range.end.min(code_files);
        let entries: Vec<GrepEntry> = scanned[code]
            .iter()
            .map(|(path, meta)| GrepEntry {
                rel: (*path).clone(),
                hash_hex: meta.hash_hex.to_string(),
                size_bytes: meta.size_bytes,
                mtime_ns: meta.mtime_ns,
            })
            .collect();
        let mut skip = grep_skip(Some(std::sync::Arc::clone(index)), root, &source, &entries)?;
        skip.resize(range.len(), false);
        Some(skip)
    };
    let sweep = Sweep::new(files);
    let count_step = |range: std::ops::Range<usize>, first_skip: u32| {
        let skip = skip_of(range.clone());
        count_all(
            &sweep,
            &paths[range],
            skip.as_deref(),
            &re,
            literal.as_ref(),
            first_skip,
            cancelled,
        )
    };
    let counted = count_until_page_full(paths.len(), &count_step, skip_hits, limit, cancelled, out_of_time);
    if cancelled() {
        return Err(EngineError::Cancelled);
    }
    let Counted {
        counts,
        skipped: skipped_reasons,
        stopped_early,
        timed_out,
    } = counted;

    let total = counts.iter().fold(0u32, |acc, &c| acc.saturating_add(c));
    let counts_len = counts.len();

    let (selected, limit_resume) = select_hits(&counts, limit, skip_files, skip_hits);
    // Judged against the file the bytes were read from: an external path is not under `root`.
    let is_fresh = |file_idx: usize, file: &std::path::Path, bytes: &[u8]| {
        let meta = scanned[file_idx].1;
        meta.hash_hex.is_empty() || crate::engine::freshness::matches_index(meta.into(), file, bytes)
    };
    let (mut hits, hit_cursors) = materialize(files, &paths, &selected, &is_fresh, &re, params.context, skip_files);
    annotate_symbols(&cache, &mut hits);

    // A page cut by `limit` is paging and says so with its cursor alone. Files the byte budget
    // left unread are a cut the caller did not ask for, on whichever page it shows.
    let next_cursor = match (limit_resume, timed_out, byte_budget_hit) {
        (Some(offset), _, _) => Some(Cursor::encode_in_memory(offset, generation)),
        (None, true, _) => Some(Cursor::encode_in_memory(
            pack_cursor(skip_files + counts_len, 0),
            generation,
        )),
        (None, false, true) => Some(Cursor::encode_in_memory(
            pack_cursor(skip_files + scanned.len(), 0),
            generation,
        )),
        (None, false, false) => None,
    };
    let truncated_reason = truncation_of(byte_budget_hit, timed_out);

    // Rows are the text answer's plain block (ADR-0053).
    let budget = apply_budget_grep_rows(hits, params.max_tokens, ws.token_estimate());
    let (hits, budgeted, next_cursor) = if budget.budgeted {
        let kept = budget.items.len();
        let resume = hit_cursors
            .get(kept)
            .map(|&offset| Cursor::encode_in_memory(offset, generation));
        (budget.items, true, resume.or(next_cursor))
    } else {
        (budget.items, false, next_cursor)
    };

    let hits = GrepHits(hits);

    Ok(WorkspaceGrepResponse {
        total: next_cursor.is_some().then_some(total),
        total_is_partial: stopped_early || timed_out,
        truncated: truncated_reason.is_some(),
        truncated_reason,
        budgeted,
        limit_clamped,
        stale: hits.stale_files(),
        hits,
        next_cursor,
        skipped_files: skipped_reasons.total(),
        skipped_reasons,
        cursor_invalidated: false,
        scope_files: None,
        scope_importers_unknown: Vec::new(),
        notice: if timed_out {
            Some(time_budget_notice())
        } else {
            ws.lifecycle_notice()
        },
    })
}

/// Why the answer is cut, when it is: the time budget names the earlier cut point, so it wins over
/// the byte budget when both fired.
fn truncation_of(byte_budget_hit: bool, timed_out: bool) -> Option<GrepTruncation> {
    if timed_out {
        Some(GrepTruncation::TimeBudget)
    } else {
        byte_budget_hit.then_some(GrepTruncation::ByteBudget)
    }
}

/// The notice of a sweep the time budget stopped.
fn time_budget_notice() -> LifecycleNotice {
    LifecycleNotice {
        state: ("time_budget").to_string(),
        message: ("The search hit its time budget and stopped before reading every file. These are the \
                  matches in the files read so far: pass `next_cursor` to continue, or narrow with \
                  `path` or `language`.")
            .to_string(),
        retry: false,
    }
}

/// Operator kill switch for the trigram-bloom prefilter: `BASEMIND_GREP_BLOOM=0` forces the full
/// sweep. The prefilter never changes a result, so this exists for A/B timing and as an escape hatch.
fn bloom_prefilter_enabled() -> bool {
    crate::config::engine::with(|config| config.grep_bloom)
}

/// The in-memory cursor carries one `u64` offset, but grep must resume at a HIT, not at a file: a
/// single file can hold more matches than `limit`. A file-granular cursor would either replay that
/// file's leading hits forever (no forward progress) or drop its tail (silent loss). Packing
/// `(candidate index, hit ordinal within that file)` into the halves of the existing offset makes
/// both impossible without changing the cursor wire shape.
fn pack_cursor(file_idx: usize, hit_ordinal: u32) -> u64 {
    ((file_idx as u64) << 32) | u64::from(hit_ordinal)
}

fn unpack_cursor(offset: u64) -> (usize, u32) {
    ((offset >> 32) as usize, offset as u32)
}

/// Trim the candidate window to the leading run whose indexed sizes fit [`GREP_BYTE_BUDGET`].
/// Returns the slice to scan and whether anything was cut. At least one file always survives, so a
/// paging caller can never stall on a cursor that refuses to advance.
fn apply_byte_budget<'a, 'b>(
    window: &'a [(&'b RelPath, &'b crate::engine::l1_cache::FileMeta)],
) -> (&'a [(&'b RelPath, &'b crate::engine::l1_cache::FileMeta)], bool) {
    let mut used: u64 = 0;
    let mut end = window.len();
    for (i, (_, meta)) in window.iter().enumerate() {
        used = used.saturating_add(meta.size_bytes);
        if used > GREP_BYTE_BUDGET {
            end = i.max(1);
            break;
        }
    }
    (&window[..end], end < window.len())
}

/// Files counted together before the sweep checks whether the page is full. Fixed, so where a sweep
/// stops, and the partial `total` it then reports, is the same on every machine.
const COUNT_STEP_FILES: usize = 256;

/// What the counting pass read.
struct Counted {
    /// The match counts of the leading files of the window it reached, in window order.
    counts: Vec<u32>,
    /// Files among them that could not be searched, by why.
    skipped: SkippedBreakdown,
    /// It stopped before the end of the window because the page was full.
    stopped_early: bool,
    /// It stopped before the end of the window because `out_of_time` said so.
    timed_out: bool,
}

/// Count the window's `files` [`COUNT_STEP_FILES`] at a time with `count_step(range, skip_hits)`
/// ([`count_all`] over those files), stopping once the files counted hold more than `limit`
/// matches: the page and the cursor resuming after it are then fixed, and the files after them are
/// counted by the page that reads them. More than `limit`, not as many: a page of exactly `limit`
/// hits gets a cursor only when a further match is known. `skip_hits` applies to the first step.
///
/// Once `out_of_time` says so the sweep stops between steps, after the first: it never returns
/// without having read a step, so a paging caller always advances.
fn count_until_page_full(
    files: usize,
    count_step: &dyn Fn(std::ops::Range<usize>, u32) -> (Vec<u32>, SkippedBreakdown),
    skip_hits: u32,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
    out_of_time: &dyn Fn() -> bool,
) -> Counted {
    let mut counted = Counted {
        counts: Vec::with_capacity(files.min(COUNT_STEP_FILES)),
        skipped: SkippedBreakdown::default(),
        stopped_early: false,
        timed_out: false,
    };
    let mut matches: u64 = 0;
    for start in (0..files).step_by(COUNT_STEP_FILES) {
        if cancelled() {
            break;
        }
        if matches > limit as u64 {
            counted.stopped_early = true;
            break;
        }
        if start > 0 && out_of_time() {
            counted.timed_out = true;
            break;
        }
        let end = (start + COUNT_STEP_FILES).min(files);
        let (step, skipped) = count_step(start..end, if start == 0 { skip_hits } else { 0 });
        matches += step.iter().map(|&count| u64::from(count)).sum::<u64>();
        counted.counts.extend(step);
        counted.skipped += skipped;
    }
    counted
}

/// Count the matches in every scanned file, in parallel. Order-preserving: rayon's `map`/`collect`
/// keeps the input order, which the cursor arithmetic downstream relies on.
///
/// `skip_hits` discounts the matches the caller already consumed inside the file it resumed in, so
/// the totals mean "matches remaining from the cursor position", not "matches in the repo".
///
/// Also returns the files that could not be searched, by why: gone or leading out of the
/// repository, grown past the size bound, or opened and found unreadable. Once `cancelled` says so, no further file is read.
fn count_all(
    sweep: &Sweep<'_>,
    scanned: &[&RelPath],
    skip: Option<&[bool]>,
    re: &LineRegex,
    literal: Option<&Finder<'static>>,
    skip_hits: u32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> (Vec<u32>, SkippedBreakdown) {
    let searched: Vec<Result<u32, SkipReason>> = scanned
        .par_iter()
        .enumerate()
        .map(|(i, path)| {
            if cancelled() || skip.is_some_and(|s| s.get(i).copied().unwrap_or(false)) {
                return Ok(0);
            }
            match sweep.content() {
                Some(content) => with_content_bytes(content, path, |bytes| count_matches(bytes, re, literal)),
                None => with_indexed_bytes(sweep.path(path), sweep.max_file_bytes(), |bytes| {
                    count_matches(bytes, re, literal)
                }),
            }
        })
        .collect();
    let mut skipped = SkippedBreakdown::default();
    let mut counts = Vec::with_capacity(searched.len());
    for outcome in searched {
        counts.push(outcome.unwrap_or_else(|reason| {
            reason.tally(&mut skipped);
            0
        }));
    }
    if let Some(first) = counts.first_mut() {
        *first = first.saturating_sub(skip_hits);
    }
    (counts, skipped)
}

/// Largest read buffer a worker thread keeps between files. A bigger file still reads fine — its
/// buffer is dropped right after — so the sweep's resident scratch is bounded at
/// `threads x RETAINED_BUF_CAP` however large the corpus's biggest file is.
const RETAINED_BUF_CAP: usize = 1024 * 1024;

thread_local! {
    /// Per-thread read buffer: the sweep reads tens of thousands of files, and a fresh `String`
    /// allocation (plus a free) per file is pure allocator churn on the hot path.
    static READ_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Why an indexed file could not be searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipReason {
    /// Gone since the scan, or now leading out of the repository.
    Unavailable,
    /// Grown past `scan.max_file_bytes`.
    TooLarge,
    /// Present, but opening or reading it failed.
    Unreadable,
}

impl SkipReason {
    fn of(error: &std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::NotFound => Self::Unavailable,
            _ => Self::Unreadable,
        }
    }

    fn tally(self, into: &mut SkippedBreakdown) {
        match self {
            Self::Unavailable => into.unavailable += 1,
            Self::TooLarge => into.too_large += 1,
            Self::Unreadable => into.unreadable += 1,
        }
    }
}

/// Read an indexed file's raw bytes into the calling thread's reusable buffer and hand them to `f`.
/// Unreadable files (deleted since the scan, permission denied), a file that now leads out of
/// the repository (`file` is `None`) and one grown past `max_bytes` (`scan.max_file_bytes`, which
/// no indexed file exceeded when it was scanned) yield the [`SkipReason`] and are skipped rather
/// than failing the whole grep. Reading the bytes as text is the closure's concern, so a file that
/// cannot match is rejected on raw bytes without paying for UTF-8 validation.
fn with_indexed_bytes<R>(
    file: Option<std::path::PathBuf>,
    max_bytes: u64,
    f: impl FnOnce(&[u8]) -> R,
) -> Result<R, SkipReason> {
    let abs = file.ok_or(SkipReason::Unavailable)?;
    let read = |buf: &mut Vec<u8>| -> std::io::Result<bool> {
        let file = std::fs::File::open(&abs)?;
        buf.clear();
        if let Ok(meta) = file.metadata() {
            if meta.len() > max_bytes {
                return Ok(false);
            }
            buf.reserve(usize::try_from(meta.len()).unwrap_or(0).saturating_add(1));
        }
        file.take(max_bytes.saturating_add(1)).read_to_end(buf)?;
        Ok(buf.len() as u64 <= max_bytes)
    };
    READ_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        let outcome = read(&mut buf);
        let result = match outcome {
            Ok(true) => Ok(f(&buf)),
            Ok(false) => Err(SkipReason::TooLarge),
            Err(e) => {
                tracing::debug!(path = %abs.display(), error = %e, "workspace_grep: skipping unreadable file");
                Err(SkipReason::of(&e))
            }
        };
        if buf.capacity() > RETAINED_BUF_CAP {
            *buf = Vec::new();
        }
        result
    })
}

/// [`with_indexed_bytes`] for a file of a view that does not read the working tree: a revision's
/// blob or a host tree's bytes. A path absent from the view, an oversized blob, a cancelled read and
/// a failed read are skipped and counted as the working-tree reads are.
fn with_content_bytes<R>(content: &ContentSource, path: &RelPath, f: impl FnOnce(&[u8]) -> R) -> Result<R, SkipReason> {
    match content.read(path) {
        Ok(bytes) => Ok(f(&bytes)),
        Err(RevReadError::Absent) => Err(SkipReason::Unavailable),
        Err(RevReadError::TooLarge) => Err(SkipReason::TooLarge),
        Err(RevReadError::Cancelled) => Err(SkipReason::Unreadable),
        Err(RevReadError::Unreadable(error)) => {
            tracing::debug!(%path, %error, "workspace_grep: skipping unreadable source-tree blob");
            Err(SkipReason::Unreadable)
        }
    }
}

/// Matches of `re` in a file's bytes read as [`crate::source_text::as_text`]. A file the literal
/// prefilter rules out is a zero.
fn count_matches(bytes: &[u8], re: &LineRegex, literal: Option<&Finder<'static>>) -> u32 {
    if literal.is_some_and(|finder| rules_out(finder, bytes)) {
        return 0;
    }
    let source = crate::source_text::as_text(bytes);
    let text = lines_end_at_lf(re, &source);
    line_matches(re, &text).count().min(u32::MAX as usize) as u32
}

/// Whether the text of `bytes` cannot hold `finder`'s literal, judged on the raw bytes. The text
/// differs from them only where [`crate::source_text::STAND_IN`] replaced an invalid byte, so a
/// raw miss is decisive unless the literal holds the stand-in and the bytes are not UTF-8.
fn rules_out(finder: &Finder<'_>, bytes: &[u8]) -> bool {
    finder.find(bytes).is_none()
        && (!finder.needle().contains(&crate::source_text::STAND_IN) || std::str::from_utf8(bytes).is_ok())
}

/// A byte that is whitespace to the regex engine, matches `.` and ends no line.
const LONE_CR_STAND_IN: u8 = 0x0B;

/// A grep's compiled pattern, and whether a lone `\r` in a file is masked before matching it:
/// decided once per call from the parsed pattern, not once per file.
pub struct LineRegex {
    regex: Regex,
    masks_lone_cr: bool,
}

impl LineRegex {
    pub(crate) fn new(regex: Regex) -> Self {
        let masks_lone_cr = !names_carriage_return(regex.as_str());
        Self { regex, masks_lone_cr }
    }
}

impl std::ops::Deref for LineRegex {
    type Target = Regex;

    fn deref(&self) -> &Regex {
        &self.regex
    }
}

/// `source` as the text `re` is matched against, with the same offsets.
///
/// A line ends at `\n`, and a `\r` right before it belongs to the ending: the rule `code_read`,
/// the outline and `git_blame` number lines by, and the one hit lines are computed with here. The
/// CRLF-aware regex also anchors `^` and `$` at a `\r` that no `\n` follows, which would report a
/// line start or end in the middle of a line. Such a `\r` is text inside its line, so it is
/// swapped for a byte that ends no line before matching. Only a file that has one pays for the
/// copy, and a pattern that itself names `\r` (or the stand-in) is matched against the bytes as
/// they are.
fn lines_end_at_lf<'s>(re: &LineRegex, source: &'s str) -> std::borrow::Cow<'s, str> {
    let bytes = source.as_bytes();
    let lone = |at: &usize| bytes.get(at + 1) != Some(&b'\n');
    if !re.masks_lone_cr || !memchr::memchr_iter(b'\r', bytes).any(|at| lone(&at)) {
        return std::borrow::Cow::Borrowed(source);
    }
    let mut masked = bytes.to_vec();
    for at in memchr::memchr_iter(b'\r', bytes).filter(lone) {
        masked[at] = LONE_CR_STAND_IN;
    }
    // One ASCII byte replaced by another: still UTF-8.
    std::borrow::Cow::Owned(String::from_utf8(masked).unwrap_or_else(|_| source.to_string()))
}

/// Whether `pattern` tells a carriage return from the stand-in: either character itself or any
/// escape of it (`\r`, `\x0D`, `\x{0D}`, `\u000D`, `\v`, `\x0B`), alone or in a class, or a class
/// range holding one and not the other. Masking a lone `\r` as the stand-in would change what such
/// a pattern matches: `a\vb` would match `a\rb`. Decided on the parsed pattern, since the spellings
/// are many. A pattern that does not parse here is read as naming one, so its file is searched as
/// it is.
fn names_carriage_return(pattern: &str) -> bool {
    use regex_syntax::ast::{self, Ast, ClassSetItem, Visitor};

    fn is_either(c: char) -> bool {
        c == '\r' || c == char::from(LONE_CR_STAND_IN)
    }
    struct Names(bool);
    impl Visitor for Names {
        type Output = bool;
        type Err = std::convert::Infallible;
        fn finish(self) -> Result<bool, Self::Err> {
            Ok(self.0)
        }
        fn visit_pre(&mut self, ast: &Ast) -> Result<(), Self::Err> {
            if let Ast::Literal(literal) = ast {
                self.0 |= is_either(literal.c);
            }
            Ok(())
        }
        fn visit_class_set_item_pre(&mut self, item: &ClassSetItem) -> Result<(), Self::Err> {
            match item {
                ClassSetItem::Literal(literal) => self.0 |= is_either(literal.c),
                ClassSetItem::Range(range) => {
                    let holds = |c: char| (range.start.c..=range.end.c).contains(&c);
                    self.0 |= holds('\r') != holds(char::from(LONE_CR_STAND_IN));
                }
                _ => {}
            }
            Ok(())
        }
    }
    ast::parse::Parser::new()
        .parse(pattern)
        .map_or(true, |parsed| ast::visit(&parsed, Names(false)).unwrap_or(true))
}

/// The matches of `re` that lie on a line of `source`.
///
/// `^` and `$` anchor at every line, so an empty match is also found at the very end of a file
/// that ends in a newline: after the last line, at a line number the file does not have and
/// `code_read` refuses. The counting pass and the page are both built from this, so the two agree.
pub(crate) fn line_matches<'s>(re: &Regex, source: &'s str) -> impl Iterator<Item = regex::Match<'s>> {
    let past_the_last_line = source.ends_with('\n').then_some(source.len());
    re.find_iter(source)
        .filter(move |found| Some(found.start()) != past_the_last_line)
}

/// One file's contribution to the page: its index in the scanned window, how many of its matches the
/// cursor already consumed, and how many to emit.
struct Selection {
    file_idx: usize,
    hit_skip: u32,
    take: usize,
}

/// Walk the per-file counts in order and pick the files that fill the page, plus the packed cursor to
/// resume from when `limit` cut the result short.
fn select_hits(counts: &[u32], limit: usize, skip_files: usize, skip_hits: u32) -> (Vec<Selection>, Option<u64>) {
    let mut selected: Vec<Selection> = Vec::new();
    let mut remaining = limit;

    for (file_idx, &count) in counts.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let hit_skip = if file_idx == 0 { skip_hits } else { 0 };
        if remaining == 0 {
            return (selected, Some(pack_cursor(skip_files + file_idx, hit_skip)));
        }
        let take = (count as usize).min(remaining);
        selected.push(Selection {
            file_idx,
            hit_skip,
            take,
        });
        remaining -= take;
        if take < count as usize {
            let consumed = hit_skip.saturating_add(take as u32);
            return (selected, Some(pack_cursor(skip_files + file_idx, consumed)));
        }
    }
    (selected, None)
}

/// Each file is resolved and must still lie inside the repository: a hit carries file content, and
/// an indexed file can have been swapped for a link since the scan.
///
/// Re-read only the files that actually contribute to this page (at most `limit` of them, already
/// warm in the page cache from the counting pass) and build their hits. Flattened in window order,
/// so the page is deterministic and the cursors are monotonic.
///
/// Returns the hits alongside, for each hit, the packed cursor that resumes AT that hit — the token
/// budget uses it to page a dropped tail exactly.
///
/// `is_fresh(file_idx, file, bytes)` says whether the bytes just read from `file` are the content
/// the index holds for it; only then may a hit be laid over the indexed outline. A revision view's
/// blobs are the indexed content by construction, so they are always fresh.
fn materialize(
    files: IndexedFiles<'_>,
    scanned: &[&RelPath],
    selected: &[Selection],
    is_fresh: &(dyn Fn(usize, &std::path::Path, &[u8]) -> bool + Sync),
    re: &LineRegex,
    context: u32,
    skip_files: usize,
) -> (Vec<GrepHit>, Vec<u64>) {
    let per_file: Vec<Vec<(u64, GrepHit)>> = selected
        .par_iter()
        .map(|sel| {
            let path = scanned[sel.file_idx];
            let hits_of = |bytes: &[u8], fresh: bool| {
                let source = crate::source_text::as_text(bytes);
                collect_hits(path, &source, fresh, re, sel, context, skip_files + sel.file_idx)
            };
            match files.content {
                Some(content) => with_content_bytes(content, path, |bytes| hits_of(bytes, true)),
                None => {
                    let file = files.indexed_path(path);
                    with_indexed_bytes(file.clone(), files.max_file_bytes, |bytes| {
                        let fresh = file.as_deref().is_some_and(|file| is_fresh(sel.file_idx, file, bytes));
                        hits_of(bytes, fresh)
                    })
                }
            }
            .unwrap_or_default()
        })
        .collect();

    let total: usize = per_file.iter().map(Vec::len).sum();
    let mut hits = Vec::with_capacity(total);
    let mut cursors = Vec::with_capacity(total);
    for file_hits in per_file {
        for (cursor, hit) in file_hits {
            hits.push(hit);
            cursors.push(cursor);
        }
    }
    (hits, cursors)
}

fn collect_hits(
    path: &RelPath,
    source: &str,
    source_fresh: bool,
    re: &LineRegex,
    sel: &Selection,
    context: u32,
    global_file_idx: usize,
) -> Vec<(u64, GrepHit)> {
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(memchr::memchr_iter(b'\n', source.as_bytes()).map(|pos| pos + 1))
        .collect();
    let line_count = line_starts.len() - usize::from(source.ends_with('\n'));
    let context = context as usize;
    // Lines before this index are shown by an earlier hit of the page, as its line or its context.
    let mut shown_until = 0usize;

    let mut out = Vec::with_capacity(sel.take);
    let text = lines_end_at_lf(re, source);
    let line_of = |byte: usize| line_starts.partition_point(|&ls| ls <= byte).saturating_sub(1);
    // Every match of the file is walked, the skipped ones too, so whether a match shares its line
    // is decided over the file and not over this page.
    let mut matches = line_matches(re, &text).enumerate().peekable();
    let mut previous_line: Option<usize> = None;
    while let Some((ordinal, mat)) = matches.next() {
        if out.len() >= sel.take {
            break;
        }
        let match_start = mat.start();
        let line_idx = line_of(match_start);
        let shares_line = previous_line == Some(line_idx)
            || matches
                .peek()
                .is_some_and(|(_, next)| line_of(next.start()) == line_idx);
        previous_line = Some(line_idx);
        if ordinal < sel.hit_skip as usize {
            continue;
        }
        let line_start_byte = line_starts[line_idx];
        let line = line_text(source, &line_starts, line_idx);

        // A window stops before the next hit of the page, which writes its own line and the lines
        // after it, so each context line is carried by one hit and the budget charges it once.
        let next_hit_line = (out.len() + 1 < sel.take)
            .then(|| matches.peek().map(|(_, next)| line_of(next.start())))
            .flatten();
        let context_line = |idx: usize| clip_line(line_text(source, &line_starts, idx), 0, 0);
        let before_from = line_idx.saturating_sub(context).max(shown_until).min(line_idx);
        let after_to = (line_idx + 1 + context)
            .min(line_count)
            .min(next_hit_line.unwrap_or(usize::MAX))
            .max(line_idx + 1);
        let context_before: Vec<String> = (before_from..line_idx).map(context_line).collect();
        let context_after: Vec<String> = (line_idx + 1..after_to).map(context_line).collect();
        shown_until = shown_until.max(after_to);

        out.push((
            pack_cursor(global_file_idx, ordinal as u32),
            GrepHit {
                path: path.clone(),
                line: (line_idx as u32) + 1,
                column: (match_start - line_start_byte) as u32 + 1,
                write_column: shares_line || line.len() > LINE_TEXT_MAX,
                text: clip_line(line, match_start - line_start_byte, mat.len()),
                symbol: None,
                context_before,
                context_after,
                start_byte: match_start as u32,
                stale: !source_fresh,
            },
        ));
    }
    out
}

/// Which of `entries` provably cannot match the grep `pattern` (`true` = skip), per the per-file
/// trigram blooms of the index `idx`. `None` means "no prefilter available" (no index, or a
/// pattern with no required literal): the caller then sweeps every file, which is always correct.
pub(crate) fn grep_skip(
    idx: Option<std::sync::Arc<dyn crate::index::view::IndexView>>,
    root: &std::path::Path,
    pattern: &str,
    entries: &[GrepEntry],
) -> Option<Vec<bool>> {
    let idx = idx?;
    let needle = crate::index::grep_bloom::Needle::compile(pattern)?;
    Some(idx.grep_skip_verdicts(root, entries, &needle))
}

#[cfg(test)]
#[path = "code_grep_tests.rs"]
mod tests;
