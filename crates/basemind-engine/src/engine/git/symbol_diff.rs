//! `basemind git symbol-diff` and `outline_at`: the symbols that differ between two revisions, read
//! from the outlines of the blobs at each side (the oid-keyed outline cache), never from the working
//! tree or a scan, so the answer is the same on a dirty tree or another branch.
//!
//! Symbols are paired within a file, by name and kind: first those with the same signature, then
//! those whose signature changed, then an unpaired removed and added symbol of one kind whose text
//! is the same once the name is taken out (a rename in place). A pair is `unchanged`, `format_only`
//! (comments and whitespace only), `signature_changed` or `body_changed`. A file git pairs with a
//! rename pairs its symbols across the rename. Pairing across files and a container-aware identity
//! are not done.

use std::sync::Arc;

use super::common::{normalize_for_history, require_git_repo};
use super::fingerprint::outline_entry_for_blob;
use crate::engine::error::EngineError;
use crate::engine::outline_cache::OutlineEntry;
use crate::engine::types::code::kind_to_str;
use crate::engine::types::symbol_diff::{SymbolChange, SymbolDiffParams, SymbolDiffResponse, SymbolSpan};
use crate::engine::workspace::Workspace;
use crate::extract::Symbol;
use crate::git::{ChangeKind, RevFileChange};
use crate::lang::LangId;
use crate::path::RelPath;

/// The token budget when the caller names none.
const MAX_TOKENS_DEFAULT: usize = 6000;
/// Bytes of serialized change that count as one token.
const BYTES_PER_TOKEN: usize = 4;

impl Workspace {
    /// The outline of `path` as the blob at `rev` holds it, or `None` when the path is absent at
    /// `rev` or its language is not supported. It reads no working-tree file, so a dirty tree or
    /// another checked-out branch does not change it.
    pub fn outline_at(&self, rev: &str, path: &RelPath) -> Result<Option<Arc<OutlineEntry>>, EngineError> {
        let repo = require_git_repo(self)?;
        let sha = resolve(repo, rev)?;
        let Some(lang) = self.detect_lang(path) else {
            return Ok(None);
        };
        outline_of_blob(self, repo, &sha, path, lang)
    }

    /// `basemind git symbol-diff`: the symbols added, removed, renamed or changed between two
    /// revisions.
    pub fn symbol_diff(&self, p: SymbolDiffParams) -> Result<SymbolDiffResponse, EngineError> {
        run_symbol_diff(self, p)
    }
}

fn resolve(repo: &crate::git::Repo, rev: &str) -> Result<String, EngineError> {
    repo.resolve_rev(rev)
        .map_err(|_| {
            EngineError::invalid_argument(format!(
                "`git_diff`: cannot resolve revision `{}`; pass a commit, branch or tag",
                crate::engine::quote::excerpt(rev)
            ))
        })
}

fn outline_of_blob(
    ws: &Workspace,
    repo: &crate::git::Repo,
    sha: &str,
    path: &RelPath,
    lang: LangId,
) -> Result<Option<Arc<OutlineEntry>>, EngineError> {
    let blob = repo
        .read_blob_at_rev_with_oid(sha, path)
        .map_err(|e| EngineError::internal(format!("read blob {sha}:{path}: {e}")))?;
    let Some((bytes, oid)) = blob else {
        return Ok(None);
    };
    outline_entry_for_blob(&ws.outline_cache, oid, lang, bytes)
        .map(Some)
        .ok_or_else(|| EngineError::internal(format!("extract {sha}:{path}")))
}

/// Whether `file` is `scope` or under it.
fn in_scope(file: &RelPath, scope: Option<&str>) -> bool {
    let Some(scope) = scope else {
        return true;
    };
    let scope = scope.trim_end_matches('/');
    let file = file.to_string();
    scope.is_empty() || file == scope || file.strip_prefix(scope).is_some_and(|rest| rest.starts_with('/'))
}

fn run_symbol_diff(ws: &Workspace, p: SymbolDiffParams) -> Result<SymbolDiffResponse, EngineError> {
    let repo = require_git_repo(ws)?;
    let base = resolve(repo, &p.base)?;
    let to = resolve(repo, p.to.as_deref().unwrap_or("HEAD"))?;
    let files = repo
        .changed_files_between(&base, &to)
        .map_err(|e| EngineError::internal(format!("diff {base}..{to}: {e}")))?;
    let scope = p.path.as_ref().map(ToString::to_string);
    let budget = p.max_tokens.map_or(MAX_TOKENS_DEFAULT, |tokens| tokens as usize);

    let mut response = SymbolDiffResponse {
        base: base.clone(),
        to: to.clone(),
        files_changed: 0,
        unchanged: 0,
        changes: Vec::new(),
        truncated: false,
        truncated_reason: None,
        notes: Vec::new(),
    };
    let mut spent = 0usize;
    for file in files.iter().filter(|file| in_scope(&file.path, scope.as_deref())) {
        let Some(lang) = ws.detect_lang(&file.path) else {
            continue;
        };
        let (old, new) = match sides(ws, repo, &base, &to, file, lang) {
            Ok(sides) => sides,
            Err(error) => {
                response.notes.push(format!("{}: {error}", file.path));
                continue;
            }
        };
        response.files_changed += 1;
        let (changes, unchanged) = diff_outlines(file, old.as_deref(), new.as_deref(), lang);
        response.unchanged += unchanged;
        for change in changes {
            spent += serde_json::to_string(&change).map_or(0, |text| text.len() / BYTES_PER_TOKEN + 1);
            if spent > budget {
                response.truncated = true;
                response.truncated_reason = Some(("max_tokens").to_string());
                return Ok(response);
            }
            response.changes.push(change);
        }
    }
    Ok(response)
}

type Sides = (Option<Arc<OutlineEntry>>, Option<Arc<OutlineEntry>>);

/// The outlines of one changed file at the older and the newer revision; an added file has no
/// older side and a deleted one no newer.
fn sides(
    ws: &Workspace,
    repo: &crate::git::Repo,
    base: &str,
    to: &str,
    file: &RevFileChange,
    lang: LangId,
) -> Result<Sides, EngineError> {
    let old = if file.kind == ChangeKind::Added {
        None
    } else {
        outline_of_blob(ws, repo, base, file.old_path.as_ref().unwrap_or(&file.path), lang)?
    };
    let new = if file.kind == ChangeKind::Deleted {
        None
    } else {
        outline_of_blob(ws, repo, to, &file.path, lang)?
    };
    Ok((old, new))
}

/// One symbol of one side: the symbol, its text with the byte range it spans, and its normalized
/// signature.
struct View<'a> {
    symbol: &'a Symbol,
    text: &'a [u8],
    start: usize,
    end: usize,
    signature: String,
}

impl View<'_> {
    fn span(&self) -> SymbolSpan {
        let start_line = self.symbol.start_row + 1;
        let breaks = self.text.trim_ascii_end().iter().filter(|byte| **byte == b'\n').count();
        SymbolSpan {
            start_line,
            end_line: start_line + u32::try_from(breaks).unwrap_or(u32::MAX),
        }
    }
}

fn views(entry: Option<&OutlineEntry>) -> Vec<View<'_>> {
    let Some(entry) = entry else {
        return Vec::new();
    };
    entry
        .map
        .symbols
        .iter()
        .filter_map(|symbol| {
            let start = symbol.start_byte as usize;
            let end = (symbol.end_byte as usize).min(entry.source.len());
            (start < end).then(|| View {
                symbol,
                text: &entry.source[start..end],
                start,
                end,
                signature: symbol
                    .signature
                    .as_deref()
                    .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Pair each untaken old symbol with the first untaken new one for which `same(old, new)` holds,
/// both given by index, in order.
fn pair_where(taken: &mut (Vec<bool>, Vec<bool>), same: impl Fn(usize, usize) -> bool) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    for i in 0..taken.0.len() {
        if taken.0[i] {
            continue;
        }
        if let Some(j) = (0..taken.1.len()).find(|&j| !taken.1[j] && same(i, j)) {
            taken.0[i] = true;
            taken.1[j] = true;
            pairs.push((i, j));
        }
    }
    pairs
}

/// `text` with comments and whitespace runs removed and `name` taken out, so two symbols that
/// differ only in their name compare equal.
fn without_name(lang: LangId, text: &[u8], name: &str) -> String {
    let normalized = String::from_utf8_lossy(&normalize_for_history(lang, text)).into_owned();
    if name.is_empty() {
        normalized
    } else {
        normalized.replace(name, "")
    }
}

/// The text of `views[index]` with the text of the symbols nested in it taken out, so a class whose
/// only edit is inside a method is not itself reported as changed.
fn own_text(views: &[View<'_>], index: usize) -> Vec<u8> {
    let outer = &views[index];
    let mut nested: Vec<(usize, usize)> = views
        .iter()
        .enumerate()
        .filter(|(i, view)| {
            *i != index
                && view.start >= outer.start
                && view.end <= outer.end
                && (view.start, view.end) != (outer.start, outer.end)
        })
        .map(|(_, view)| (view.start, view.end))
        .collect();
    nested.sort_unstable();
    let mut own = Vec::with_capacity(outer.text.len());
    let mut at = outer.start;
    for (start, end) in nested {
        if start >= at {
            own.extend_from_slice(&outer.text[at - outer.start..start - outer.start]);
        }
        at = at.max(end);
    }
    own.extend_from_slice(&outer.text[at - outer.start..]);
    own
}

/// How the pair `old[i]`, `new[j]` differs, or `None` when it does not. A symbol with symbols
/// nested in it is compared without them.
fn classify(old: &[View<'_>], i: usize, new: &[View<'_>], j: usize, lang: LangId) -> Option<&'static str> {
    if old[i].signature != new[j].signature {
        return Some("signature_changed");
    }
    if old[i].text == new[j].text {
        return None;
    }
    let (old_text, new_text) = (own_text(old, i), own_text(new, j));
    if old_text == new_text {
        return None;
    }
    if normalize_for_history(lang, &old_text) == normalize_for_history(lang, &new_text) {
        // The blank space around a member added to or removed from a container is not the
        // container's own edit.
        let has_nested = old_text.len() != old[i].text.len() || new_text.len() != new[j].text.len();
        return (!has_nested).then_some("format_only");
    }
    Some("body_changed")
}

/// The changed symbols of one file, in file order, and the count of those that are the same.
fn diff_outlines(
    file: &RevFileChange,
    old: Option<&OutlineEntry>,
    new: Option<&OutlineEntry>,
    lang: LangId,
) -> (Vec<SymbolChange>, u32) {
    let (old, new) = (views(old), views(new));
    let mut taken = (vec![false; old.len()], vec![false; new.len()]);
    let same_key =
        |i: usize, j: usize| old[i].symbol.name == new[j].symbol.name && old[i].symbol.kind == new[j].symbol.kind;
    let mut pairs = pair_where(&mut taken, |i, j| {
        same_key(i, j) && old[i].signature == new[j].signature
    });
    pairs.extend(pair_where(&mut taken, same_key));

    let erased = |views: &[View<'_>], taken: &[bool]| -> Vec<Option<String>> {
        views
            .iter()
            .zip(taken)
            .map(|(view, taken)| (!taken).then(|| without_name(lang, view.text, &view.symbol.name)))
            .collect()
    };
    let (old_erased, new_erased) = (erased(&old, &taken.0), erased(&new, &taken.1));
    let renamed = pair_where(&mut taken, |i, j| {
        old[i].symbol.kind == new[j].symbol.kind && old_erased[i] == new_erased[j]
    });

    let record = |old: Option<&View<'_>>, new: Option<&View<'_>>, change: &'static str| {
        let named = new.or(old).expect("a change has a side");
        SymbolChange {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            name: named.symbol.name.clone(),
            old_name: old
                .zip(new)
                .filter(|(o, n)| o.symbol.name != n.symbol.name)
                .map(|(o, _)| o.symbol.name.clone()),
            kind: (kind_to_str(named.symbol.kind)).to_string(),
            change: (change).to_string(),
            old_span: old.map(View::span),
            new_span: new.map(View::span),
        }
    };

    let mut unchanged = 0u32;
    let mut found: Vec<(u32, SymbolChange)> = Vec::new();
    for &(i, j) in &pairs {
        match classify(&old, i, &new, j, lang) {
            Some(kind) => found.push((new[j].symbol.start_byte, record(Some(&old[i]), Some(&new[j]), kind))),
            None => unchanged += 1,
        }
    }
    for &(i, j) in &renamed {
        found.push((
            new[j].symbol.start_byte,
            record(Some(&old[i]), Some(&new[j]), "renamed"),
        ));
    }
    for (i, view) in old.iter().enumerate().filter(|(i, _)| !taken.0[*i]) {
        found.push((view.symbol.start_byte, record(Some(&old[i]), None, "removed")));
    }
    for (j, view) in new.iter().enumerate().filter(|(j, _)| !taken.1[*j]) {
        found.push((view.symbol.start_byte, record(None, Some(&new[j]), "added")));
    }
    found.sort_by_key(|(start, _)| *start);
    (found.into_iter().map(|(_, change)| change).collect(), unchanged)
}

#[cfg(test)]
#[path = "symbol_diff_tests.rs"]
mod tests;
