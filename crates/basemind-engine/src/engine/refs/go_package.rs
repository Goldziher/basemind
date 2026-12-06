//! Go package-qualified calls: `other.New()` is not a caller of `New` in this package.
//!
//! The Go query records the selector's field (`New`) and the call expression's start, which is the
//! receiver (`other`). When the receiver names an import of the use file, its import path's last
//! segment names the package the call reaches; a pinned definition in another package's directory
//! is therefore not called, and the row is `elsewhere` rather than `name_only`.
//!
//! Only `name_only` rows are graded: a receiver the resolver bound (a local variable, a parameter,
//! a resolved import) already has a better grade and is left alone.

use ahash::AHashMap;

use super::resolution::UseSources;
use crate::engine::types::refs::{ReferenceHit, Resolution};
use crate::path::RelPath;

/// Grade the `name_only` rows of a pinned-definition page whose Go receiver is an import of
/// another package.
pub(crate) fn grade_go_package_calls(
    sources: &mut UseSources<'_>,
    hits: &mut [ReferenceHit],
    starts: &[u32],
    definition: &RelPath,
    name: &str,
) {
    let Some(package) = definition_package(definition) else {
        return;
    };
    let mut imports: AHashMap<RelPath, Option<AHashMap<String, String>>> = AHashMap::new();
    for (hit, start) in hits.iter_mut().zip(starts) {
        if hit.resolution != Resolution::NameOnly || sources.language_of(&hit.path) != Some("go") {
            continue;
        }
        let receiver = sources
            .source_text(&hit.path)
            .and_then(|bytes| receiver_at(bytes, *start, name));
        let Some(receiver) = receiver else {
            continue;
        };
        let paths = imports
            .entry(hit.path.clone())
            .or_insert_with(|| sources.outline(&hit.path).map(|l1| import_names(&l1.imports)));
        let Some(paths) = paths.as_ref() else {
            continue;
        };
        let Some(import_path) = paths.get(&receiver) else {
            continue;
        };
        if import_path.rsplit('/').next() != Some(package.as_str()) {
            hit.resolution = Resolution::Elsewhere;
        }
    }
}

/// The directory a Go definition sits in, whose name is its import package by convention. `None`
/// for a file at the repository root, where the package has no directory segment to compare.
fn definition_package(definition: &RelPath) -> Option<String> {
    let bytes = definition.as_bytes();
    let slash = bytes.iter().rposition(|b| *b == b'/')?;
    Some(String::from_utf8_lossy(&bytes[..slash]).rsplit('/').next()?.to_string())
}

/// The receiver of the selector call at `start`, when it is `receiver.callee(...)` and not a plain
/// call of `callee`. The start names the receiver for a call expression and the callee for a site
/// recorded at its field, so both spellings are read.
fn receiver_at(source: &[u8], start: u32, callee: &str) -> Option<String> {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let at = usize::try_from(start).ok()?;
    let here = super::intel::identifier_at(source, start);
    if here == callee {
        // Start at the callee: `receiver.callee`, with the receiver just before the dot.
        let mut before = at;
        while before > 0 && source[before - 1].is_ascii_whitespace() {
            before -= 1;
        }
        if before == 0 || source[before - 1] != b'.' {
            return None;
        }
        let end = before - 1;
        let begin = source[..end].iter().rposition(|b| !is_ident(*b)).map_or(0, |at| at + 1);
        return (begin < end).then(|| String::from_utf8_lossy(&source[begin..end]).into_owned());
    }
    if here.is_empty() {
        return None;
    }
    // Start at the receiver: `receiver.callee`.
    let dot = at + here.len();
    if source.get(dot) != Some(&b'.') {
        return None;
    }
    let field = super::intel::identifier_at(source, u32::try_from(dot + 1).ok()?);
    (field == callee).then_some(here)
}

/// The import name each import declaration binds, to its module path: the explicit alias when one
/// is written, else the path's last segment. A blank (`_`) or dot (`.`) import binds no receiver.
fn import_names(imports: &[crate::extract::Import]) -> AHashMap<String, String> {
    let mut names = AHashMap::new();
    for import in imports {
        for (name, path) in parse_go_imports(&import.raw) {
            names.insert(name, path);
        }
    }
    names
}

/// `(alias, module path)` for every spec of one Go `import` declaration, however it is spelled:
/// `import "x/a"`, `import z "x/a"`, `import ( ... )` with comments and blank lines.
fn parse_go_imports(raw: &str) -> Vec<(String, String)> {
    let body = raw.strip_prefix("import").unwrap_or(raw);
    let body = body.trim().trim_start_matches('(').trim_end_matches(')');
    let mut out = Vec::new();
    for spec in body.split(['\n', ';']) {
        let spec = spec.split("//").next().unwrap_or_default().trim();
        let mut parts = spec.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let (alias, quoted) = match parts.next() {
            Some(path) => (Some(first), path),
            None => (None, first),
        };
        let Some(path) = quoted.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) else {
            continue;
        };
        let name = alias.unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path));
        if name == "_" || name == "." || path.is_empty() {
            continue;
        }
        out.push((name.to_string(), path.to_string()));
    }
    out
}

#[cfg(test)]
#[path = "go_package_tests.rs"]
mod tests;
