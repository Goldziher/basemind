//! Starlark `load()` bindings and public globals read from the parse tree.
//!
//! The stack-graph rules (`tsg/starlark.tsg`) bind a use of a loaded name to the `load` statement of
//! the same file. This module records the two facts the binding stitch needs to carry the use on to
//! the file that defines the name:
//!
//! - **Imports**, one per loaded symbol of `load("//pkg:defs.bzl", "sym", alias = "other")`: the
//!   bound name is the string of `"sym"` or the keyword `alias` (the node the rules define), the
//!   imported name is the loaded symbol, and the specifier is the label.
//! - **Exports**, the names another file can load: top-level `def` names and top-level assigned
//!   names. Starlark does not let `load` reach a name that starts with `_`, so those are no export.

use std::sync::LazyLock;

use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Query, QueryCursor};

use crate::intel::model::{ExportEdge, FileResolvedRefs, ImportEdge};

/// `load(label, "symbol")` and `load(label, alias = "symbol")`. The label is the first argument and
/// a symbol any string after it, as in the rules.
const IMPORT_QUERY: &str = "(call function: (identifier) @_fn\n\
        arguments: (argument_list . (string (string_content) @module) (string (string_content) @local @imported))\n\
        (#eq? @_fn \"load\"))\n\
     (call function: (identifier) @_fn\n\
        arguments: (argument_list . (string (string_content) @module)\n\
            (keyword_argument name: (identifier) @local value: (string (string_content) @imported)))\n\
        (#eq? @_fn \"load\"))";

const EXPORT_QUERY: &str = "(module (function_definition name: (identifier) @export))\n\
     (module (expression_statement (assignment left: (identifier) @export)))";

static QUERIES: LazyLock<Option<(Query, Query)>> = LazyLock::new(|| {
    let language = crate::lang::language("starlark").ok()?;
    let compile = |source: &str| match Query::new(&language, source) {
        Ok(query) => Some(query),
        Err(error) => {
            tracing::debug!(%error, "stackgraph: starlark query failed to compile");
            None
        }
    };
    Some((compile(IMPORT_QUERY)?, compile(EXPORT_QUERY)?))
});

/// Fill `out.imports` and `out.exports` from the parse tree of a Starlark file.
pub(super) fn populate(source: &[u8], root: Node<'_>, out: &mut FileResolvedRefs) {
    let Some((imports, exports)) = QUERIES.as_ref() else {
        return;
    };
    read_imports(imports, source, root, out);
    read_exports(exports, source, root, out);
}

fn read_imports(query: &Query, source: &[u8], root: Node<'_>, out: &mut FileResolvedRefs) {
    let capture = |name: &str| query.capture_index_for_name(name);
    let (Some(module_at), Some(local_at), Some(imported_at)) =
        (capture("module"), capture("local"), capture("imported"))
    else {
        return;
    };
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, root, source);
    while let Some(found) = matches.next() {
        let node_of = |index: u32| found.captures().iter().find(|c| c.index == index).map(|c| c.node);
        let text_of = |index: u32| node_of(index).and_then(|node| node.utf8_text(source).ok());
        let (Some(local_node), Some(specifier), Some(imported)) =
            (node_of(local_at), text_of(module_at), text_of(imported_at))
        else {
            continue;
        };
        let Ok(local_name) = local_node.utf8_text(source) else {
            continue;
        };
        if specifier.is_empty() || local_name.is_empty() {
            continue;
        }
        out.imports.push(ImportEdge {
            local: local_name.to_string(),
            specifier: specifier.to_string(),
            imported: Some(imported.to_string()),
            is_type: false,
            local_start: local_node.start_byte() as u32,
            module_only: false,
        });
    }
}

fn read_exports(query: &Query, source: &[u8], root: Node<'_>, out: &mut FileResolvedRefs) {
    let Some(export) = query.capture_index_for_name("export") else {
        return;
    };
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, root, source);
    while let Some(found) = matches.next() {
        let Some(node) = found.captures().iter().find(|c| c.index == export).map(|c| c.node) else {
            continue;
        };
        let Ok(name) = node.utf8_text(source) else { continue };
        if !name.starts_with('_') {
            out.exports.push(ExportEdge {
                name: name.to_string(),
                name_start: node.start_byte() as u32,
            });
        }
    }
}
