//! Go declarations, imports and unbound references read from the parse tree.
//!
//! The stack-graph rules (`tsg/go.tsg`) bind a name to a declaration of the same file. The package
//! join ([`crate::intel::module_go::package_join`]) binds what they leave over, across the files of
//! a package and through package-qualified selectors, so the file records both sides of it here:
//!
//! - **Declarations** are the top-level `func`, `type`, `var` and `const` names, all of them (a
//!   sibling file sees unexported names too), and methods as `Type.Method`, each anchored on the name
//!   the rules define. `init` and `_` are no names anyone refers to and are left out.
//! - **Imports** are the `import_spec`s: the alias, or the package name `go.tsg` derives from the
//!   path, bound at the byte the rules define; a dot or blank import binds nothing and is module-only.
//! - **References** are the bare names in the positions `go.tsg` looks up, and `pkg.Name` as a
//!   qualified reference `["pkg", "Name"]` when `pkg` is a name this file's import binds (a `pkg.Type`
//!   in a type position too) or a name no rule binds (`T.Method`, a method expression on a type of a
//!   sibling file). A name of the Go universe (`nil`, `len`, `string`...) and `_` are no reference worth
//!   recording: they bind nothing a package declares.
//!
//! Only the node kinds and field names that `go.tsg` itself matches are used, plus the
//! `package_clause` of the file.

use ahash::AHashSet;
use tree_sitter::Node;

use crate::intel::model::{ExportEdge, FileResolvedRefs, ImportEdge, UnboundRef};

/// The names the language predeclares, which no file of a package declares.
const UNIVERSE: &[&str] = &[
    "any",
    "append",
    "bool",
    "byte",
    "cap",
    "clear",
    "close",
    "comparable",
    "complex",
    "complex128",
    "complex64",
    "copy",
    "delete",
    "error",
    "false",
    "float32",
    "float64",
    "imag",
    "int",
    "int16",
    "int32",
    "int64",
    "int8",
    "iota",
    "len",
    "make",
    "max",
    "min",
    "new",
    "nil",
    "panic",
    "print",
    "println",
    "real",
    "recover",
    "rune",
    "string",
    "true",
    "uint",
    "uint16",
    "uint32",
    "uint64",
    "uint8",
    "uintptr",
];

/// Fill the package clause, the exports and the imports of `out` from the parse tree.
pub(super) fn facts(source: &[u8], root: Node<'_>, out: &mut FileResolvedRefs) {
    out.package = package_name(source, root);
    out.exports.extend(exports(source, root));
    out.imports.extend(imports(source, root));
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    node.utf8_text(source).ok()
}

fn field_is(parent: Node<'_>, name: &str, node: Node<'_>) -> bool {
    parent
        .child_by_field_name(name)
        .is_some_and(|child| child.id() == node.id())
}

fn package_name(source: &[u8], root: Node<'_>) -> String {
    let mut cursor = root.walk();
    root.named_children(&mut cursor)
        .find(|node| node.kind() == "package_clause")
        .and_then(|clause| {
            let mut inner = clause.walk();
            let name = clause.named_children(&mut inner).next()?;
            text(name, source).map(str::to_string)
        })
        .unwrap_or_default()
}

fn export(source: &[u8], name: Node<'_>, receiver: Option<&str>) -> Option<ExportEdge> {
    let name_text = text(name, source).filter(|name| !matches!(*name, "_" | "init"))?;
    Some(ExportEdge {
        name: receiver.map_or_else(|| name_text.to_string(), |type_name| format!("{type_name}.{name_text}")),
        name_start: name.start_byte() as u32,
    })
}

/// The top-level declarations of the file, in source order.
fn exports(source: &[u8], root: Node<'_>) -> Vec<ExportEdge> {
    let mut out = Vec::new();
    let mut cursor = root.walk();
    for declaration in root.named_children(&mut cursor) {
        match declaration.kind() {
            "function_declaration" => out.extend(
                declaration
                    .child_by_field_name("name")
                    .and_then(|name| export(source, name, None)),
            ),
            "method_declaration" => {
                let receiver = receiver_type(source, declaration);
                out.extend(
                    declaration
                        .child_by_field_name("name")
                        .zip(receiver)
                        .and_then(|(name, receiver)| export(source, name, Some(receiver))),
                );
            }
            "type_declaration" => {
                let mut specs = declaration.walk();
                for spec in declaration
                    .named_children(&mut specs)
                    .filter(|spec| matches!(spec.kind(), "type_spec" | "type_alias"))
                {
                    out.extend(
                        spec.child_by_field_name("name")
                            .and_then(|name| export(source, name, None)),
                    );
                }
            }
            "var_declaration" | "const_declaration" => value_names(source, declaration, &mut out),
            _ => {}
        }
    }
    out
}

/// The names of the `var` and `const` specs of `declaration`, grouped or not.
fn value_names(source: &[u8], declaration: Node<'_>, out: &mut Vec<ExportEdge>) {
    let mut cursor = declaration.walk();
    for child in declaration.named_children(&mut cursor) {
        match child.kind() {
            "var_spec" | "const_spec" => spec_names(source, child, out),
            "var_spec_list" => {
                let mut inner = child.walk();
                for spec in child
                    .named_children(&mut inner)
                    .filter(|spec| spec.kind() == "var_spec")
                {
                    spec_names(source, spec, out);
                }
            }
            _ => {}
        }
    }
}

fn spec_names(source: &[u8], spec: Node<'_>, out: &mut Vec<ExportEdge>) {
    let mut cursor = spec.walk();
    out.extend(
        spec.children_by_field_name("name", &mut cursor)
            .filter_map(|name| export(source, name, None)),
    );
}

/// The type a method is declared on: `T` of `func (r T)`, `func (r *T)`, `func (r T[P])` and
/// `func (r *T[P])`.
fn receiver_type<'s>(source: &'s [u8], method: Node<'_>) -> Option<&'s str> {
    let receiver = method.child_by_field_name("receiver")?;
    let mut cursor = receiver.walk();
    let declaration = receiver
        .named_children(&mut cursor)
        .find(|node| node.kind() == "parameter_declaration")?;
    let mut declared = declaration.child_by_field_name("type")?;
    if declared.kind() == "pointer_type" {
        declared = declared.named_child(0)?;
    }
    if declared.kind() == "generic_type" {
        declared = declared.child_by_field_name("type")?;
    }
    if declared.kind() != "type_identifier" {
        return None;
    }
    text(declared, source)
}

/// The `import_spec`s of the file in source order.
fn import_specs(root: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = root.walk();
    let mut pending: Vec<Node<'_>> = root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "import_declaration")
        .collect();
    let mut specs = Vec::new();
    while let Some(next) = pending.pop() {
        let mut inner = next.walk();
        for child in next.named_children(&mut inner) {
            match child.kind() {
                "import_spec" => specs.push(child),
                "import_spec_list" => pending.push(child),
                _ => {}
            }
        }
    }
    specs.sort_by_key(|spec| spec.start_byte());
    specs
}

/// One edge per import: the name it binds at the byte the rules define (the alias, or the path
/// literal for an import without one), or a module-only edge for a dot and a blank import.
fn imports(source: &[u8], root: Node<'_>) -> Vec<ImportEdge> {
    import_specs(root)
        .into_iter()
        .filter_map(|spec| {
            let path = spec.child_by_field_name("path")?;
            let specifier = text(path, source)?.trim_matches(['"', '`']).to_string();
            let alias = spec
                .child_by_field_name("name")
                .and_then(|name| Some((name, text(name, source)?)));
            let (local, local_start) = match alias {
                Some((_, "." | "_")) => (String::new(), path.start_byte()),
                Some((name, alias)) => (alias.to_string(), name.start_byte()),
                None => (default_name(&specifier), path.start_byte()),
            };
            Some(ImportEdge {
                module_only: local.is_empty(),
                local,
                specifier,
                imported: None,
                is_type: false,
                local_start: local_start as u32,
            })
        })
        .collect()
}

/// The name an import without an alias binds, as `go.tsg` derives it: the last element of the path
/// without a `/vN` major-version suffix, up to its first character that is no letter, digit or `_`.
fn default_name(specifier: &str) -> String {
    let unversioned = match specifier.rsplit_once("/v") {
        Some((head, version)) if !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit()) => head,
        _ => specifier,
    };
    let last = unversioned.rsplit('/').next().unwrap_or_default();
    last.trim_start_matches(|c: char| !is_word(c))
        .chars()
        .take_while(|c| is_word(*c))
        .collect()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Every reference of the file the join may bind, in source order. `out.intra` and `out.imports`
/// must already be filled: they tell a name an import binds from one nothing binds.
pub(super) fn references(source: &[u8], root: Node<'_>, out: &FileResolvedRefs) -> Vec<UnboundRef> {
    let import_starts: AHashSet<u32> = out.imports.iter().map(|import| import.local_start).collect();
    let import_uses: AHashSet<u32> = out
        .intra
        .iter()
        .filter(|edge| import_starts.contains(&edge.def_start))
        .map(|edge| edge.use_start)
        .collect();
    let bound: AHashSet<u32> = out.intra.iter().map(|edge| edge.use_start).collect();
    let mut found = Vec::new();
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        match node.kind() {
            "selector_expression" => {
                let operand = node.child_by_field_name("operand").filter(|n| n.kind() == "identifier");
                let member = node.child_by_field_name("field");
                qualified(source, operand, member, &import_uses, Some(&bound), &mut found);
            }
            "qualified_type" => {
                let package = node.child_by_field_name("package");
                let member = node.child_by_field_name("name");
                qualified(source, package, member, &import_uses, None, &mut found);
            }
            "type_identifier" if is_type_reference(node) => bare(source, node, &mut found),
            "identifier" if is_value_reference(node) => bare(source, node, &mut found),
            _ => {}
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return found;
            }
        }
    }
}

/// `operand.member` as the reference `[operand, member]` at the member, when `operand` is a name an
/// import binds (in `through`) or, when `bound` is given (a selector), a name nothing binds.
fn qualified(
    source: &[u8],
    operand: Option<Node<'_>>,
    member: Option<Node<'_>>,
    through: &AHashSet<u32>,
    bound: Option<&AHashSet<u32>>,
    found: &mut Vec<UnboundRef>,
) {
    let (Some(operand), Some(member)) = (operand, member) else {
        return;
    };
    let start = operand.start_byte() as u32;
    if !through.contains(&start) && !bound.is_some_and(|bound| !bound.contains(&start)) {
        return;
    }
    let (Some(first), Some(second)) = (text(operand, source), text(member, source)) else {
        return;
    };
    found.push(UnboundRef {
        path: vec![first.to_string(), second.to_string()],
        start: member.start_byte() as u32,
        end: member.end_byte() as u32,
    });
}

fn bare(source: &[u8], node: Node<'_>, found: &mut Vec<UnboundRef>) {
    let Some(name) = text(node, source).filter(|name| *name != "_" && !UNIVERSE.contains(name)) else {
        return;
    };
    found.push(UnboundRef {
        path: vec![name.to_string()],
        start: node.start_byte() as u32,
        end: node.end_byte() as u32,
    });
}

/// Whether a `type_identifier` is a use of a type, not the name a type declaration defines or the
/// `Type` of a `pkg.Type` (which the qualified reference covers).
fn is_type_reference(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else { return false };
    match parent.kind() {
        "qualified_type" => false,
        "type_spec" | "type_alias" => !field_is(parent, "name", node),
        _ => true,
    }
}

/// Whether an `identifier` stands where `go.tsg` looks a value up, which is what leaves a name
/// declared in a sibling file unbound. Positions that declare a name or name a field are no use.
fn is_value_reference(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else { return false };
    let is = |name: &str| field_is(parent, name, node);
    match parent.kind() {
        "argument_list"
        | "variadic_argument"
        | "parenthesized_expression"
        | "expression_statement"
        | "inc_statement"
        | "dec_statement"
        | "go_statement"
        | "defer_statement"
        | "for_statement" => true,
        "call_expression" => is("function"),
        "binary_expression" => is("left") || is("right"),
        "unary_expression" | "type_assertion_expression" | "type_conversion_expression" | "selector_expression" => {
            is("operand")
        }
        "index_expression" => is("operand") || is("index"),
        "slice_expression" => is("operand") || is("start") || is("end") || is("capacity"),
        "send_statement" => is("channel") || is("value"),
        "if_statement" | "for_clause" => is("condition"),
        "expression_switch_statement" | "type_switch_statement" => is("value"),
        "receive_statement" | "range_clause" => is("right"),
        "expression_list" => is_value_list(parent),
        "literal_element" => is_value_element(parent),
        _ => false,
    }
}

/// Whether an `expression_list` holds values: the operands of an assignment, a `return`, a
/// declaration's initializers, a `case` and the right side of `:=`, not the names a declaration binds.
fn is_value_list(list: Node<'_>) -> bool {
    let Some(owner) = list.parent() else { return false };
    match owner.kind() {
        "assignment_statement" | "return_statement" => true,
        "var_spec" | "const_spec" | "expression_case" => field_is(owner, "value", list),
        "short_var_declaration" => field_is(owner, "right", list),
        _ => false,
    }
}

/// Whether a `literal_element` holds a value: a positional element or the value of a keyed one, and
/// the key of an element of a map, slice or array (the key of a struct names a field).
fn is_value_element(element: Node<'_>) -> bool {
    let Some(owner) = element.parent() else { return false };
    match owner.kind() {
        "literal_value" => true,
        "keyed_element" => {
            if field_is(owner, "value", element) {
                return true;
            }
            owner
                .parent()
                .and_then(|body| body.parent())
                .filter(|literal| literal.kind() == "composite_literal")
                .and_then(|literal| literal.child_by_field_name("type"))
                .is_some_and(|ty| {
                    matches!(
                        ty.kind(),
                        "map_type" | "slice_type" | "array_type" | "implicit_length_array_type"
                    )
                })
        }
        _ => false,
    }
}
