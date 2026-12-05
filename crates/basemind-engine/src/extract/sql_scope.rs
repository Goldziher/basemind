//! SQL CTE scoping. A `WITH` binding shadows a table of the same name for the statement it belongs
//! to, so `WITH users AS (SELECT * FROM a.accounts) SELECT * FROM users` reads the CTE, not a
//! table called `users`. The calls query records every relation as written and cannot tell the two
//! apart, so this pass drops the calls that name a visible binding. Three cases survive: a
//! non-recursive CTE's own body and every reference before it (the name is not bound yet), and a
//! write target (a CTE can be read but not written).

use ahash::{AHashMap, AHashSet};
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
    /// Whether this binding is what `byte` names. A non-recursive binding is visible only after its
    /// own body; a recursive one is visible inside it too.
    fn hides(&self, byte: usize) -> bool {
        let in_statement = self.statement.0 <= byte && byte < self.statement.1;
        if !in_statement {
            return false;
        }
        let in_body = self.body.0 <= byte && byte < self.body.1;
        if in_body {
            return self.recursive;
        }
        self.recursive || byte >= self.body.1
    }
}

/// Drop the calls whose callee is an unqualified name bound by a CTE visible at that byte.
pub(super) fn drop_cte_references(root: Node, source: &[u8], calls: &mut Vec<Call>) {
    let mut bindings: AHashMap<String, Vec<Binding>> = AHashMap::new();
    let mut writes = AHashSet::new();
    collect(root, source, &mut bindings, &mut writes);
    if bindings.is_empty() {
        return;
    }
    calls.retain(|call| {
        let byte = call.start_byte as usize;
        if writes.contains(&byte) {
            return true;
        }
        let Some(name) = binding_name(&call.callee) else {
            return true;
        };
        match bindings.get(name.as_str()) {
            Some(visible) => !visible.iter().any(|binding| binding.hides(byte)),
            None => true,
        }
    });
}

/// The name a callee can bind with: unquoted identifiers compare without case, a quoted one keeps
/// its case, and a schema-qualified name never names a CTE.
fn binding_name(callee: &str) -> Option<String> {
    if callee.contains('.') {
        return None;
    }
    if callee.starts_with('"') {
        return Some(callee.to_string());
    }
    (!callee.is_empty()).then(|| callee.to_lowercase())
}

fn collect(node: Node, source: &[u8], out: &mut AHashMap<String, Vec<Binding>>, writes: &mut AHashSet<usize>) {
    match node.kind() {
        "statement" => collect_statement(node, source, out, writes),
        "insert" => collect_target(node, "object_reference", writes),
        "update" => collect_target(node, "relation", writes),
        "delete" => collect_delete_target(node, writes),
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect(child, source, out, writes);
    }
}

/// A `WITH` belongs to its statement: its bindings and its `TRUNCATE` targets are there.
fn collect_statement(
    statement: Node,
    source: &[u8],
    out: &mut AHashMap<String, Vec<Binding>>,
    writes: &mut AHashSet<usize>,
) {
    let recursive = has_recursive(statement);
    let mut truncates = false;
    let mut cursor = statement.walk();
    for child in statement.children(&mut cursor) {
        match child.kind() {
            "cte" => {
                if let Some(name) = cte_name(child, source) {
                    out.entry(name).or_default().push(Binding {
                        body: (child.start_byte(), child.end_byte()),
                        statement: (statement.start_byte(), statement.end_byte()),
                        recursive,
                    });
                }
            }
            "keyword_truncate" => truncates = true,
            "object_reference" if truncates => insert_start(child, writes),
            _ => {}
        }
    }
}

/// An `INSERT INTO` or `UPDATE` target is a direct child of its node.
fn collect_target(node: Node, child_kind: &str, writes: &mut AHashSet<usize>) {
    let mut cursor = node.walk();
    if let Some(target) = node.children(&mut cursor).find(|child| child.kind() == child_kind) {
        insert_start(target, writes);
    }
}

/// `DELETE FROM <table>`: the target `from` is a sibling of the `delete` keyword.
fn collect_delete_target(delete: Node, writes: &mut AHashSet<usize>) {
    let Some(statement) = delete.parent() else {
        return;
    };
    let mut cursor = statement.walk();
    if let Some(from) = statement.children(&mut cursor).find(|child| child.kind() == "from") {
        collect_target(from, "object_reference", writes);
    }
}

fn insert_start(node: Node, writes: &mut AHashSet<usize>) {
    writes.insert(node.start_byte());
}

/// The bound name: the `cte`'s first identifier, before its optional column list and `AS`.
fn cte_name(cte: Node, source: &[u8]) -> Option<String> {
    let mut cursor = cte.walk();
    let name = cte.children(&mut cursor).find(|child| child.kind() == "identifier")?;
    let text = name.utf8_text(source).ok()?;
    binding_name(text)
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
