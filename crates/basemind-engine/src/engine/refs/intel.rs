//! Body of `code_refs` relation `definition` — the read surface over the scanner's
//! scope/import-resolved edges (the code-intelligence tier).
//!
//! Resolution facts live in the content-addressed `<hash>.rref.msgpack` blob
//! ([`crate::intel::model::FileResolvedRefs`]), written by the scanner's post-scan resolve pass.
//! `goto_definition` reads the blob for the *in-file* edge (the blob carries the full use
//! `use_start..use_end` span, so a caller can point at any byte inside the identifier), then follows
//! a **cross-file** hop through the Fjall `refs_by_path` partition when the in-file definition is
//! itself an import binding that resolves across modules. Blobs are concurrently readable, so the
//! in-file path answers even in a read-only session that lost the single-holder Fjall lock; the
//! cross-file hop reads the index when the session holds one (a writer, or a session the daemon
//! hosts, which borrows the daemon's handle and checks each hop against its own file map).

use crate::engine::error::EngineError;
use crate::engine::files::{IndexedFiles, indexed_file, not_indexed_in};
use crate::engine::freshness::{IndexedStamp, indexed_bytes, load_fresh};
use crate::engine::rev_source::RevSource;
use crate::engine::types::refs::{DefinitionLocation, GotoDefinitionParams, GotoDefinitionResponse};
use crate::engine::workspace::Workspace;
use crate::intel::model::{DegradedReason, ResolveEngine, ResolvedEdge};
use crate::path::RelPath;

/// Body of `code_refs` relation `definition`. Resolves the reference at `path`:`line`:`column` to
/// its definition, following a cross-file hop when the in-file binding is an import. Returns
/// `definition: None` (not an error) when the position holds no resolved binding.
///
/// Resolution edges are byte offsets into the content that was indexed, so the file is read once,
/// bounded, and must still be that content; the same holds for the file a cross-file edge lands in.
///
/// The store is read-locked for the whole call, file reads included: the stamp each file is judged
/// against, the resolution blob and a locally read cross-file edge then come from one scan, never
/// from either side of a rescan that landed in between. A rescan waits for the reads, which are
/// bounded by `scan.max_file_bytes`. A hosted session's hops are checked instead (`definition_of_use`).
pub(crate) fn run_goto_definition(
    ws: &Workspace,
    params: GotoDefinitionParams,
) -> Result<GotoDefinitionResponse, EngineError> {
    let max_bytes = ws.config.scan.max_file_bytes;
    let content = RevSource::of(ws, "code_refs")?;
    // The index is consulted before the file is read, so a path that is not indexed cannot be
    // probed for existence or contents through the errors below.
    let store = ws.store_read();
    let Some(entry) = store.lookup(&params.path) else {
        return Err(not_indexed_in(&store, &ws.root, "code_refs", &params.path));
    };
    let source = match &content {
        Some(content) => load_revision_source(content, &params.path, entry.into())?,
        None => {
            let file = indexed_file(ws, &store, "code_refs", &params.path)?;
            load_fresh("code_refs", &params.path, &file, entry.into(), max_bytes)?
        }
    };
    let column = match params.column {
        Some(column) => column,
        None => column_of(&source, &params.path, params.line, &params.name)?,
    };

    let pos = line_col_to_offset(&source, params.line, column).ok_or_else(|| {
        EngineError::invalid_argument(format!(
            "`code_refs`: position {}:{} is out of range in `{}`",
            params.line,
            column + 1,
            params.path
        ))
    })?;

    let refs = store.read_resolved_by_hex(&entry.hash_hex).unwrap_or_else(|error| {
        tracing::debug!(path = %params.path, %error, "goto_definition: resolution blob unreadable — treating as no in-file edge");
        None
    });
    // A file that resolved to nothing is cached as an empty blob; that is no facts, not a miss to explain.
    let refs = refs.filter(|r| !r.is_empty());
    let resolution_ran = refs.is_some();
    let pass_complete = resolution_ran || resolve_pass_complete(&store);
    let intra_def = refs
        .as_ref()
        .and_then(|r| containing_edge(&r.intra, pos))
        .map(|e| e.def_start);
    let Hop {
        found: resolved,
        refused,
    } = crate::engine::definition::definition_of_use(&store, &params.path, pos, intra_def);

    let definition = match resolved {
        Some((def_path, def_start)) => {
            definition_location(ws, &store, content.as_ref(), &params.path, &source, def_path, def_start)?
        }
        None => None,
    };

    let (line, column) = offset_to_line_col(&source, pos);
    let degraded = refs.as_ref().and_then(|r| degraded_note(r.engine, r.degraded_reason));
    let resolution_note = match &definition {
        _ if refused => Some(SNAPSHOT_REFUSED.to_string()),
        _ if degraded.is_some() => degraded,
        Some(_) => None,
        None if !resolution_ran => resolution_gap(Some(&entry.language), pass_complete),
        None => None,
    };
    let resolution_note = with_component_fallback(
        resolution_note,
        crate::intel::degraded::from_store(&store).and_then(|summary| summary.component),
    );
    Ok(GotoDefinitionResponse {
        path: params.path,
        line,
        column: column + 1,
        definition,
        resolution_note,
        resolution: None,
        ambiguous: Vec::new(),
        notes: Vec::new(),
    })
}

/// Load the view's bounded source and verify the exact bytes named by the index's offsets.
pub(super) fn load_revision_source(
    content: &RevSource,
    path: &RelPath,
    stamp: IndexedStamp<'_>,
) -> Result<Vec<u8>, EngineError> {
    let live = indexed_bytes(stamp, content.load("code_refs", path)?);
    if !live.fresh {
        return Err(EngineError::index_unavailable(format!(
            "`code_refs`: `{path}` in this view does not match the indexed content. Rescan this view and retry."
        )));
    }
    Ok(live.bytes)
}

/// What to report when a file has no resolution blob. The scan writes one only for a file that
/// produced facts, so its absence means one of three things, each a different answer: the language
/// has no resolution engine, the resolve pass has not finished for this index (`pass_complete` is
/// false: every file lacks facts then), or the pass ran and this file bound nothing.
pub(crate) fn resolution_gap(language: Option<&str>, pass_complete: bool) -> Option<String> {
    match language {
        Some(language) if crate::intel::resolve::supports(language) => Some(
            if pass_complete {
                NO_RESOLUTION_FACTS
            } else {
                RESOLUTION_NOT_RUN
            }
            .to_string(),
        ),
        Some(language) => Some(format!("unsupported for {language}")),
        None => Some("unsupported for this language".to_string()),
    }
}

/// `resolution_note` for a file whose precise engine gave up: which engine answered instead and
/// why. `None` for a file the preferred engine resolved.
pub(crate) fn degraded_note(engine: Option<ResolveEngine>, reason: Option<DegradedReason>) -> Option<String> {
    let reason = reason?;
    let engine = engine.unwrap_or(ResolveEngine::None);
    Some(format!(
        "resolution degraded for this file: {} (engine: {})",
        reason.as_str(),
        engine.as_str()
    ))
}

/// The `resolution_note` of a `code_refs` answer: the pinned file's own degradation, the reason no
/// hit was checked against the definition, and the index-wide degraded summary, in that order and
/// joined with `; `. `None` when none applies, so a healthy index keeps its previous note.
pub(crate) fn merge_degraded_note(
    this_file: Option<String>,
    base: Option<String>,
    summary: Option<crate::intel::degraded::DegradedResolution>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    parts.extend(this_file);
    parts.extend(base);
    parts.extend(summary.map(|summary| summary.note()));
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// `note` followed by the component fallback the last scan recorded (which component, why, and the
/// fix), joined with `; `. A cross-file edge came from the built-in engine when the component could
/// not answer, so the definition says so even when the file itself resolved cleanly. `None` when
/// neither applies.
pub(crate) fn with_component_fallback(note: Option<String>, component: Option<String>) -> Option<String> {
    let parts: Vec<String> = note.into_iter().chain(component).collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// `resolution_note` for a file of a supported language that produced no resolution facts.
pub(crate) const NO_RESOLUTION_FACTS: &str = "no resolution facts for this file";

/// `resolution_note` when the file has resolution facts and none of them names the pinned
/// definition (nothing in the file refers to it and it is not exported).
pub(crate) const NO_DEFINITION_FACTS: &str = "no resolution facts for this definition";

/// `resolution_note` when the index's resolve pass did not run to completion.
pub(crate) const RESOLUTION_NOT_RUN: &str =
    "resolution has not finished for this index; a running scan will complete it, otherwise run `index_rescan`";

pub(crate) use crate::engine::definition::{Hop, SNAPSHOT_REFUSED, resolve_pass_complete};

/// The 0-based byte column where `name` first occurs as a whole identifier on `line` of `source`
/// (`get` in `budget.pop(get)` is the argument, not the tail of `budget`).
fn column_of(source: &[u8], path: &RelPath, line: u32, name: &str) -> Result<u32, EngineError> {
    let text = source
        .split(|byte| *byte == b'\n')
        .nth(line.saturating_sub(1) as usize)
        .ok_or_else(|| EngineError::invalid_argument(format!("`code_refs`: `{path}` has no line {line}")))?;
    let finder = memchr::memmem::Finder::new(name.as_bytes());
    crate::textmatch::find_whole(text, &finder)
        .map(|column| column as u32)
        .ok_or_else(|| {
            EngineError::invalid_argument(format!(
                "`code_refs`: `{name}` does not occur on line {line} of `{path}`. Pass the 1-based `column` \
                 of the reference, or the line it is on."
            ))
        })
}

/// Build a [`DefinitionLocation`] for a resolved `(def_path, def_start)`. Reuses the already-read
/// `query_source` when the definition is in the queried file; otherwise reads the target file (a
/// cross-file definition). The identifier text is recovered from `def_start` since only the start
/// byte is indexed for cross-file / `locals` edges.
///
/// `None` when a cross-file target is not an indexed file of this repository. A target that was
/// edited or deleted since the scan is an error: `def_start` is an offset into the indexed bytes.
/// `store` is the guard the edge was resolved under, so the target's stamp is of the same scan.
fn definition_location(
    ws: &Workspace,
    store: &crate::store::Store,
    content: Option<&RevSource>,
    query_path: &RelPath,
    query_source: &[u8],
    def_path: RelPath,
    def_start: u32,
) -> Result<Option<DefinitionLocation>, EngineError> {
    let located = |source: &[u8], path: RelPath| {
        let (line, column) = offset_to_line_col(source, def_start);
        DefinitionLocation {
            name: identifier_at(source, def_start),
            path,
            line,
            column: column + 1,
            symbol_id: None,
            qualified_name: None,
            span: None,
        }
    };
    if &def_path == query_path {
        return Ok(Some(located(query_source, def_path)));
    }
    let Some(entry) = store.lookup(&def_path) else {
        return Ok(None);
    };
    let def_source = match content {
        Some(content) => load_revision_source(content, &def_path, entry.into())?,
        None => {
            let Some(file) = IndexedFiles::of(ws).indexed_path(&def_path) else {
                return Ok(None);
            };
            load_fresh(
                "code_refs",
                &def_path,
                &file,
                entry.into(),
                ws.config.scan.max_file_bytes,
            )?
        }
    };
    Ok(Some(located(&def_source, def_path)))
}

/// The intra-file edge whose use span contains `pos`. A zero-width span (`use_end == use_start`,
/// as the tree-sitter `locals` engine records today) matches only the exact start byte; a real
/// span (oxc) matches any byte inside the identifier.
fn containing_edge(edges: &[ResolvedEdge], pos: u32) -> Option<&ResolvedEdge> {
    edges
        .iter()
        .find(|e| pos >= e.use_start && pos < e.use_end.max(e.use_start + 1))
}

/// Convert a 1-based line + 0-based byte column into an absolute byte offset. `None` when the line
/// is past end-of-file or the column runs past the end of that line (so a too-large column can't
/// silently land inside the next line).
fn line_col_to_offset(source: &[u8], line: u32, column: u32) -> Option<u32> {
    if line == 0 {
        return None;
    }
    let mut line_start = 0usize;
    let mut cursor = 0usize;
    let mut current = 1u32;
    while current < line {
        let rel = memchr::memchr(b'\n', &source[cursor..])?;
        cursor += rel + 1;
        line_start = cursor;
        current += 1;
    }
    let line_end = match memchr::memchr(b'\n', &source[line_start..]) {
        Some(rel) => line_start + rel,
        None => source.len(),
    };
    let offset = line_start + column as usize;
    (offset <= line_end).then_some(offset as u32)
}

/// Convert an absolute byte offset into a 1-based line + 0-based byte column. Clamps to the source
/// bounds so an out-of-range offset never panics.
pub(crate) fn offset_to_line_col(source: &[u8], offset: u32) -> (u32, u32) {
    let offset = (offset as usize).min(source.len());
    let before = &source[..offset];
    let line = 1 + memchr::memchr_iter(b'\n', before).count() as u32;
    let line_start = memchr::memrchr(b'\n', before).map_or(0, |p| p + 1);
    (line, (offset - line_start) as u32)
}

/// The identifier token starting at `start` (ASCII/JS identifier bytes, incl. `_` and `$`). Labels a
/// definition whose end span isn't indexed — cross-file `refs_by_path` edges and zero-width `locals`
/// spans both store only the start byte. Empty when `start` is out of range or not an identifier
/// start (non-ASCII identifiers are best-effort: the leading ASCII run is returned).
pub(crate) fn identifier_at(source: &[u8], start: u32) -> String {
    let start = start as usize;
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    if start >= source.len() || !is_ident(source[start]) {
        return String::new();
    }
    let mut end = start;
    while end < source.len() && is_ident(source[end]) {
        end += 1;
    }
    String::from_utf8_lossy(&source[start..end]).into_owned()
}

#[cfg(test)]
#[path = "intel_tests.rs"]
mod tests;
