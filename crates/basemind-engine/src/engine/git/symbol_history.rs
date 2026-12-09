//! `symbol_history`: tree-sitter × git — the commits where a named symbol's body fingerprint
//! changed (or where it was introduced / removed).
//!
//! One call inspects a window of the commits touching the file, newest first, starting at the commit
//! offset its cursor carries. A window that ends before the history does hands back a cursor to the
//! commit after it, so every change back to the introduction is reachable however many commits lie in
//! between; a page can then be short, or empty, and still not be the last.
//!
//! Two things carry the walk past a name: a file rename (followed unconditionally) and, with
//! `follow_moves`, a definition moved to another file in the same commit, paired by an equal body
//! fingerprint. Either way the walk continues on the commit before the move, on the file it came
//! from, with the cursor naming that file so a later page reads the same one.

use super::by_path::MATCHED_EARLIER;
use super::common::{LOG_WALK_MAX, head_sha, head_snapshot_id, require_git_repo};
use super::file::{detect_lang, working_tree_outline};
use super::fingerprint::{
    HashMode, outline_entry_for_blob, parse_hash_mode, symbol_body_fingerprint, symbol_fingerprint,
};
use super::log::{touching_page, walk_cursor_at};
use crate::engine::cursor::Segment;
use crate::engine::error::EngineError;
use crate::engine::pick::{SignatureKey, occurrence_of, pick_symbol, signature_key};
use crate::engine::types::SPAN_LIMIT;
use crate::engine::types::code::{kind_to_str, parse_kind};
use crate::engine::types::git::{SymbolHistoryEntry, SymbolHistoryParams, SymbolHistoryResponse};
use crate::engine::workspace::Workspace;
use crate::extract::{Symbol, SymbolKind};
use crate::path::RelPath;

/// How many files one commit's move detection inspects. A commit that touched thousands of files
/// still answers in bounded time; the definition is normally among the few it rewrote.
const MOVE_FILES_MAX: usize = 32;

/// How many renames or moves one page follows before it hands the rest to the cursor. A chain that
/// long is not a history a reader is following; the cap only bounds the work.
const TRANSITIONS_MAX: usize = 8;

/// A definition as the walk follows it through one file: its name there, and the identity that names
/// it among the same-named definitions (a signature when it has one, a position when it does not).
#[derive(Clone)]
struct Seg {
    path: RelPath,
    name: String,
    kind: Option<SymbolKind>,
    occurrence: usize,
    signature: Option<SignatureKey>,
    /// The commit that introduced this name (a file rename or a definition moved in). The walk skips
    /// it on this file, so the move is not reported as an introduction or a removal.
    anchor: Option<String>,
}

impl Seg {
    fn wire(&self) -> Segment {
        Segment {
            path: self.path.clone(),
            name: self.name.clone(),
            kind: self.kind.map(|kind| kind_to_str(kind).to_string()),
            occurrence: self.occurrence as u64,
            signature: self
                .signature
                .as_ref()
                .map(|key| (key.signature.clone(), key.container.clone(), key.position as u64)),
            anchor: self.anchor.clone(),
        }
    }

    fn from_wire(segment: Segment) -> Result<Self, EngineError> {
        let kind = segment.kind.as_deref().map(parse_kind).transpose()?;
        Ok(Self {
            path: segment.path,
            name: segment.name,
            kind,
            occurrence: usize::try_from(segment.occurrence).unwrap_or(usize::MAX),
            signature: segment.signature.map(|(signature, container, position)| SignatureKey {
                signature,
                container,
                position: usize::try_from(position).unwrap_or(usize::MAX),
            }),
            anchor: segment.anchor,
        })
    }
}

/// The definition's state on the older side of a commit: whether it existed and with what body.
#[derive(Clone)]
struct Prev {
    existed: bool,
    fp: Option<Vec<u8>>,
}

/// One walk, across the file segments it follows. `entries` is built oldest-first and reversed at
/// the end; each entry names the segment and the offset in that file's history it stands at, so a
/// page cut there can hand back a cursor that resumes in the same list.
struct Walk<'a> {
    ws: &'a Workspace,
    repo: &'a crate::git::Repo,
    head: &'a str,
    issued: Option<u32>,
    hash_mode: HashMode,
    follow_moves: bool,
    window: usize,
    segments: Vec<Seg>,
    entries: Vec<(usize, usize, SymbolHistoryEntry)>,
    defined: bool,
    inspected: usize,
    notes: Option<String>,
    /// Where a later page continues: the segment and the offset in its history.
    continuation: Option<(usize, usize)>,
    snapshot: Option<u32>,
}

impl Walk<'_> {
    /// Process one window of `segments[index]` from `offset`, pushing its changes oldest-first and
    /// returning the definition's state just older than the window, which the caller compares its
    /// own oldest commit against.
    fn segment(&mut self, index: usize, offset: usize, depth: usize) -> Result<Prev, EngineError> {
        let seg = self.segments[index].clone();
        let (found, snapshot) = touching_page(self.ws, self.head, self.issued, &seg.path, offset, self.window + 1)?;
        self.snapshot.get_or_insert(snapshot);
        let mut commits = found.commits;
        let beyond = (commits.len() > self.window).then(|| commits.split_off(self.window));
        let next_touching = beyond.and_then(|rest| rest.first().map(|(offset, commit)| (*offset, commit.sha.clone())));
        let span_ran_out = next_touching.is_none() && found.resume.is_some();
        let older = next_touching.or_else(|| found.resume.clone());
        // The transition commit itself touches the file it moved the definition out of; it is the
        // state before the move, not a change. Commits newer than it belong to the other file's
        // present, not this one's history: the walk starts strictly older than the anchor. When the
        // window starts past the anchor (a later page), the anchor is not in it and the commits are
        // kept only when they are its ancestors.
        if let Some(anchor) = &seg.anchor {
            match commits.iter().position(|(_, commit)| &commit.sha == anchor) {
                Some(at) => {
                    commits.drain(..=at);
                }
                None => {
                    commits.retain(|(_, commit)| &commit.sha != anchor && self.repo.is_ancestor(&commit.sha, anchor))
                }
            }
        }

        let seed_sha = if commits.is_empty() {
            older
                .as_ref()
                .map(|(_, sha)| sha.clone())
                .or_else(|| match seg.anchor.as_deref() {
                    Some(anchor) => self
                        .repo
                        .first_parent(anchor)
                        .map_err(|e| EngineError::internal(format!("parent: {e}")))
                        .ok()
                        .flatten(),
                    None => None,
                })
        } else if span_ran_out {
            let oldest = commits.last().expect("a non-empty window").1.sha.clone();
            self.repo
                .first_parent(&oldest)
                .map_err(|e| EngineError::internal(format!("parent: {e}")))?
        } else {
            older.as_ref().map(|(_, sha)| sha.clone())
        };
        let seed = match seed_sha {
            Some(sha) => self.fingerprint_at(&sha, &seg)?,
            None => None,
        };

        let mut prev = Prev {
            existed: seed.is_some(),
            fp: seed,
        };
        let mut followed = false;
        for (position, commit) in commits.iter().rev() {
            self.inspected += 1;
            let fp = self.fingerprint_at(&commit.sha, &seg)?;
            self.defined |= fp.is_some();
            if !prev.existed && fp.is_some() && depth < TRANSITIONS_MAX {
                let (home, note) = self.transition(commit, &seg, fp.as_deref())?;
                if note.is_some() {
                    self.notes = note;
                }
                if let Some(home) = home {
                    let home_index = self.push(home);
                    prev = self.segment(home_index, 0, depth + 1)?;
                    followed = true;
                }
            }
            let change = match (prev.existed, fp.as_ref()) {
                (false, Some(_)) => Some("introduced"),
                (true, None) => Some("removed"),
                (true, Some(curr)) => (prev.fp.as_deref() != Some(curr.as_slice())).then_some("modified"),
                (false, None) => None,
            };
            if let Some(change) = change {
                self.entries.push((
                    index,
                    *position,
                    SymbolHistoryEntry {
                        sha: super::common::abbreviated_sha(commit.sha.clone()),
                        summary: commit.summary.clone(),
                        author: commit.author.clone(),
                        author_time_unix: commit.author_time_unix,
                        change: change.to_string(),
                    },
                ));
            }
            prev = Prev {
                existed: fp.is_some(),
                fp,
            };
        }
        // A move followed inside this window made the rest of this file's history irrelevant (the
        // definition did not exist there), so only a window that did not follow one continues.
        if !followed && let Some((position, _)) = older {
            self.continuation = Some((index, position));
        }
        Ok(prev)
    }

    fn push(&mut self, seg: Seg) -> usize {
        self.segments.push(seg);
        self.segments.len() - 1
    }

    /// The file the definition came from at `commit`, when it did not exist one commit earlier:
    /// the file the commit renamed into `seg.path`, or, with `follow_moves`, a file where the same
    /// body disappeared in this commit. The note is set when such a home exists but the flag does
    /// not follow it, so the answer says why it stops there.
    fn transition(
        &self,
        commit: &crate::git::CommitInfo,
        seg: &Seg,
        fp: Option<&[u8]>,
    ) -> Result<(Option<Seg>, Option<String>), EngineError> {
        let renamed = self
            .repo
            .renamed_from(&commit.sha, &seg.path)
            .map_err(|e| EngineError::internal(format!("rename detection: {e}")))?;
        if let Some(path) = renamed {
            return Ok((
                Some(Seg {
                    path,
                    anchor: Some(commit.sha.clone()),
                    ..seg.clone()
                }),
                None,
            ));
        }
        let Some(fp) = fp else {
            return Ok((None, None));
        };
        let Some(home) = self.moved_from(commit, seg, fp)? else {
            return Ok((None, None));
        };
        if self.follow_moves {
            return Ok((Some(home), None));
        }
        Ok((
            None,
            Some(format!(
                "the history stops at {}: a definition with the same body was removed from `{}` in this \
                 commit. Pass `follow_moves` (CLI `--follow-moves`) to follow it there.",
                super::common::abbreviated_sha(commit.sha.clone()),
                home.path
            )),
        ))
    }

    /// A file where a definition with body `fp` disappeared in `commit`, with its name and identity
    /// in the parent revision (where the older commits define it).
    fn moved_from(&self, commit: &crate::git::CommitInfo, seg: &Seg, fp: &[u8]) -> Result<Option<Seg>, EngineError> {
        let Some(parent) = self
            .repo
            .first_parent(&commit.sha)
            .map_err(|e| EngineError::internal(format!("parent: {e}")))?
        else {
            return Ok(None);
        };
        let files = self
            .repo
            .commit_files_uncached(&commit.sha)
            .map_err(|e| EngineError::internal(format!("changed files: {e}")))?;
        let seg_lang = detect_lang(self.ws, &seg.path);
        let mut checked = 0usize;
        // A body alone is not an identity: identical boilerplate in another language, or another
        // kind of definition, is not this one. A same-named candidate wins over an earlier
        // fingerprint match in another file.
        let mut fallback: Option<Seg> = None;
        for (path, kind) in files {
            if path == seg.path || kind == crate::git::ChangeKind::Deleted || checked == MOVE_FILES_MAX {
                continue;
            }
            checked += 1;
            let Some(lang) = detect_lang(self.ws, &path) else {
                continue;
            };
            if Some(lang) != seg_lang {
                continue;
            }
            let Some((parent_bytes, parent_oid)) = self
                .repo
                .read_blob_at_rev_with_oid(&parent, &path)
                .map_err(|e| EngineError::internal(format!("blob: {e}")))?
            else {
                continue;
            };
            let Some(parent_entry) = outline_entry_for_blob(&self.ws.outline_cache, parent_oid, lang, parent_bytes)
            else {
                continue;
            };
            let symbols = &parent_entry.map.symbols;
            for symbol in symbols {
                if seg.kind.is_some_and(|kind| symbol.kind != kind) {
                    continue;
                }
                if symbol_body_fingerprint(&parent_entry, symbol, lang, self.hash_mode).as_deref() != Some(fp) {
                    continue;
                }
                if self.still_defined_at(&commit.sha, &path, lang, symbol, fp)? {
                    continue;
                }
                let same_name: Vec<&Symbol> = symbols
                    .iter()
                    .filter(|candidate| candidate.name == symbol.name && candidate.kind == symbol.kind)
                    .collect();
                let home = Seg {
                    path: path.clone(),
                    name: symbol.name.clone(),
                    kind: Some(symbol.kind),
                    occurrence: occurrence_of(symbols, &same_name, symbol),
                    signature: Some(signature_key(symbols, &same_name, symbol)),
                    anchor: Some(commit.sha.clone()),
                };
                if home.name == seg.name {
                    return Ok(Some(home));
                }
                fallback.get_or_insert(home);
            }
        }
        Ok(fallback)
    }

    /// Whether the definition `symbol` (same name, kind and body) is still in `path` at `rev`. A
    /// definition the commit rewrote rather than removed stays where it is.
    fn still_defined_at(
        &self,
        rev: &str,
        path: &RelPath,
        lang: crate::lang::LangId,
        symbol: &Symbol,
        fp: &[u8],
    ) -> Result<bool, EngineError> {
        let Some((bytes, oid)) = self
            .repo
            .read_blob_at_rev_with_oid(rev, path)
            .map_err(|e| EngineError::internal(format!("blob: {e}")))?
        else {
            return Ok(false);
        };
        let Some(entry) = outline_entry_for_blob(&self.ws.outline_cache, oid, lang, bytes) else {
            return Ok(false);
        };
        Ok(entry.map.symbols.iter().any(|candidate| {
            candidate.name == symbol.name
                && candidate.kind == symbol.kind
                && symbol_body_fingerprint(&entry, candidate, lang, self.hash_mode).as_deref() == Some(fp)
        }))
    }

    fn fingerprint_at(&self, sha: &str, seg: &Seg) -> Result<Option<Vec<u8>>, EngineError> {
        let Some(lang) = detect_lang(self.ws, &seg.path) else {
            return Ok(None);
        };
        let blob = self
            .repo
            .read_blob_at_rev_with_oid(sha, &seg.path)
            .map_err(|e| EngineError::internal(format!("blob: {e}")))?;
        Ok(blob.and_then(|(bytes, oid)| {
            outline_entry_for_blob(&self.ws.outline_cache, oid, lang, bytes).and_then(|entry| {
                symbol_fingerprint(
                    &entry,
                    &seg.name,
                    seg.kind,
                    seg.occurrence,
                    seg.signature.as_ref(),
                    lang,
                    self.hash_mode,
                )
            })
        }))
    }
}

/// The working-tree definition a symbol history was pinned to, as the answer reports it.
#[derive(Default, Clone)]
struct PinnedIdentity {
    symbol_id: Option<String>,
    qualified_name: Option<String>,
    span: Option<crate::engine::types::code::SymbolSpan>,
}

/// The `symbol_history` operation; see the module documentation.
pub(super) fn run_symbol_history(
    ws: &Workspace,
    params: SymbolHistoryParams,
) -> Result<SymbolHistoryResponse, EngineError> {
    let repo = require_git_repo(ws)?;
    let kind = params.kind.as_deref().map(parse_kind).transpose()?;
    let encoding = params.encoding;
    let limit = params.limit.unwrap_or(20).min(100) as usize;
    let lang = detect_lang(ws, &params.path).ok_or_else(|| {
        EngineError::invalid_argument(format!(
            "`git_log`: `{}` is not in a language whose symbols have a history; locate it with `find_files`",
            crate::engine::quote::excerpt(&params.path.to_string())
        ))
    })?;
    let hash_mode = match params.hash_mode.as_deref() {
        Some(s) => parse_hash_mode(s)?,
        None => HashMode::Normalized,
    };

    // Which of the file's same-named definitions is meant. Line numbers differ at every revision,
    // so the choice is carried through history by signature and position, counted in the file as it
    // is now. A file the working tree no longer has (deleted, renamed) has no outline to choose
    // from and keeps the first. So does a symbol the working tree no longer defines: its history is
    // still there to read, and only a name no inspected commit defines either is a mistake in the
    // call.
    let mut absent_now: Option<EngineError> = None;
    let mut identity = PinnedIdentity::default();
    let (occurrence, signature) = match working_tree_outline(ws, "git_log", &params.path, lang)? {
        Some((l1, source)) => {
            let defined_now = l1
                .symbols
                .iter()
                .any(|symbol| symbol.name == params.name && kind.is_none_or(|wanted| symbol.kind == wanted));
            match pick_symbol(
                "git_log",
                &params.path,
                None,
                &l1.symbols,
                Some(source.as_slice()),
                &params.name,
                kind,
                params.line,
            ) {
                Ok(picked) => {
                    let same_name: Vec<&Symbol> = l1
                        .symbols
                        .iter()
                        .filter(|s| s.name == params.name && kind.is_none_or(|wanted| s.kind == wanted))
                        .collect();
                    let key = signature_key(&l1.symbols, &same_name, picked.symbol);
                    identity = identity_of(&l1, picked.symbol, encoding, source.as_slice());
                    (picked.occurrence, Some(key))
                }
                Err(error) if !defined_now && params.line.is_none() => {
                    absent_now = Some(error);
                    (0, None)
                }
                Err(error) => return Err(error),
            }
        }
        None => {
            absent_now = pick_symbol("git_log", &params.path, None, &[], None, &params.name, kind, None).err();
            (0, None)
        }
    };

    let head = head_sha(repo)?;
    let invalidated = || {
        Ok(SymbolHistoryResponse {
            kind: kind.map(|k| kind_to_str(k).to_string()),
            symbol_id: identity.symbol_id.clone(),
            qualified_name: identity.qualified_name.clone(),
            span: identity.span.clone(),
            commits_inspected: None,
            history: Vec::new(),
            unmatched: None,
            notes: None,
            budgeted: false,
            truncated: false,
            truncated_reason: None,
            next_cursor: None,
            cursor_invalidated: true,
        })
    };

    // The cursor is an offset, newest first, and whether a commit on an earlier page defined the
    // name. It may also name the file the walk had followed back to; without one the walk starts on
    // the file the call names, with the definition the working tree picked.
    let Some((packed, issued, carried)) = walk_cursor_at(params.cursor.as_ref(), &head)? else {
        return invalidated();
    };
    let start = usize::try_from(packed & !MATCHED_EARLIER).unwrap_or(usize::MAX);
    let defined_earlier = packed & MATCHED_EARLIER != 0;
    let first = match carried {
        Some(segment) => Seg::from_wire(segment)?,
        None => Seg {
            path: params.path.clone(),
            name: params.name.clone(),
            kind,
            occurrence,
            signature,
            anchor: None,
        },
    };

    let window = limit.saturating_add(1).saturating_mul(4).min(LOG_WALK_MAX);
    let mut walk = Walk {
        ws,
        repo,
        head: &head,
        issued,
        hash_mode,
        follow_moves: params.follow_moves,
        window,
        segments: vec![first],
        entries: Vec::new(),
        defined: defined_earlier,
        inspected: 0,
        notes: None,
        continuation: None,
        snapshot: None,
    };
    let _ = walk.segment(0, start, 0)?;
    let snapshot = walk.snapshot.unwrap_or_else(|| head_snapshot_id(&head));

    let mut entries = walk.entries;
    entries.reverse();
    let limited: Vec<SymbolHistoryEntry> = entries.iter().take(limit).map(|(_, _, entry)| entry.clone()).collect();
    let budget = crate::engine::budget::apply_budget(limited, params.max_tokens, ws.token_estimate());
    let (page, budgeted) = (budget.items, budget.budgeted);
    // The next page starts at the first change this one left out, or past the window when the
    // window held no more changes and the history goes on.
    let left_out = (page.len() < entries.len()).then(|| (entries[page.len()].0, entries[page.len()].1));
    let next = left_out.or(walk.continuation);
    let defined = walk.defined;
    // A name the working tree does not define and no commit inspected so far defines either: the
    // last page says it is a mistake in the call, and every page before it says why it is empty.
    let unmatched = match absent_now.filter(|_| !defined) {
        Some(error) if next.is_none() => return Err(error),
        Some(error) => Some(format!(
            "{}. No commit inspected so far defines it either; `next_cursor` looks further back.",
            error
        )),
        None => None,
    };
    let window_edge = walk.continuation.is_some() && left_out.is_none();
    let truncated_reason = if window_edge {
        Some(SPAN_LIMIT)
    } else if repo.is_shallow() {
        Some("shallow_clone")
    } else {
        None
    };
    Ok(SymbolHistoryResponse {
        kind: kind.map(|k| kind_to_str(k).to_string()),
        symbol_id: identity.symbol_id,
        qualified_name: identity.qualified_name,
        span: identity.span,
        commits_inspected: next.map(|_| u32::try_from(walk.inspected).unwrap_or(u32::MAX)),
        history: page,
        unmatched,
        notes: walk.notes,
        budgeted,
        truncated: truncated_reason.is_some(),
        truncated_reason: truncated_reason.map(str::to_string),
        next_cursor: next.map(|(segment, offset)| {
            let carried = if defined { MATCHED_EARLIER } else { 0 };
            crate::engine::cursor::Cursor::encode_in_memory_at(
                offset as u64 | carried,
                snapshot,
                Some(walk.segments[segment].wire()),
            )
        }),
        cursor_invalidated: false,
    })
}

/// The identity of the picked working-tree definition: its stable id, qualified name and full span,
/// as `code_outline` reports them.
fn identity_of(
    l1: &crate::extract::FileMapL1,
    symbol: &Symbol,
    encoding: crate::engine::types::code::Encoding,
    source: &[u8],
) -> PinnedIdentity {
    let Some(at) = l1.symbols.iter().position(|candidate| std::ptr::eq(candidate, symbol)) else {
        return PinnedIdentity::default();
    };
    let ids = crate::extract::symbol_id::symbol_ids(&l1.language, &l1.symbols);
    PinnedIdentity {
        symbol_id: ids.get(at).cloned(),
        qualified_name: symbol.scope.qualified_name.clone(),
        span: symbol
            .scope
            .has_span()
            .then(|| crate::engine::types::code::SymbolSpan::at(&symbol.scope, source, encoding)),
    }
}
