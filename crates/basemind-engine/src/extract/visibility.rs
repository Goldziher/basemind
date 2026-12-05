//! Whether an outline symbol is part of its file's public surface.
//!
//! The rules are the ones each language writes down: a Rust `pub` (not `pub(crate)`), a Python name
//! without a leading `_`, a JavaScript or TypeScript `export` (or CommonJS assignment), a capitalised
//! Go name, a Java `public` or a C# `public`/`protected` modifier. A language with no rule reports
//! every top-level definition as exported, which is what an unmarked declaration means there.

use tree_sitter::Node;

use super::SymbolKind;
use crate::lang::LangId;
/// Whether the definition `node` of `kind` is exported. `nested` is true when the definition sits in
/// a function body, where nothing is exported.
pub(super) fn is_exported(
    lang: LangId,
    node: Node<'_>,
    source: &[u8],
    name: &str,
    kind: SymbolKind,
    nested: bool,
) -> bool {
    if nested {
        return false;
    }
    match lang {
        "rust" => rust_exported(node, source, kind),
        "python" => !name.starts_with('_') || (name.starts_with("__") && name.ends_with("__")),
        "javascript" | "typescript" | "tsx" => js_exported(node, source, name, kind),
        "go" => name.chars().next().is_some_and(char::is_uppercase),
        "java" => has_modifier(node, source, &["public"]),
        "csharp" => has_modifier(node, source, &["public", "protected"]),
        "c" | "cpp" => !has_modifier(node, source, &["static"]),
        "starlark" => !name.starts_with('_'),
        _ => true,
    }
}

/// Rust visibility lives on a `visibility_modifier` child: `pub` is exported, `pub(crate)`,
/// `pub(super)` and `pub(in path)` are not. A trait method, a member or an `impl` block inherits the
/// visibility of what it belongs to, so it counts as exported.
fn rust_exported(node: Node<'_>, source: &[u8], kind: SymbolKind) -> bool {
    if matches!(
        kind,
        SymbolKind::Impl
            | SymbolKind::Method
            | SymbolKind::Constructor
            | SymbolKind::Getter
            | SymbolKind::Setter
            | SymbolKind::Field
            | SymbolKind::EnumVariant
    ) {
        return true;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .filter(|child| child.kind() == "visibility_modifier")
        .any(|child| child.utf8_text(source).is_ok_and(|text| text.trim() == "pub"))
}

/// JavaScript modules export through an `export_statement` ancestor or a CommonJS assignment
/// (`exports.x = …`, `module.exports.x = …`). A class member is exported unless it is `private` or
/// its name starts with `#`.
fn js_exported(node: Node<'_>, source: &[u8], name: &str, kind: SymbolKind) -> bool {
    if name.starts_with('#') {
        return false;
    }
    if matches!(
        kind,
        SymbolKind::Method | SymbolKind::Field | SymbolKind::Getter | SymbolKind::Setter
    ) {
        return !has_modifier(node, source, &["private", "protected"]);
    }
    let mut current = node.parent();
    for _ in 0..3 {
        let Some(parent) = current else {
            break;
        };
        if parent.kind() == "export_statement" {
            return true;
        }
        current = parent.parent();
    }
    // CommonJS: the query captures the property of `exports.x = …`; the `_exports` capture it also
    // takes is not visible here, so read the assignment's left side from the enclosing statement.
    let mut current = Some(node);
    for _ in 0..4 {
        let Some(candidate) = current else {
            break;
        };
        if candidate.kind() == "expression_statement"
            && let Ok(text) = candidate.utf8_text(source)
        {
            let head = text.trim_start();
            return head.starts_with("exports.")
                || head.starts_with("module.exports") && !matches!(kind, SymbolKind::Unknown);
        }
        current = candidate.parent();
    }
    false
}

/// True when the node, or a `modifiers` child, carries one of `words` as a whole token.
fn has_modifier(node: Node<'_>, source: &[u8], words: &[&str]) -> bool {
    let carries = |candidate: Node<'_>| {
        candidate
            .utf8_text(source)
            .ok()
            .map(|text| text.split_whitespace().any(|token| words.contains(&token)))
            .unwrap_or(false)
    };
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "modifier"
            && words
                .iter()
                .any(|word| child.utf8_text(source).is_ok_and(|text| text == *word))
        {
            return true;
        }
        if child.kind() == "modifiers" {
            let mut inner = child.walk();
            if words.iter().any(|word| {
                child
                    .children(&mut inner)
                    .any(|token| token.utf8_text(source).is_ok_and(|t| t == *word))
            }) {
                return true;
            }
        }
        if child.kind() == "visibility_modifier" && carries(child) {
            return true;
        }
    }
    false
}
