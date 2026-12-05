//! Per-symbol complexity metrics, measured on the definition's syntax tree during the outline walk.
//!
//! Each language with an override query reads its own table of the grammar's node kinds
//! ([`kinds_of`]); any other language reads the generic table, one list of the kinds that grammars
//! commonly share. A kind a grammar does not use never matches, so a language that falls back to the
//! generic table still gets a usable (if coarser) count, and a language with no function-like symbol
//! reads as a function with no branches (cyclomatic 1, nesting 0).

use tree_sitter::Node;

use super::SymbolMetrics;
use super::l1::FUNCTION_SCOPE_KINDS;
use crate::lang::LangId;

/// The node kinds that add paths and depth in one grammar.
struct Kinds {
    /// Kinds that add one path through a function: a branch, loop, case, handler or conditional
    /// expression.
    decision: &'static [&'static str],
    /// Kinds that open a nesting level.
    nesting: &'static [&'static str],
}

const RUST: Kinds = Kinds {
    decision: &[
        "if_expression",
        "if_let_expression",
        "for_expression",
        "while_expression",
        "while_let_expression",
        "loop_expression",
        "match_arm",
    ],
    nesting: &[
        "if_expression",
        "if_let_expression",
        "for_expression",
        "while_expression",
        "while_let_expression",
        "loop_expression",
        "match_expression",
    ],
};

const PYTHON: Kinds = Kinds {
    decision: &[
        "if_statement",
        "elif_clause",
        "for_statement",
        "while_statement",
        "case_clause",
        "except_clause",
        "conditional_expression",
        "for_in_clause",
        "if_clause",
        "boolean_operator",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "while_statement",
        "match_statement",
        "try_statement",
        "with_statement",
    ],
};

const GO: Kinds = Kinds {
    decision: &[
        "if_statement",
        "for_statement",
        "expression_case",
        "type_case",
        "communication_case",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "expression_switch_statement",
        "type_switch_statement",
        "select_statement",
    ],
};

const JAVA: Kinds = Kinds {
    decision: &[
        "if_statement",
        "for_statement",
        "enhanced_for_statement",
        "while_statement",
        "do_statement",
        "switch_block_statement_group",
        "catch_clause",
        "ternary_expression",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "enhanced_for_statement",
        "while_statement",
        "do_statement",
        "switch_expression",
        "try_statement",
    ],
};

const JAVASCRIPT: Kinds = Kinds {
    decision: &[
        "if_statement",
        "for_statement",
        "for_in_statement",
        "while_statement",
        "do_statement",
        "switch_case",
        "catch_clause",
        "ternary_expression",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "for_in_statement",
        "while_statement",
        "do_statement",
        "switch_statement",
        "try_statement",
    ],
};

const C_FAMILY: Kinds = Kinds {
    decision: &[
        "if_statement",
        "for_statement",
        "for_range_loop",
        "while_statement",
        "do_statement",
        "case_statement",
        "catch_clause",
        "conditional_expression",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "for_range_loop",
        "while_statement",
        "do_statement",
        "switch_statement",
        "try_statement",
    ],
};

const CSHARP: Kinds = Kinds {
    decision: &[
        "if_statement",
        "for_statement",
        "foreach_statement",
        "while_statement",
        "do_statement",
        "switch_section",
        "switch_expression_arm",
        "catch_clause",
        "conditional_expression",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "foreach_statement",
        "while_statement",
        "do_statement",
        "switch_statement",
        "switch_expression",
        "try_statement",
    ],
};

const BASH: Kinds = Kinds {
    decision: &[
        "if_statement",
        "elif_clause",
        "for_statement",
        "c_style_for_statement",
        "while_statement",
        "case_item",
    ],
    nesting: &[
        "if_statement",
        "for_statement",
        "c_style_for_statement",
        "while_statement",
        "case_statement",
    ],
};

/// The kinds of a language without a table of its own: the union of the kinds the grammars above
/// commonly share.
const GENERIC: Kinds = Kinds {
    decision: &[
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
    ],
    nesting: &[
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
        "with_statement",
    ],
};

/// The node-kind table of `lang`: its own when it has an override query with function-like symbols,
/// the generic table otherwise.
fn kinds_of(lang: LangId) -> &'static Kinds {
    match lang {
        "rust" => &RUST,
        "python" | "starlark" => &PYTHON,
        "go" => &GO,
        "java" => &JAVA,
        "javascript" | "typescript" | "tsx" => &JAVASCRIPT,
        "c" | "cpp" => &C_FAMILY,
        "csharp" => &CSHARP,
        "bash" => &BASH,
        _ => &GENERIC,
    }
}

/// Kinds of the `if` that an `else` chain continues; such an `if` is a sibling branch, not a deeper one.
const IF_KINDS: &[&str] = &["if_statement", "if_expression", "if_let_expression"];

/// Binary expression kinds whose `operator` field can be a short-circuit operator.
const BINARY_KINDS: &[&str] = &["binary_expression", "binary_operator", "logical_expression"];

const SHORT_CIRCUIT_OPERATORS: &[&str] = &["&&", "||", "??", "and", "or"];

/// Measure the definition at `node`, read with the kinds of `lang`. A function nested in it is a symbol of its own and is not
/// counted. `params` is the number of entries in the node's `parameters` field (or its single
/// `parameter`); `lines` is the node's row span.
pub(super) fn measure(lang: LangId, node: Node<'_>, source: &[u8]) -> SymbolMetrics {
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
    let kinds = kinds_of(lang);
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
        if kinds.decision.contains(&kind) || is_short_circuit(current, source) {
            cyclomatic += 1;
        }
        let nests = kinds.nesting.contains(&kind) && !continues_else_chain(current);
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
