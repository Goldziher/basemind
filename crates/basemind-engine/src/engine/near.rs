//! The `near` argument of `code_search` (CLI and engine only): the definition a search should rank
//! around, resolved to the text its vector is built from and the files importing its file.
//!
//! The target is a path plus a symbol or a line. The symbol is picked from the indexed outline with
//! [`pick_symbol`], so a name several definitions share is an error listing each until `line` picks
//! one. Its signature and doc come from the chunk sidecar of the content the index holds, which is
//! also what the vector lane embedded; the line span of the picked symbol locates the chunk.

use ahash::AHashSet;

use super::EngineError;
use super::files::{indexed_file, not_indexed_in};
use super::freshness;
use super::import_graph::{Tiers, import_graph};
use super::pick::pick_symbol;
use super::types::search::CodeSearchParams;
use super::workspace::Workspace;
use crate::chunk::CodeChunkBlob;
use crate::path::RelPath;
use crate::search::near::NearScope;

/// The `near` scope `p` asks for, or `None` when it passes none. A path with neither a symbol nor a
/// line, a line or symbol without a path, and a target that is not indexed or has nothing to embed
/// are each refused with the fix.
pub(crate) fn resolve(ws: &Workspace, p: &CodeSearchParams) -> Result<Option<NearScope>, EngineError> {
    let Some(path) = &p.near_path else {
        if p.near_line.is_none() && p.near_symbol.is_none() {
            return Ok(None);
        }
        return Err(EngineError::invalid_argument(
            "`code_search`: `near_line` and `near_symbol` need `near_path`, the file they are in",
        ));
    };
    if p.near_line.is_none() && p.near_symbol.is_none() {
        return Err(EngineError::invalid_argument(
            "`code_search`: `near_path` needs `near_symbol` or `near_line` to pick the definition to \
             search near",
        ));
    }
    let store = ws.store_read();
    let entry = store
        .lookup(path)
        .cloned()
        .ok_or_else(|| not_indexed_in(&store, &ws.root, "code_search", path))?;
    let l1 =
        crate::query::file_outline(&store, path).map_err(|_| not_indexed_in(&store, &ws.root, "code_search", path))?;
    let sidecar = store.read_chunks_by_hex(&entry.hash_hex).ok().flatten();
    let source = fresh_source(ws, &store, path, &entry);
    let line = target_line(
        path,
        p.near_symbol.as_deref(),
        p.near_line,
        &l1.symbols,
        source.as_deref(),
    )?;
    let text = target_text(sidecar.as_ref(), line, &l1.symbols, source.as_deref());
    if text.trim().is_empty() {
        return Err(EngineError::invalid_argument(format!(
            "`code_search`: `near` target `{path}` line {line} has no symbol, signature or doc to \
             embed; pass `near_symbol`, or a `near_line` inside a definition"
        )));
    }
    drop(store);
    Ok(Some(NearScope {
        path: path.to_string(),
        text,
        importers: importers_of(ws, path),
    }))
}

/// The 1-based line a `near` target names: the picked definition's first line, or the line passed.
fn target_line(
    path: &RelPath,
    symbol: Option<&str>,
    line: Option<u32>,
    symbols: &[crate::extract::Symbol],
    source: Option<&[u8]>,
) -> Result<u32, EngineError> {
    match symbol {
        Some(name) => Ok(
            pick_symbol("code_search", path, None, symbols, source, name, None, line)?
                .symbol
                .start_row
                .saturating_add(1),
        ),
        None => Ok(line.unwrap_or(1)),
    }
}

/// The text the target's vector is built from: its symbol, signature and doc, from the chunk the
/// index cut for that line, else from the outline symbol covering it.
fn target_text(
    sidecar: Option<&CodeChunkBlob>,
    line: u32,
    symbols: &[crate::extract::Symbol],
    source: Option<&[u8]>,
) -> String {
    let mut text = String::new();
    if let Some(chunk) = sidecar.and_then(|blob| chunk_at(&blob.chunks, line)) {
        for part in [
            chunk.symbol.as_deref(),
            chunk.signature.as_deref(),
            chunk.doc.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            push_part(&mut text, part);
        }
    }
    if text.trim().is_empty()
        && let Some(symbol) = symbol_at(symbols, line)
    {
        push_part(&mut text, &symbol.name);
        if let Some(signature) = &symbol.signature {
            push_part(&mut text, signature);
        }
    }
    if text.trim().is_empty()
        && let Some(value) = source.and_then(|bytes| line_text(bytes, line))
    {
        push_part(&mut text, &value);
    }
    text
}

/// The narrowest chunk of `chunks` covering `line`.
fn chunk_at(chunks: &[crate::chunk::CodeChunk], line: u32) -> Option<&crate::chunk::CodeChunk> {
    chunks
        .iter()
        .filter(|chunk| chunk.line_start <= line && line <= chunk.line_end)
        .min_by_key(|chunk| chunk.line_end.saturating_sub(chunk.line_start))
}

/// The symbol of `symbols` covering `line`, narrowest first.
fn symbol_at(symbols: &[crate::extract::Symbol], line: u32) -> Option<&crate::extract::Symbol> {
    symbols
        .iter()
        .filter(|symbol| {
            let end = if symbol.scope.has_span() {
                symbol.scope.end_row.saturating_add(1)
            } else {
                symbol.start_row.saturating_add(1)
            };
            symbol.start_row.saturating_add(1) <= line && line <= end
        })
        .min_by_key(|symbol| symbol.end_byte.saturating_sub(symbol.start_byte))
}

/// Line `line` (1-based) of `bytes`, without its terminator.
fn line_text(bytes: &[u8], line: u32) -> Option<String> {
    let wanted = usize::try_from(line).ok()?.checked_sub(1)?;
    let start = if wanted == 0 {
        0
    } else {
        memchr::memchr_iter(b'\n', bytes).nth(wanted - 1)? + 1
    };
    let rest = bytes.get(start..)?;
    let end = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// Append `part` as a line when it holds anything but whitespace.
fn push_part(text: &mut String, part: &str) {
    if part.trim().is_empty() {
        return;
    }
    text.push_str(part.trim());
    text.push('\n');
}

/// The target file's bytes when the working tree still holds the indexed content; `None` when it
/// was edited (indexed line spans still apply to the index's own outline) or cannot be read.
fn fresh_source(
    ws: &Workspace,
    store: &crate::store::Store,
    path: &RelPath,
    entry: &crate::store::FileEntry,
) -> Option<Vec<u8>> {
    let file = indexed_file(ws, store, "code_search", path).ok()?;
    match freshness::load(&file, entry.into(), ws.config.scan.max_file_bytes) {
        Ok(live) if live.fresh => Some(live.bytes),
        _ => None,
    }
}

/// The files importing `path` directly, through runtime imports; empty when the import graph cannot
/// be built (a language no resolver reads) or the file is not a node in it.
fn importers_of(ws: &Workspace, path: &RelPath) -> AHashSet<String> {
    let mut importers = AHashSet::new();
    let Ok(graph) = import_graph(ws) else {
        return importers;
    };
    let Some(node) = path.as_str().and_then(|path| graph.node(path)) else {
        return importers;
    };
    importers.extend(
        graph
            .importers(node, Tiers::RUNTIME)
            .map(|edge| graph.path(edge.node).to_string()),
    );
    importers
}
