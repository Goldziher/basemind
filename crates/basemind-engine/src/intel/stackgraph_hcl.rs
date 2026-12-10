//! HCL and Terraform declarations and address references read from the parse tree.
//!
//! The stack-graph rules (`tsg/hcl.tsg`) bind a reference to a declaration of the same file. The
//! module-directory join ([`crate::intel::module_terraform::directory_join`]) binds what they leave over, so
//! the file records both sides of it here, with the shapes the rules match:
//!
//! - **Declarations** are the top-level blocks the rules define, as an export named by the address
//!   they declare (`var.x`, `local.x`, `module.m`, `output.o`, `T.n`, `data.T.n`), anchored on the
//!   label or attribute name the rules define, so the byte matches an intra definition's.
//! - **References** are the address chains the rules look up: a root identifier followed by
//!   `.attr` steps. `var.x`, `local.x`, `T.n` (a managed resource, whose type holds a `_`),
//!   `data.T.n` and `module.m` are candidates for the last step the address names, and
//!   `module.m.o` is a candidate for the output `o` of the module, which the rules never bind.

use tree_sitter::Node;

use crate::intel::model::ExportEdge;

/// One address reference: its segments and the span of the last one.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Reference {
    pub path: Vec<String>,
    pub start: u32,
    pub end: u32,
}

/// The exports of a file: one per declaration of a top-level block.
pub(super) fn exports(source: &[u8], root: Node<'_>) -> Vec<ExportEdge> {
    let mut out = Vec::new();
    for block in top_level_blocks(root) {
        declare(source, block, &mut out);
    }
    out
}

/// Every address reference of the file, in source order.
pub(super) fn references(source: &[u8], root: Node<'_>) -> Vec<Reference> {
    let mut out = Vec::new();
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "variable_expr" {
            address_references(source, node, &mut out);
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

fn top_level_blocks(root: Node<'_>) -> Vec<Node<'_>> {
    let mut blocks = Vec::new();
    let mut top = root.walk();
    for body in root.named_children(&mut top).filter(|node| node.kind() == "body") {
        let mut inner = body.walk();
        blocks.extend(body.named_children(&mut inner).filter(|node| node.kind() == "block"));
    }
    blocks
}

/// The labels of `block` after its kind: consecutive quoted strings and bare identifiers, each as
/// the node the rules define (the literal inside a quoted string).
fn labels<'t>(block: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = block.walk();
    let mut labels = Vec::new();
    for child in block.named_children(&mut cursor).skip(1) {
        match child.kind() {
            "identifier" => labels.push(child),
            "string_lit" => match literal_of(child) {
                Some(literal) => labels.push(literal),
                None => break,
            },
            _ => break,
        }
    }
    labels
}

/// The `template_literal` inside a quoted string; a quoted string has other children (the quotes)
/// and none for the empty string.
fn literal_of(string: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = string.walk();
    string
        .named_children(&mut cursor)
        .find(|inner| inner.kind() == "template_literal")
}

fn text<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s str> {
    node.utf8_text(source).ok()
}

fn export(name: String, at: Node<'_>) -> ExportEdge {
    ExportEdge {
        name,
        name_start: at.start_byte() as u32,
    }
}

fn declare(source: &[u8], block: Node<'_>, out: &mut Vec<ExportEdge>) {
    let Some(kind) = block.named_child(0).filter(|n| n.kind() == "identifier") else {
        return;
    };
    let Some(kind) = text(kind, source) else { return };
    let labels = labels(block);
    let label = |index: usize| labels.get(index).and_then(|node| Some((text(*node, source)?, *node)));
    match kind {
        "variable" | "module" | "output" => {
            let prefix = if kind == "variable" { "var" } else { kind };
            if let Some((name, node)) = label(0) {
                out.push(export(format!("{prefix}.{name}"), node));
            }
        }
        "resource" => {
            if let (Some((resource_type, _)), Some((name, node))) = (label(0), label(1)) {
                out.push(export(format!("{resource_type}.{name}"), node));
            }
        }
        "data" => {
            if let (Some((data_type, _)), Some((name, node))) = (label(0), label(1)) {
                out.push(export(format!("data.{data_type}.{name}"), node));
            }
        }
        "locals" => declare_locals(source, block, out),
        _ => {}
    }
}

fn declare_locals(source: &[u8], block: Node<'_>, out: &mut Vec<ExportEdge>) {
    let mut cursor = block.walk();
    for body in block.named_children(&mut cursor).filter(|node| node.kind() == "body") {
        let mut inner = body.walk();
        for attribute in body
            .named_children(&mut inner)
            .filter(|node| node.kind() == "attribute")
        {
            let Some(name) = attribute.named_child(0).filter(|n| n.kind() == "identifier") else {
                continue;
            };
            if let Some(value) = text(name, source) {
                out.push(export(format!("local.{value}"), name));
            }
        }
    }
}

/// The attribute steps that directly follow `root`, as `(name, node)`: the run of `get_attr`
/// siblings the rules match with adjacent anchors, which `[0]`, `[*]` and `.*` end.
fn steps<'t, 's>(root: Node<'t>, source: &'s [u8]) -> Vec<(&'s str, Node<'t>)> {
    let mut steps = Vec::new();
    let mut next = root.next_named_sibling();
    while let Some(node) = next {
        if node.kind() == "comment" {
            next = node.next_named_sibling();
            continue;
        }
        if node.kind() != "get_attr" {
            break;
        }
        let Some(name) = node.named_child(0).filter(|n| n.kind() == "identifier") else {
            break;
        };
        let Some(value) = text(name, source) else { break };
        steps.push((value, name));
        next = node.next_named_sibling();
    }
    steps
}

fn address_references(source: &[u8], variable: Node<'_>, out: &mut Vec<Reference>) {
    let Some(root) = variable.named_child(0).filter(|n| n.kind() == "identifier") else {
        return;
    };
    let Some(root_name) = text(root, source) else { return };
    let steps = steps(variable, source);
    let reference = |segments: &[&str], at: Node<'_>| Reference {
        path: segments.iter().map(|segment| (*segment).to_string()).collect(),
        start: at.start_byte() as u32,
        end: at.end_byte() as u32,
    };
    match (root_name, steps.as_slice()) {
        ("var" | "local", [(name, at), ..]) => out.push(reference(&[root_name, *name], *at)),
        ("module", [(name, at), rest @ ..]) => {
            out.push(reference(&["module", *name], *at));
            if let Some((output, output_at)) = rest.first() {
                out.push(reference(&["module", *name, *output], *output_at));
            }
        }
        ("data", [(data_type, _), (name, at), ..]) => out.push(reference(&["data", *data_type, *name], *at)),
        (root_name, [(name, at), ..]) if is_resource_type(root_name) => {
            out.push(reference(&[root_name, *name], *at));
        }
        _ => {}
    }
}

/// Whether `name` can be a managed resource's type: provider types are `<provider>_<kind>`, so a
/// loop variable such as `s` or `subnet` that reads `s.id` is not mistaken for one.
fn is_resource_type(name: &str) -> bool {
    name.contains('_') && !matches!(name, "each" | "count" | "self" | "path" | "terraform")
}
