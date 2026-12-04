//! `Workspace::change_impact`: the symbols two revisions differ in. Both sides are read from git
//! objects and outlined on the spot, so the answer does not depend on the working tree or on the
//! index. A diff hunk is joined with the span of each symbol it overlaps; a symbol whose text only
//! differs in comments and whitespace is `format_only`, not an edit of the file's API.

use std::collections::VecDeque;

use ahash::AHashMap;

use crate::engine::error::EngineError;
use crate::engine::git::common::normalize_for_history;
use crate::engine::scope::{ChangeBase, ChangeSpec};
use crate::engine::types::change_impact::{
    ChangeImpact, ChangedFile, ChangedSymbol, HunkRange, LineSpan, SymbolChangeKind,
};
use crate::engine::types::code::kind_to_str;
use crate::engine::workspace::Workspace;
use crate::extract::{Symbol, SymbolKind};
use crate::git::{DIFF_SIDE_MAX_BYTES, Hunk, Repo};
use crate::lang::LangId;
use crate::path::RelPath;

/// Changed symbols one answer lists before it is cut.
const SYMBOLS_MAX: usize = 5_000;
/// Changed files one answer compares before it is cut.
const FILES_MAX: usize = 10_000;

impl Workspace {
    /// The symbols the change `A..B` (trees of the two revisions) or `A...B` (the merge base of the
    /// two against `B`) touches. A change against the working tree is refused: it has no head
    /// revision to read.
    pub fn change_impact(&self, change: &str) -> Result<ChangeImpact, EngineError> {
        let repo = self
            .repo
            .as_ref()
            .ok_or_else(|| EngineError::unavailable("`code impact --symbols` needs a git repository"))?;
        let (base, head) = revisions(repo, change)?;
        let paths = repo.changed_paths_between(&base, &head)?;
        let mut out = ChangeImpact {
            base: base.clone(),
            head: head.clone(),
            files: Vec::new(),
            symbols: Vec::new(),
            unresolved_languages: Vec::new(),
            truncated: paths.len() > FILES_MAX,
            notes: Vec::new(),
        };
        for path in paths.into_iter().take(FILES_MAX) {
            let Some(rel) = path.as_str().filter(|_| !path.is_external()) else {
                continue;
            };
            let old = repo.read_blob_at_rev(&base, rel)?;
            let new = repo.read_blob_at_rev(&head, rel)?;
            out.files.push(ChangedFile {
                path: path.clone(),
                status: match (&old, &new) {
                    (None, _) => "added",
                    (_, None) => "deleted",
                    _ => "modified",
                },
            });
            let Some(lang) = self.detect_lang(rel) else {
                note_unresolved(&mut out.unresolved_languages, rel);
                continue;
            };
            if [&old, &new]
                .into_iter()
                .flatten()
                .any(|b| b.len() as u64 > DIFF_SIDE_MAX_BYTES)
            {
                out.notes.push(format!(
                    "{path}: over the comparison size ceiling, symbols not compared"
                ));
                continue;
            }
            let hunks = repo
                .diff_file(&base, &head, rel)?
                .map(|diff| diff.hunks)
                .unwrap_or_default();
            match symbol_changes(&path, lang, old.as_deref(), new.as_deref(), &hunks) {
                Ok(found) => out.symbols.extend(found),
                Err(reason) => out.notes.push(format!("{path}: {reason}")),
            }
            if out.symbols.len() > SYMBOLS_MAX {
                out.symbols.truncate(SYMBOLS_MAX);
                out.truncated = true;
                break;
            }
        }
        out.files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }
}

/// The base and head commits of `change`.
fn revisions(repo: &Repo, change: &str) -> Result<(String, String), EngineError> {
    let spec = ChangeSpec::parse(change)?;
    if spec.importers {
        return Err(EngineError::invalid_argument(
            "`code impact --symbols`: drop `+importers`; impact already walks the importers of the change",
        ));
    }
    let resolve = |rev: &str| {
        repo.resolve_rev(rev).map_err(|error| {
            EngineError::invalid_argument(format!("`{rev}` does not name a revision in this repository ({error})"))
        })
    };
    match spec.base {
        ChangeBase::Range { from, to } => Ok((resolve(&from)?, resolve(&to)?)),
        ChangeBase::MergeBase { from, to } => {
            let base = repo.merge_base(&from, &to)?.ok_or_else(|| {
                EngineError::invalid_argument(format!(
                    "`{from}` and `{to}` share no commit, so `{from}...{to}` has no merge base; pass `{from}..{to}`"
                ))
            })?;
            Ok((base, resolve(&to)?))
        }
        ChangeBase::WorkingTree(_) | ChangeBase::Staged => Err(EngineError::invalid_argument(
            "`code impact --symbols` compares two revisions: pass `--diff A..B` or `--diff A...B`",
        )),
    }
}

/// The extension (else the file name) of a file no outline exists for, once.
fn note_unresolved(unresolved: &mut Vec<String>, rel: &str) {
    let file = rel.rsplit('/').next().unwrap_or(rel);
    let label = file.rsplit_once('.').map_or(file, |(_, ext)| ext).to_string();
    if let Err(at) = unresolved.binary_search(&label) {
        unresolved.insert(at, label);
    }
}

/// One side of a file: its text and outline.
struct Side<'a> {
    source: &'a [u8],
    symbols: Vec<Symbol>,
    newlines: Vec<usize>,
}

impl<'a> Side<'a> {
    fn of(lang: LangId, source: Option<&'a [u8]>) -> Result<Option<Self>, String> {
        let Some(source) = source else {
            return Ok(None);
        };
        let symbols = crate::extract::l1::extract_l1(lang, source)
            .map_err(|error| format!("outline failed: {error}"))?
            .symbols;
        let newlines = memchr::memchr_iter(b'\n', source).collect();
        Ok(Some(Self {
            source,
            symbols,
            newlines,
        }))
    }

    fn text(&self, symbol: &Symbol) -> &[u8] {
        self.source
            .get(symbol.start_byte as usize..symbol.end_byte as usize)
            .unwrap_or_default()
    }

    fn span(&self, symbol: &Symbol) -> LineSpan {
        let line = |offset: usize| self.newlines.partition_point(|&at| at < offset) as u32 + 1;
        let end = (symbol.end_byte as usize)
            .saturating_sub(1)
            .max(symbol.start_byte as usize);
        LineSpan {
            start: line(symbol.start_byte as usize),
            end: line(end),
        }
    }
}

/// The symbols of one file that differ between its two sides. Symbols pair by name and kind, in
/// order, so a renamed symbol is one removed and one added.
fn symbol_changes(
    path: &RelPath,
    lang: LangId,
    old: Option<&[u8]>,
    new: Option<&[u8]>,
    hunks: &[Hunk],
) -> Result<Vec<ChangedSymbol>, String> {
    let (old, new) = (Side::of(lang, old)?, Side::of(lang, new)?);
    let mut unmatched: AHashMap<(&str, SymbolKind), VecDeque<usize>> = AHashMap::new();
    if let Some(side) = &old {
        for (index, symbol) in side.symbols.iter().enumerate() {
            unmatched
                .entry((&symbol.name, symbol.kind))
                .or_default()
                .push_back(index);
        }
    }
    let row = |symbol: &Symbol, change, old_span, new_span| ChangedSymbol {
        path: path.clone(),
        name: symbol.name.clone(),
        kind: kind_to_str(symbol.kind),
        change,
        hunks: overlapping(hunks, old_span, new_span),
        old_span,
        new_span,
    };
    let mut out = Vec::new();
    if let Some(head) = &new {
        for symbol in &head.symbols {
            let paired = unmatched
                .get_mut(&(symbol.name.as_str(), symbol.kind))
                .and_then(VecDeque::pop_front)
                .zip(old.as_ref());
            let new_span = head.span(symbol);
            match paired {
                None => out.push(row(symbol, SymbolChangeKind::Added, None, Some(new_span))),
                Some((index, base)) => {
                    let before = &base.symbols[index];
                    if let Some(change) = classify(lang, before, base.text(before), symbol, head.text(symbol)) {
                        out.push(row(symbol, change, Some(base.span(before)), Some(new_span)));
                    }
                }
            }
        }
    }
    if let Some(base) = &old {
        let mut removed: Vec<usize> = unmatched.into_values().flatten().collect();
        removed.sort_unstable();
        out.extend(removed.into_iter().map(|index| {
            let symbol = &base.symbols[index];
            row(symbol, SymbolChangeKind::Removed, Some(base.span(symbol)), None)
        }));
    }
    Ok(out)
}

/// How a symbol present on both sides changed; `None` when its text is identical.
fn classify(lang: LangId, old: &Symbol, old_text: &[u8], new: &Symbol, new_text: &[u8]) -> Option<SymbolChangeKind> {
    if old_text == new_text {
        return None;
    }
    if normalize_for_history(lang, old_text) == normalize_for_history(lang, new_text) {
        return Some(SymbolChangeKind::FormatOnly);
    }
    Some(if old.signature == new.signature {
        SymbolChangeKind::BodyChanged
    } else {
        SymbolChangeKind::SignatureChanged
    })
}

/// The hunks that touch a changed line inside either span.
fn overlapping(hunks: &[Hunk], old: Option<LineSpan>, new: Option<LineSpan>) -> Vec<HunkRange> {
    let touches = |span: Option<LineSpan>, start: u32, lines: u32| {
        span.is_some_and(|span| lines > 0 && start <= span.end && start + lines > span.start)
    };
    hunks
        .iter()
        .filter(|h| {
            touches(old, h.old_line_start, h.old_line_count) || touches(new, h.new_line_start, h.new_line_count)
        })
        .map(|h| HunkRange {
            old_start: h.old_line_start,
            old_lines: h.old_line_count,
            new_start: h.new_line_start,
            new_lines: h.new_line_count,
        })
        .collect()
}

#[cfg(test)]
#[path = "change_impact_tests.rs"]
mod tests;
