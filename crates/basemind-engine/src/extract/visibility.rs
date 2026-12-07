//! Whether an outline symbol is part of its file's public surface.
//!
//! The rules are the ones each language writes down: a Rust `pub` (not `pub(crate)`), a Python name
//! without a leading `_`, a JavaScript or TypeScript `export` (or CommonJS assignment), a capitalised
//! Go name, a Java `public` or a C# `public`/`protected` modifier. A language with no rule reports
//! every top-level definition as exported, which is what an unmarked declaration means there.

use ahash::AHashSet;
use tree_sitter::Node;

use super::SymbolKind;
use crate::lang::LangId;

/// The names a JavaScript or TypeScript file exports in a clause separate from its declaration
/// (`export { foo }`, `export default foo`). The declaration is not inside the `export_statement`,
/// so the ancestor walk cannot see it; collected once per file instead of per symbol.
#[derive(Default)]
pub(super) struct JsExportedNames(AHashSet<String>);

impl JsExportedNames {
    pub(super) fn collect(lang: LangId, root: Node<'_>, source: &[u8]) -> Self {
        if !matches!(lang, "javascript" | "typescript" | "tsx") {
            return Self::default();
        }
        let mut names = AHashSet::new();
        let mut cursor = root.walk();
        for statement in root.children(&mut cursor) {
            if statement.kind() == "export_statement" {
                collect_export_names(statement, source, &mut names);
            }
        }
        Self(names)
    }

    fn contains(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

fn collect_export_names(statement: Node<'_>, source: &[u8], names: &mut AHashSet<String>) {
    let mut cursor = statement.walk();
    for child in statement.children(&mut cursor) {
        match child.kind() {
            // `export { foo, bar as baz }`: the declaration is named by `name`; an alias is only
            // the name the module exposes it under.
            "export_clause" => {
                let mut inner = child.walk();
                for specifier in child
                    .children(&mut inner)
                    .filter(|node| node.kind() == "export_specifier")
                {
                    if let Some(name) = specifier.child_by_field_name("name")
                        && let Ok(text) = name.utf8_text(source)
                    {
                        names.insert(text.to_string());
                    }
                }
            }
            // `export default foo;` is a value, not a declaration; a default-declared function or
            // class sits inside the statement already and the ancestor walk finds it.
            "identifier" => {
                if let Ok(text) = child.utf8_text(source) {
                    names.insert(text.to_string());
                }
            }
            _ => {}
        }
    }
}

/// Whether the definition `node` of `kind` is exported. `nested` is true when the definition sits in
/// a function body, where nothing is exported.
pub(super) fn is_exported(
    lang: LangId,
    node: Node<'_>,
    source: &[u8],
    name: &str,
    kind: SymbolKind,
    nested: bool,
    exported_names: &JsExportedNames,
) -> bool {
    if nested {
        return false;
    }
    match lang {
        "rust" => rust_exported(node, source, kind),
        "python" => !name.starts_with('_') || (name.starts_with("__") && name.ends_with("__")),
        "javascript" | "typescript" | "tsx" => js_exported(node, source, name, kind, exported_names),
        "go" => name.chars().next().is_some_and(char::is_uppercase),
        "java" => has_modifier(node, source, &["public"]),
        "csharp" => has_modifier(node, source, &["public", "protected"]),
        "c" | "cpp" => c_family_exported(node, source),
        "starlark" => !name.starts_with('_'),
        _ => true,
    }
}

/// C and C++: `static` on the declaring definition keeps a symbol inside its translation unit, and
/// a class member is exported only from a `public` section (a `class` defaults to private, a
/// `struct` and a `union` to public).
fn c_family_exported(node: Node<'_>, source: &[u8]) -> bool {
    let declaring = c_declaring_node(node);
    !carries_token(declaring, source, "static") && !c_member_is_private(declaring, source)
}

/// The declaration a C/C++ tag belongs to. The query tags a function by its `function_declarator`,
/// a descendant of the `function_definition` or `declaration` that carries the storage class and
/// the access section.
fn c_declaring_node(node: Node<'_>) -> Node<'_> {
    let mut current = node;
    for _ in 0..4 {
        if matches!(
            current.kind(),
            "function_definition" | "declaration" | "field_declaration" | "translation_unit"
        ) {
            break;
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    current
}

/// True when `node` carries `token` as a whole storage-class or accessibility child.
fn carries_token(node: Node<'_>, source: &[u8], token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| {
        matches!(
            child.kind(),
            "storage_class_specifier" | "accessibility_modifier" | "modifier"
        ) && child.utf8_text(source).is_ok_and(|text| text == token)
    })
}

/// True when a C++ member sits in a `private` or `protected` section of its class.
fn c_member_is_private(node: Node<'_>, source: &[u8]) -> bool {
    let Some(list) = node.parent().filter(|parent| parent.kind() == "field_declaration_list") else {
        return false;
    };
    let mut sibling = node.prev_sibling();
    while let Some(current) = sibling {
        if current.kind() == "access_specifier" {
            let access = current
                .utf8_text(source)
                .unwrap_or_default()
                .trim()
                .trim_end_matches(':');
            return matches!(access, "private" | "protected");
        }
        sibling = current.prev_sibling();
    }
    list.parent().is_some_and(|owner| owner.kind() == "class_specifier")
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
fn js_exported(node: Node<'_>, source: &[u8], name: &str, kind: SymbolKind, exported_names: &JsExportedNames) -> bool {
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
    // `const foo = 1; export { foo };` and `function f() {} export default f;` export a name the
    // declaration's own statement does not carry. Only a top-level declaration can be exported.
    if node.parent().is_some_and(|parent| parent.kind() == "program") && exported_names.contains(name) {
        return true;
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
        if matches!(child.kind(), "accessibility_modifier" | "storage_class_specifier")
            && words
                .iter()
                .any(|word| child.utf8_text(source).is_ok_and(|text| text == *word))
        {
            return true;
        }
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
