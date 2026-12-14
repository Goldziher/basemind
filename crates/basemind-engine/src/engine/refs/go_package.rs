//! Go package-qualified calls: `other.New()` is not a caller of `New` in this package.
//!
//! The Go query records the selector's field (`New`) as the call's start. When the receiver before
//! it names an import of the use file, its import path's last segment names the package the call
//! reaches; a pinned definition in another package's directory is therefore not called, and the
//! row is `elsewhere` rather than `name_only`.
//!
//! Only `name_only` rows are graded. A receiver the file binds as a parameter or local is skipped
//! through the locals binding, and a receiver that is itself a selector field is skipped lexically,
//! so a name coinciding with an import is never taken for a package.

use ahash::AHashMap;

use super::resolution::UseSources;
use crate::engine::types::refs::{ReferenceHit, Resolution};
use crate::path::RelPath;

/// Grade the `name_only` rows of a pinned-definition page whose Go receiver is an import of
/// another package.
pub(crate) fn grade_go_package_calls(
    idx: &dyn crate::index::view::IndexView,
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
        let Some((receiver, receiver_start)) = receiver else {
            continue;
        };
        // A parameter or local recorded at the receiver is a variable, not a package. A selector
        // field (`s.log.New()`) never reaches here: `receiver_at` refuses it lexically.
        let binding = sources.binding(idx, &hit.path, receiver_start, &receiver);
        let paths = imports
            .entry(hit.path.clone())
            .or_insert_with(|| sources.outline(&hit.path).map(|l1| import_names(&l1.imports)));
        let Some(paths) = paths.as_ref() else {
            continue;
        };
        let Some(import_path) = paths.get(&receiver) else {
            continue;
        };
        // A binding to the import declaration itself is the package name. The Go rules bind it, and
        // treating that as a local would leave every cross-package call name-only; a parameter or a
        // local declared elsewhere in the file shadows the import and still keeps the site local.
        if let Some((def_path, def_start)) = binding {
            let path_cloned = hit.path.clone();
            let in_import = sources.outline(&path_cloned).is_some_and(|l1| {
                l1.imports
                    .iter()
                    .any(|import| import.start_byte <= def_start && def_start < import.end_byte)
            });
            if def_path != hit.path || !in_import {
                continue;
            }
        }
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

/// The receiver of the selector call whose callee starts at `start`, with the receiver's offset:
/// the identifier before the dot of `receiver.callee`, for a row recorded at the field. The scan
/// stays on the callee's line, so a plain call after a line ending in `.` names no receiver.
fn receiver_at(source: &[u8], start: u32, callee: &str) -> Option<(String, u32)> {
    let receiver = selector_receiver(source, start, callee)?;
    // A receiver that is itself the field of a longer selector (`x.y.New()`) is a struct field, not
    // a package-qualified call.
    (!receiver.is_field).then_some((receiver.name, receiver.start))
}

/// Whether the call whose callee starts at `start` is `x.y.callee()`: a method of a struct field
/// reached through a chain of selectors. The receiver's type is not recorded, so no definition can
/// be inferred from the name alone.
pub(crate) fn is_field_chain_call(source: &[u8], start: u32, callee: &str) -> bool {
    selector_receiver(source, start, callee).is_some_and(|receiver| receiver.is_field)
}

/// The identifier before the dot of a selector call, where it starts and whether it is itself the
/// field of a longer selector.
struct SelectorReceiver {
    name: String,
    start: u32,
    is_field: bool,
}

fn selector_receiver(source: &[u8], start: u32, callee: &str) -> Option<SelectorReceiver> {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let at = usize::try_from(start).ok()?;
    if super::intel::identifier_at(source, start) != callee {
        return None;
    }
    let mut before = at;
    while before > 0 && matches!(source[before - 1], b' ' | b'\t') {
        before -= 1;
    }
    if before == 0 || source[before - 1] != b'.' {
        return None;
    }
    let end = before - 1;
    let begin = source[..end].iter().rposition(|b| !is_ident(*b)).map_or(0, |at| at + 1);
    if begin == end {
        return None;
    }
    let mut outer = begin;
    while outer > 0 && matches!(source[outer - 1], b' ' | b'\t') {
        outer -= 1;
    }
    Some(SelectorReceiver {
        name: String::from_utf8_lossy(&source[begin..end]).into_owned(),
        start: u32::try_from(begin).ok()?,
        is_field: outer > 0 && source[outer - 1] == b'.',
    })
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
    for spec in without_block_comments(body).split(['\n', ';']) {
        let spec = spec.split("//").next().unwrap_or_default().trim();
        let mut parts = spec.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let (alias, quoted) = match parts.next() {
            Some(path) => (Some(first), path),
            None => (None, first),
        };
        let Some(path) = quoted
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .or_else(|| quoted.strip_prefix('`').and_then(|rest| rest.strip_suffix('`')))
        else {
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

/// `text` with every `/* ... */` comment removed, so a spec beside one still parses.
fn without_block_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("/*") {
        out.push_str(&rest[..open]);
        rest = match rest[open + 2..].find("*/") {
            Some(close) => &rest[open + 2 + close + 2..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
#[path = "go_package_tests.rs"]
mod tests;
