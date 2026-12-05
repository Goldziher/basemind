//! SQL CTE scoping. A `WITH` binding shadows a table of the same name for the statement it belongs
//! to, so `WITH users AS (SELECT * FROM a.accounts) SELECT * FROM users` reads the CTE, not a
//! table called `users`. The calls query records every relation as written and cannot tell the two
//! apart, so this pass drops the calls that name a visible binding. A non-recursive CTE's own body
//! is the exception: its name is not yet bound there, so a same-named relation in it is the table.

use ahash::AHashMap;
use tree_sitter::Node;

use super::Call;

struct Binding {
    /// The `cte` node's byte range, its own body and column list.
    body: (usize, usize),
    /// The statement the `WITH` belongs to.
    statement: (usize, usize),
    recursive: bool,
}

impl Binding {
    /// Whether this binding is what `byte` names: inside its statement, except in a non-recursive
    /// body of its own, where the name still refers to the table.
    fn hides(&self, byte: usize) -> bool {
        let in_statement = self.statement.0 <= byte && byte < self.statement.1;
        if !in_statement {
            return false;
        }
        let in_body = self.body.0 <= byte && byte < self.body.1;
        !in_body || self.recursive
    }
}

/// Drop the calls whose callee is an unqualified name bound by a CTE visible at that byte.
pub(super) fn drop_cte_references(root: Node, source: &[u8], calls: &mut Vec<Call>) {
    let mut bindings: AHashMap<&str, Vec<Binding>> = AHashMap::new();
    collect(root, source, &mut bindings);
    if bindings.is_empty() {
        return;
    }
    calls.retain(|call| match bindings.get(call.callee.as_str()) {
        Some(visible) => !visible.iter().any(|binding| binding.hides(call.start_byte as usize)),
        None => true,
    });
}

fn collect<'a>(node: Node, source: &'a [u8], out: &mut AHashMap<&'a str, Vec<Binding>>) {
    if node.kind() == "statement" {
        let recursive = has_recursive(node);
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() != "cte" {
                continue;
            }
            let Some(name) = cte_name(child, source) else {
                continue;
            };
            out.entry(name).or_default().push(Binding {
                body: (child.start_byte(), child.end_byte()),
                statement: (node.start_byte(), node.end_byte()),
                recursive,
            });
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect(child, source, out);
    }
}

/// The bound name: the `cte`'s first identifier, before its optional column list and `AS`.
fn cte_name<'a>(cte: Node, source: &'a [u8]) -> Option<&'a str> {
    let mut cursor = cte.walk();
    let name = cte.children(&mut cursor).find(|child| child.kind() == "identifier")?;
    name.utf8_text(source).ok()
}

/// `WITH RECURSIVE` binds the CTE's own name inside its body.
fn has_recursive(statement: Node) -> bool {
    let mut cursor = statement.walk();
    for child in statement.children(&mut cursor) {
        match child.kind() {
            "keyword_recursive" => return true,
            "cte" => return false,
            _ => {}
        }
    }
    false
}
