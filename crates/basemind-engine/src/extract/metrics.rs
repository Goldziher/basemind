//! Per-symbol complexity metrics, measured on the definition's syntax tree during the outline walk.
//!
//! One table of node kinds serves every language: a grammar's own kind names are distinct enough that
//! a kind another grammar does not use never matches. A language with no entry in the tables reads as
//! a function with no branches (cyclomatic 1, nesting 0).

use tree_sitter::Node;

use super::SymbolMetrics;
use super::l1::FUNCTION_SCOPE_KINDS;

/// Node kinds that add one path through a function: a branch, loop, case, handler or conditional
/// expression.
const DECISION_KINDS: &[&str] = &[
    "if_statement",
    "if_expression",
    "if_let_expression",
    "elif_clause",
    "for_statement",
    "for_in_statement",
    "for_of_statement",
    "for_expression",
    "enhanced_for_statement",
    "foreach_statement",
    "while_statement",
    "while_expression",
    "while_let_expression",
    "loop_expression",
    "do_statement",
    "match_arm",
    "case_clause",
    "switch_case",
    "switch_block_statement_group",
    "expression_case",
    "type_case",
    "communication_case",
    "catch_clause",
    "except_clause",
    "conditional_expression",
    "ternary_expression",
    "for_in_clause",
    "if_clause",
    "boolean_operator",
];

/// Node kinds that open a nesting level.
const NESTING_KINDS: &[&str] = &[
    "if_statement",
    "if_expression",
    "if_let_expression",
    "for_statement",
    "for_in_statement",
    "for_of_statement",
    "for_expression",
    "enhanced_for_statement",
    "foreach_statement",
    "while_statement",
    "while_expression",
    "while_let_expression",
    "loop_expression",
    "do_statement",
    "match_expression",
    "match_statement",
    "switch_statement",
    "switch_expression",
    "expression_switch_statement",
    "type_switch_statement",
    "select_statement",
    "try_statement",
    "try_expression",
    "with_statement",
];

/// Kinds of the `if` that an `else` chain continues; such an `if` is a sibling branch, not a deeper one.
const IF_KINDS: &[&str] = &["if_statement", "if_expression", "if_let_expression"];

/// Binary expression kinds whose `operator` field can be a short-circuit operator.
const BINARY_KINDS: &[&str] = &["binary_expression", "binary_operator", "logical_expression"];

const SHORT_CIRCUIT_OPERATORS: &[&str] = &["&&", "||", "??", "and", "or"];

/// Measure the definition at `node`. A function nested in it is a symbol of its own and is not
/// counted. `params` is the number of entries in the node's `parameters` field (or its single
/// `parameter`); `lines` is the node's row span.
pub(super) fn measure(node: Node<'_>, source: &[u8]) -> SymbolMetrics {
    let (start, end) = (node.start_position().row, node.end_position().row);
    let params = node.child_by_field_name("parameters").map_or_else(
        || u32::from(node.child_by_field_name("parameter").is_some()),
        |list| {
            let mut cursor = list.walk();
            list.named_children(&mut cursor)
                .filter(|child| !child.is_extra())
                .count() as u32
        },
    );
    let (mut cyclomatic, mut max_nesting) = (1u32, 0u32);
    let root_is_function = FUNCTION_SCOPE_KINDS.contains(&node.kind());
    let mut cursor = node.walk();
    let mut stack: Vec<(Node, u32, bool)> = node
        .children(&mut cursor)
        .map(|child| (child, 0, root_is_function))
        .collect();
    while let Some((current, depth, in_function)) = stack.pop() {
        let kind = current.kind();
        let is_function = FUNCTION_SCOPE_KINDS.contains(&kind);
        if is_function && in_function {
            continue;
        }
        if DECISION_KINDS.contains(&kind) || is_short_circuit(current, source) {
            cyclomatic += 1;
        }
        let nests = NESTING_KINDS.contains(&kind) && !continues_else_chain(current);
        let depth = depth + u32::from(nests);
        max_nesting = max_nesting.max(depth);
        let mut cursor = current.walk();
        stack.extend(
            current
                .children(&mut cursor)
                .map(|child| (child, depth, in_function || is_function)),
        );
    }
    SymbolMetrics {
        lines: (end - start) as u32 + 1,
        params,
        max_nesting,
        cyclomatic,
    }
}

fn is_short_circuit(node: Node<'_>, source: &[u8]) -> bool {
    BINARY_KINDS.contains(&node.kind())
        && node
            .child_by_field_name("operator")
            .and_then(|operator| operator.utf8_text(source).ok())
            .is_some_and(|text| SHORT_CIRCUIT_OPERATORS.contains(&text))
}

/// True for an `if` written as the `else` branch of another (`else if`): its parent is an `else`
/// clause, or the `if` it continues.
fn continues_else_chain(node: Node<'_>) -> bool {
    IF_KINDS.contains(&node.kind())
        && node
            .parent()
            .is_some_and(|parent| parent.kind() == "else_clause" || IF_KINDS.contains(&parent.kind()))
}
