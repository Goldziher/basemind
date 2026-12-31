use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use tree_sitter::{Node, Query, QueryMatch};

use super::rust_macro_items::MacroBodies;
use super::{
    ExtractError, FileMapL1, Implementation, Import, SCHEMA_VER, Symbol, SymbolKind, SymbolScope, capture_name,
};
use crate::lang::{
    CaptureClass, LangId, ParseOutcome, parse_bounded_with_progress, parse_timeout, parse_with_default_timeout,
    try_get_classified_combined_l1_query, with_parser,
};

/// The L1 outline (symbols, imports, implementations, rationale) of `source`, parsed as
/// [`crate::source_text::as_text`] so a file that is not UTF-8 is outlined at its own offsets.
pub fn extract_l1(lang: LangId, source: &[u8]) -> Result<FileMapL1, ExtractError> {
    let text = crate::source_text::as_text(source);
    let source = text.as_bytes();
    let outcome = with_parser(lang, |p| parse_with_default_timeout(p, source))?;
    extract_l1_from_parse(lang, source, outcome)
}

/// Extract the same outline as [`extract_l1`], with progress from the initial syntax parse.
///
/// The callback receives the parser's current byte offset in `source` periodically. Short
/// parses may complete without a callback. Returning [`ControlFlow::Break`] stops the parse
/// and yields `Ok(None)` without an outline.
///
/// The callback runs synchronously on the calling thread while its parser pool is borrowed.
/// Keep it short and nonblocking. The parse timeout includes time spent in the callback
/// and can only be checked after the callback returns.
///
/// ```no_run
/// # #[cfg(not(feature = "unstable-internals"))]
/// # fn main() {}
/// # #[cfg(feature = "unstable-internals")]
/// # fn main() -> Result<(), basemind_engine::extract::ExtractError> {
/// use std::ops::ControlFlow;
/// use basemind_engine::extract::l1::extract_l1_with_parse_progress;
///
/// let outline = extract_l1_with_parse_progress("rust", b"pub fn run() {}", |_| {
///     ControlFlow::Continue(())
/// })?;
/// assert!(outline.is_some());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns the same grammar, timeout, and extraction errors as [`extract_l1`].
///
/// # Panics
///
/// Calling [`with_parser`] or another API that borrows the same thread's parser pool from the
/// callback panics, even for a different language. An unwinding callback panic resumes
/// after the interrupted parser has been reset and the pool borrow has ended.
pub fn extract_l1_with_parse_progress(
    lang: LangId,
    source: &[u8],
    mut progress: impl FnMut(usize) -> ControlFlow<()>,
) -> Result<Option<FileMapL1>, ExtractError> {
    let text = crate::source_text::as_text(source);
    let source = text.as_bytes();
    let mut panic = None;
    let outcome = with_parser(lang, |parser| {
        parse_bounded_with_progress(parser, source, parse_timeout(), |offset| {
            // Stop the parse before unwinding so the panic cannot cross tree-sitter's C frames. ~keep
            match catch_unwind(AssertUnwindSafe(|| progress(offset))) {
                Ok(flow) => flow.is_break(),
                Err(payload) => {
                    panic = Some(payload);
                    true
                }
            }
        })
    })?;
    if let Some(payload) = panic {
        resume_unwind(payload);
    }
    let ControlFlow::Continue(outcome) = outcome else {
        return Ok(None);
    };
    extract_l1_from_parse(lang, source, outcome).map(Some)
}

fn extract_l1_from_parse(lang: LangId, source: &[u8], outcome: ParseOutcome) -> Result<FileMapL1, ExtractError> {
    let tree = match outcome {
        ParseOutcome::Ok(t) => t,
        ParseOutcome::Failed => return Err(ExtractError::ParseFailure),
        ParseOutcome::TimedOut => {
            return Err(ExtractError::ParseTimeout(parse_timeout()));
        }
    };
    let bodies = MacroBodies::collect(lang, tree.root_node(), source)?;
    extract_l1_from_tree(lang, &tree, source, &bodies)
}

/// Extract L1 data from a pre-parsed tree-sitter `Tree`. Separated from `extract_l1` so the
/// scanner can share one parse between L1 and L2 when eager L2 is enabled, avoiding a second
/// full parse per file on the hot path. `bodies` are the file's parsed macro bodies, shared with L2.
pub(super) fn extract_l1_from_tree(
    lang: LangId,
    tree: &tree_sitter::Tree,
    source: &[u8],
    bodies: &MacroBodies,
) -> Result<FileMapL1, ExtractError> {
    let root = tree.root_node();

    let (had_errors, error_count) = if root.has_error() {
        (true, count_error_nodes(root))
    } else {
        (false, 0)
    };

    // A query walk that hit its match limit may have dropped matches: the outline is partial.
    let mut partial = false;
    let mut combined = run_combined(lang, root, source, &mut partial)?;
    bodies.extend_l1(lang, source, &mut combined, &mut partial)?;
    let (mut symbols, imports, implementations) = combined;
    super::symbol_id::assign_scopes(lang, &mut symbols);
    let rationale = super::rationale::extract_rationale(lang, root, source);

    Ok(FileMapL1 {
        schema_ver: SCHEMA_VER,
        language: lang.to_string(),
        size_bytes: source.len() as u64,
        had_errors: had_errors || partial,
        error_count,
        symbols,
        imports,
        implementations,
        rationale,
        extract_epoch: super::EXTRACT_EPOCH,
    })
}

/// Count nodes in the tree that are tree-sitter ERROR or MISSING markers.
/// Single iterative DFS — avoids recursion blowing the stack on deeply nested code. Descends only
/// into subtrees that hold a marker (`has_error`), so one typo costs its path, not the whole tree.
fn count_error_nodes(root: Node) -> u32 {
    let mut count: u32 = 0;
    let mut cursor = root.walk();
    let mut stack: Vec<Node> = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            count = count.saturating_add(1);
        }
        stack.extend(
            node.children(&mut cursor)
                .filter(|child| child.has_error() || child.is_missing()),
        );
    }
    count
}

/// Output triple of `run_combined`: symbols, imports, and implementations extracted in one pass.
pub(super) type CombinedL1 = (Vec<Symbol>, Vec<Import>, Vec<Implementation>);

/// Walk the combined L1 query (symbols + imports + implementations) once, dispatching each
/// match by pre-classified capture index. Allocates one `QueryCursor` instead of three, cutting
/// the per-file tree-walk cost to one pass. Dispatch is an integer array lookup
/// (`classes[first_cap.index]`) instead of three `starts_with` comparisons per match. Sets
/// `partial` when the walk's match limit dropped a match.
pub(super) fn run_combined(
    lang: LangId,
    root: tree_sitter::Node,
    source: &[u8],
    partial: &mut bool,
) -> Result<CombinedL1, ExtractError> {
    let Some(cq) = try_get_classified_combined_l1_query(lang)? else {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    };
    let q = &cq.query;
    let classes = &cq.classes;
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut implementations = Vec::new();
    let mut routes = super::http::Routes::default();
    // Read once per file: a JS/TS definition is a test when a `describe`/`it`/`test` call in the
    // same file names it as its callback.
    let js_callbacks = super::test_marker::JsTestCallbacks::collect(lang, root, source);
    // Read once per file: `export { foo }` names a declaration written outside the statement.
    let js_exports = super::visibility::JsExportedNames::collect(lang, root, source);
    let dropped = super::query_walk::for_each_match(q, root, source, |m| {
        let class = m
            .captures()
            .iter()
            .map(|cap| classes[cap.index as usize])
            .find(|class| !matches!(class, CaptureClass::Other));
        match class {
            Some(CaptureClass::Symbol) => {
                if let Some(sym) = build_symbol(q, m, root, source, lang, &js_callbacks, &js_exports) {
                    symbols.push(sym);
                }
            }
            Some(CaptureClass::Import) => {
                if let Some(imp) = build_import(q, m, source) {
                    imports.push(imp);
                }
            }
            Some(CaptureClass::Impl) => {
                if let Some(imp) = build_implementation(q, m, source).filter(|_| !is_negative_impl(m)) {
                    implementations.push(imp);
                }
            }
            Some(CaptureClass::Route) => routes.push_match(q, m, source),
            Some(CaptureClass::Other) | None => {}
        }
    })?;
    *partial |= dropped;
    let mut symbols = dedupe_symbols(symbols);
    for sym in &mut symbols {
        trim_signature(sym, lang);
    }
    symbols.extend(routes.finish());
    Ok((symbols, imports, implementations))
}

/// Merge query matches that hit the same (`start_byte`, `name`) — happens when a generic
/// pattern (e.g. `const X = …` → `Const`) and a specific pattern (e.g. `const X = () => …`
/// → `Function`) both fire on one declaration. Higher `specificity()` wins; document
/// order is preserved.
///
/// O(n) via an `AHashMap` keyed by `start_byte`, with a small inner `Vec<(name, kept_index)>`
/// to disambiguate the (near-impossible) case of two distinct names sharing one `start_byte`.
/// The earlier O(n²) `iter_mut().find` implementation cost ~100 µs on files with >500 symbols;
/// this hash-lookup form stays under 5 µs on the same input. Probing by `start_byte` lets us
/// match against a borrowed `&str` name, so the name is cloned only when inserting a brand-new
/// entry — not on every probe. The inner Vec is almost always length 1 (name collisions at the
/// same start byte are vanishingly rare), so the linear scan is effectively O(1).
fn dedupe_symbols(syms: Vec<Symbol>) -> Vec<Symbol> {
    let mut keep: Vec<Symbol> = Vec::with_capacity(syms.len());
    let mut index: ahash::AHashMap<u32, Vec<(String, usize)>> = ahash::AHashMap::with_capacity(syms.len());
    for sym in syms {
        let slot = index.entry(sym.start_byte).or_default();
        if let Some(&(_, idx)) = slot.iter().find(|(name, _)| name == &sym.name) {
            let existing = &mut keep[idx];
            if sym.kind.specificity() > existing.kind.specificity() {
                existing.kind = sym.kind;
                if sym.signature.is_some() {
                    existing.signature = sym.signature;
                }
            }
            // The kept capture is the same definition, so a marker one capture read and the other
            // did not still holds: `const adds = …` is captured as a const and again as the function
            // holding the arrow, and only the function capture is a `it('adds', adds)` callback.
            existing.scope.is_test |= sym.scope.is_test;
            for d in sym.decorators {
                if !existing.decorators.contains(&d) {
                    existing.decorators.push(d);
                }
            }
            existing.scope.exported |= sym.scope.exported;
        } else {
            slot.push((sym.name.clone(), keep.len()));
            keep.push(sym);
        }
    }
    keep
}

fn build_symbol(
    q: &Query,
    m: &QueryMatch,
    root: Node,
    source: &[u8],
    lang: LangId,
    js_callbacks: &super::test_marker::JsTestCallbacks,
    js_exports: &super::visibility::JsExportedNames,
) -> Option<Symbol> {
    let mut name: Option<String> = None;
    let mut name_node: Option<Node> = None;
    let mut kind: Option<SymbolKind> = None;
    let mut start_byte = 0u32;
    let mut end_byte = 0u32;
    let mut start_row = 0u32;
    let mut start_col = 0u32;
    let mut signature: Option<String> = None;
    let mut decorators: Vec<String> = Vec::new();
    let mut scope = SymbolScope::default();
    let mut definition: Option<Node> = None;
    let mut nested = false;
    // The outline is a map of what a file defines, not of what its function bodies compute: a
    // binding declared inside a function/method/lambda is implementation detail. A *definition*
    // nested in a body (a Python `def`, a JS function, a Rust `fn`) is callable from its scope and
    // is kept, as a child of the container its range sits in.
    for cap in m.captures() {
        let cname = capture_name(q, cap.index);
        let node = cap.node;
        if cname == "symbol.name" {
            name = node
                .utf8_text(source)
                .ok()
                .map(|text| symbol_literal_name(lang, text).to_string());
            name_node = Some(node);
        } else if cname == "symbol.decorator" {
            if let Ok(text) = node.utf8_text(source) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    decorators.push(trimmed.to_string());
                }
            }
        } else if let Some(suffix) = cname.strip_prefix("symbol.") {
            let captured = match SymbolKind::from_capture_suffix(suffix) {
                SymbolKind::Field if is_static_final(node, source) => SymbolKind::Const,
                other => other,
            };
            // Decided before the signature is built: most value matches in JS and Python are
            // function locals, and their signature would be collapsed only to be dropped.
            let local = is_function_local(root, node);
            if local && is_local_binding(captured) {
                return None;
            }
            nested |= local;
            kind = Some(captured);
            let begin = after_attributes(node);
            start_byte = begin.start_byte() as u32;
            // A C or C++ function tag is its declarator, which ends at the parameter list; the
            // definition holding the body is what contains nested definitions and spans the code.
            end_byte = definition_body_node(node).end_byte() as u32;
            let p = begin.start_position();
            start_row = p.row as u32;
            start_col = p.column as u32;
            scope = definition_span(node);
            definition = Some(node);
            if let Ok(text) = node.utf8_text(source) {
                let text = text.get(begin.start_byte() - node.start_byte()..).unwrap_or(text);
                signature = signature_slice(header_text(node, begin.start_byte(), text));
                if matches!(kind, Some(SymbolKind::Method))
                    && ACCESSOR_NODES.contains(&node.kind())
                    && let Some(promoted) = detect_accessor(text)
                {
                    kind = Some(promoted);
                }
            }
            scope.metrics = matches!(
                kind,
                Some(
                    SymbolKind::Function
                        | SymbolKind::Method
                        | SymbolKind::Constructor
                        | SymbolKind::Getter
                        | SymbolKind::Setter
                )
            )
            .then(|| super::metrics::measure(lang, definition_body_node(node), source));
        }
    }

    if let (Some(node), Some(name)) = (definition, name.as_deref()) {
        scope.is_test = super::test_marker::is_test(
            lang,
            node,
            source,
            name,
            kind.unwrap_or(SymbolKind::Unknown),
            signature.as_deref().unwrap_or_default(),
            js_callbacks,
        );
        scope.exported = super::visibility::is_exported(
            lang,
            node,
            source,
            name,
            kind.unwrap_or(SymbolKind::Unknown),
            nested,
            js_exports,
        );
    }

    if lang == "sql" {
        scope.qualified_name = name_node.and_then(|n| sql_qualified_name(n, source));
    }

    if matches!(kind, Some(SymbolKind::Const))
        && let Some(sig) = name_node.and_then(|n| const_member_signature(n, source))
    {
        signature = Some(sig);
    }

    Some(Symbol {
        name: name?,
        kind: kind.unwrap_or(SymbolKind::Unknown),
        start_byte,
        end_byte,
        start_row,
        start_col,
        signature,
        decorators,
        scope,
    })
}

/// The name a captured literal stands for: a Ruby `:name` symbol literal (an `attr_reader` or
/// `Struct.new` member) is `name`; every other capture is its text.
fn symbol_literal_name(lang: LangId, text: &str) -> &str {
    if lang == "ruby" {
        text.strip_prefix(':').unwrap_or(text)
    } else {
        text
    }
}

/// The schema-qualified name of a SQL object (`public.users`), read from the `object_reference` that
/// owns `name_node`. `None` for an unqualified name, which the name itself already says.
fn sql_qualified_name(name_node: Node<'_>, source: &[u8]) -> Option<String> {
    let reference = name_node.parent().filter(|p| p.kind() == "object_reference")?;
    let qualified =
        reference.child_by_field_name("schema").is_some() || reference.child_by_field_name("database").is_some();
    let text = reference.utf8_text(source).ok().filter(|_| qualified)?;
    Some(text.split_whitespace().collect())
}

/// The span of a definition: from its first decorator or attribute to its end. A Python decorator
/// sits on the wrapping `decorated_definition`, outside the captured definition; a Rust attribute
/// and a Java or TypeScript annotation are inside it.
fn definition_span(node: Node<'_>) -> SymbolScope {
    let first = node
        .parent()
        .filter(|parent| parent.kind() == "decorated_definition")
        .unwrap_or(node);
    let (start, end) = (first.start_position(), definition_body_node(node).end_position());
    SymbolScope {
        container: None,
        qualified_name: None,
        span_start_row: start.row as u32,
        span_start_col: start.column as u32,
        end_row: end.row as u32,
        end_col: end.column as u32,
        is_test: false,
        metrics: None,
        exported: false,
    }
}

/// The signature of one constant member, `const NAME = value`, read from the declarator that owns
/// `name_node` so a declaration holding several members (`const a = 1, b = 2`, a Go `const ( ... )`
/// group) gives each its own text instead of the whole declaration.
///
/// The keyword is the declaration's own (`const`, `let`, `var`); a Python assignment has none and
/// reads as `const`. `None` for a name that is not inside a recognised declarator, which keeps the
/// header-based signature.
fn const_member_signature(name_node: Node, source: &[u8]) -> Option<String> {
    let declarator = name_node.parent()?;
    let keyword = match declarator.kind() {
        "const_spec" => "const",
        "var_spec" => "var",
        "assignment" => "const",
        "variable_declarator" => {
            let text = declarator.parent()?.utf8_text(source).ok()?;
            text.split_whitespace()
                .next()
                .filter(|w| matches!(*w, "const" | "let" | "var"))?
        }
        _ => return None,
    };
    if matches!(declarator.kind(), "const_spec" | "var_spec")
        && let Some(sig) = shared_spec_member_signature(keyword, name_node, declarator, source)
    {
        return Some(sig);
    }
    let text = source.get(name_node.start_byte()..declarator.end_byte())?;
    let member = signature_slice(std::str::from_utf8(text).ok()?)?;
    Some(format!("{keyword} {member}"))
}

/// The signature of one name in a Go spec that declares several (`const A, B = 1, 2`), pairing the
/// name with the initializer at its position so `B` reads `const B = 2` rather than the whole
/// right-hand side. `None` for a single-name spec, which keeps the declarator slice, and when the
/// initializers do not line up one-to-one with the names (a call returning several values).
fn shared_spec_member_signature(keyword: &str, name_node: Node, spec: Node, source: &[u8]) -> Option<String> {
    let mut cursor = spec.walk();
    // The grammar tags the separating commas with the `name` field too, so keep only the identifiers.
    let names: Vec<Node> = spec
        .children_by_field_name("name", &mut cursor)
        .filter(Node::is_named)
        .collect();
    if names.len() < 2 {
        return None;
    }
    let index = names.iter().position(|n| n.id() == name_node.id())?;
    let name = name_node.utf8_text(source).ok()?;
    let ty = spec.child_by_field_name("type").and_then(|t| t.utf8_text(source).ok());
    let mut head = format!("{keyword} {name}");
    if let Some(ty) = ty {
        head.push(' ');
        head.push_str(ty);
    }
    let Some(value) = spec.child_by_field_name("value") else {
        return Some(head);
    };
    let mut cursor = value.walk();
    let values: Vec<Node> = value.named_children(&mut cursor).collect();
    if values.len() != names.len() {
        return Some(head);
    }
    let init = signature_slice(values[index].utf8_text(source).ok()?)?;
    Some(format!("{head} = {init}"))
}

/// True when a field declaration's `modifiers` child holds both `static` and `final` (a Java
/// constant), in either order. Read from the keyword nodes' text, not a query: a separate `const`
/// pattern would tie with the `field` one in [`dedupe_symbols`].
fn is_static_final(node: Node, source: &[u8]) -> bool {
    let mut cursor = node.walk();
    let Some(modifiers) = node.children(&mut cursor).find(|c| c.kind() == "modifiers") else {
        return false;
    };
    let mut cursor = modifiers.walk();
    let (mut is_static, mut is_final) = (false, false);
    for keyword in modifiers.children(&mut cursor) {
        match keyword.utf8_text(source).unwrap_or_default() {
            "static" => is_static = true,
            "final" => is_final = true,
            _ => {}
        }
    }
    is_static && is_final
}

/// Node kinds (across the bundled grammars) whose subtree is a function, method or lambda body.
/// Matched by kind name so the check is language-generic; a kind that a grammar does not use
/// simply never matches.
pub(super) const FUNCTION_SCOPE_KINDS: &[&str] = &[
    "function_definition",
    "function_declaration",
    "function_item",
    "function_expression",
    "function",
    "generator_function",
    "generator_function_declaration",
    "arrow_function",
    "method_definition",
    "method_declaration",
    "method",
    "singleton_method",
    "constructor_declaration",
    "lambda",
    "lambda_expression",
    "lambda_literal",
    "closure_expression",
    "func_literal",
    "function_literal",
    "local_function_statement",
    "anonymous_function",
    "anonymous_function_creation_expression",
];

/// True when a capture of `kind` is a function-local binding rather than a definition: the outline
/// drops these from a function body, while a nested function, class or type stays as its container's
/// child.
fn is_local_binding(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Variable | SymbolKind::Const | SymbolKind::Field | SymbolKind::Decorator
    )
}

/// True when `node` sits inside a function-like scope (it has a function/method/lambda ancestor).
/// The node itself being a function does not count: top-level and class-level functions and methods
/// are kept, as are class fields and module-level bindings; function locals and nested definitions
/// are not.
///
/// Walks down from `root` (the tree `node` belongs to) rather than up through `Node::parent`, which
/// itself descends from the root on every call: one walk instead of one per ancestor.
fn is_function_local(root: Node, node: Node) -> bool {
    if root == node {
        return false;
    }
    let mut cur = root;
    loop {
        if FUNCTION_SCOPE_KINDS.contains(&cur.kind()) && !is_declarator_chain(cur, node) {
            return true;
        }
        match cur.child_with_descendant(node) {
            Some(next) if next != node => cur = next,
            _ => return false,
        }
    }
}

/// The node whose subtree holds a function's body: C and C++ tag a function by its
/// `function_declarator`, a descendant of the `function_definition` that carries the body, so the
/// metrics are read from the definition; every other tag already is the definition.
fn definition_body_node(node: Node) -> Node {
    let mut current = node;
    while let Some(parent) = current.parent() {
        match parent.kind() {
            "function_definition" if is_declarator_chain(parent, node) => return parent,
            "pointer_declarator" | "parenthesized_declarator" | "reference_declarator" => current = parent,
            _ => break,
        }
    }
    node
}

/// True when `node` is `function`'s own declarator, reached through `declarator` fields. C and C++
/// tag a function by its `function_declarator`, a child of the `function_definition`, so the
/// definition being an ancestor must not make the function look like a local of itself.
fn is_declarator_chain(function: Node, node: Node) -> bool {
    let mut declarator = function.child_by_field_name("declarator");
    while let Some(current) = declarator {
        if current == node {
            return true;
        }
        declarator = current.child_by_field_name("declarator");
    }
    false
}

/// Longest signature kept for a value-like symbol (variable, constant, field). Their "signature" is
/// the whole initialiser, which can be a multi-line call; the outline only needs its shape.
const VALUE_SIGNATURE_MAX_CHARS: usize = 80;

/// Drop signature text that costs tokens without adding information: for variables and fields the
/// name is already a field of the entry, so `MAX_RETRIES = 3` is stored as `= 3`. A constant keeps
/// its name (`const MAX_RETRIES = 3`), as it is read as a declaration, and so does an HCL header
/// (`variable "region"`), whose name sits inside a label: removing it would leave `variable ""`. A
/// long initialiser is cut at [`VALUE_SIGNATURE_MAX_CHARS`]. Definitions (functions, classes ...)
/// keep their full header.
fn trim_signature(sym: &mut Symbol, lang: LangId) {
    if !matches!(sym.kind, SymbolKind::Variable | SymbolKind::Const | SymbolKind::Field) {
        return;
    }
    let Some(sig) = sym.signature.as_deref() else {
        return;
    };
    let keeps_name = matches!(sym.kind, SymbolKind::Const) || matches!(lang, "hcl" | "terraform" | "sql" | "scss");
    let mut out = match sig.find(sym.name.as_str()) {
        Some(i) if !keeps_name && whole_word(sig, i, sym.name.len()) => {
            let mut t = String::with_capacity(sig.len());
            t.push_str(sig[..i].trim_end());
            if !t.is_empty() {
                t.push(' ');
            }
            t.push_str(sig[i + sym.name.len()..].trim_start());
            t
        }
        _ => sig.to_string(),
    };
    if out.chars().count() > VALUE_SIGNATURE_MAX_CHARS {
        let cut = out
            .char_indices()
            .nth(VALUE_SIGNATURE_MAX_CHARS)
            .map_or(out.len(), |(i, _)| i);
        out.truncate(cut);
        out.push('…');
    }
    sym.signature = if out.is_empty() { None } else { Some(out) };
}

fn whole_word(s: &str, start: usize, len: usize) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let before = s[..start].chars().next_back().is_none_or(|c| !is_word(c));
    let after = s[start + len..].chars().next().is_none_or(|c| !is_word(c));
    before && after
}

/// The JS/TS method nodes that can be a `get`/`set` accessor. A class field promoted to `method`
/// is not one, even when it is named `get` or `set` (`get = () => 1`).
const ACCESSOR_NODES: &[&str] = &["method_definition", "method_signature", "abstract_method_signature"];

/// Promote a `method_definition` capture to `Getter` or `Setter` when the source slice
/// starts with the `get`/`set` keyword (after skipping any leading modifier keywords).
/// Matching the accessor `kind` field directly in tree-sitter queries is fragile across
/// grammar versions, so we look at the bytes instead. Token scan caps at 8 to bound work
/// on pathological input.
fn detect_accessor(slice: &str) -> Option<SymbolKind> {
    for tok in slice.split_whitespace().take(8) {
        match tok {
            "get" => return Some(SymbolKind::Getter),
            "set" => return Some(SymbolKind::Setter),
            "static" | "public" | "private" | "protected" | "readonly" | "override" | "async" => {
                continue;
            }
            _ => return None,
        }
    }
    None
}

/// The part of a definition's text that precedes its body, when the grammar names the body.
///
/// The brace/semicolon scan in [`signature_slice`] suits C-family syntax but not indentation-based
/// languages: a Python `def` has no `{`, so its whole body (up to the first dict literal or `;`)
/// became the "signature", several times larger than the declaration it summarises. A `body` field
/// ends the header exactly where the grammar says the body begins.
fn header_text<'a>(node: Node, origin: usize, text: &'a str) -> &'a str {
    node.child_by_field_name("body")
        .map(|body| body.start_byte().saturating_sub(origin))
        .or_else(|| super::sql_header::header_len(node.kind(), text))
        .or_else(|| super::starlark_header::header_len(node.kind(), text))
        .and_then(|len| text.get(..len))
        .unwrap_or(text)
}

/// Reduce a symbol's full body text down to a single-line signature header.
///
/// Strategy: walk byte-by-byte from the start of the node's text until we hit the first
/// `{` (function/class/interface body) or `;` (statement terminator for type aliases,
/// const declarations, interface members). Everything before that becomes the signature,
/// with internal whitespace runs collapsed to single spaces — this keeps multi-line
/// generic parameter lists readable as `function foo< T extends Bar, U > (x): T`.
///
/// Returns `None` for empty/whitespace-only signatures so callers can leave the field unset.
fn signature_slice(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut end = bytes.len();
    if let Some(i) = memchr::memchr2(b'{', b';', bytes) {
        end = i;
    }
    let slice = &text[..end];

    if is_already_collapsed(slice) {
        return if slice.is_empty() {
            None
        } else {
            Some(slice.to_string())
        };
    }

    let mut collapsed = String::with_capacity(slice.len());
    for word in slice.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    if collapsed.is_empty() { None } else { Some(collapsed) }
}

/// True when `split_whitespace` would reproduce `slice` byte-for-byte: the slice is pure ASCII,
/// has no leading/trailing whitespace, and contains no run of two-or-more whitespace bytes nor
/// any whitespace byte other than a single space (tab, newline, etc.). Conservatively requires
/// ASCII so byte-level whitespace checks fully cover Unicode-whitespace semantics.
fn is_already_collapsed(slice: &str) -> bool {
    let bytes = slice.as_bytes();
    if bytes.is_empty() {
        return true;
    }
    if !slice.is_ascii() {
        return false;
    }
    if bytes[0].is_ascii_whitespace() || bytes[bytes.len() - 1].is_ascii_whitespace() {
        return false;
    }
    let mut prev_ws = false;
    for &b in bytes {
        if b.is_ascii_whitespace() {
            if b != b' ' || prev_ws {
                return false;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
    }
    true
}

/// `impl !Send for X {}` declares that `X` does NOT implement the trait.
fn is_negative_impl(m: &QueryMatch) -> bool {
    m.captures().iter().any(|cap| {
        let node = cap.node;
        node.kind() == "impl_item" && {
            let mut cursor = node.walk();
            node.children(&mut cursor).any(|c| c.kind() == "!")
        }
    })
}

/// Build an `Implementation` from a query match that contains:
/// - `@impl.trait_name` — the parent / trait / interface identifier node.
/// - `@impl.implementor` (optional) — the implementing type identifier node.
///   When absent (TSLP-adapted patterns), the implementor is inferred by walking
///   the `@impl.range` node's named ancestors to find the nearest identifier.
/// - `@impl.range` (optional) — the containing declaration node; used for position
///   when `@impl.trait_name` itself carries no useful start position.
fn build_implementation(q: &Query, m: &QueryMatch, source: &[u8]) -> Option<Implementation> {
    let mut trait_name: Option<String> = None;
    let mut impl_type: Option<String> = None;
    let mut range_node: Option<Node> = None;
    let mut trait_node: Option<Node> = None;

    for cap in m.captures() {
        let cname = capture_name(q, cap.index);
        match cname {
            "impl.trait_name" => {
                trait_name = cap.node.utf8_text(source).ok().map(|s| s.to_string());
                trait_node = Some(cap.node);
            }
            "impl.implementor" => impl_type = implementor_name(cap.node, source),
            "impl.range" => {
                range_node = Some(cap.node);
            }
            _ => {}
        }
    }

    let trait_name = trait_name?;

    let impl_type = impl_type.or_else(|| {
        let anchor = range_node.or(trait_node)?;
        implementor_from_ancestor(anchor, source)
    })?;

    let pos_node = range_node.or(trait_node)?;
    let p = pos_node.start_position();

    Some(Implementation {
        trait_name,
        impl_type,
        start_byte: pos_node.start_byte() as u32,
        start_row: p.row as u32,
        start_col: p.column as u32,
    })
}

/// The name an implementing type is indexed under. A path or generic type is named by its last
/// segment (`Pipe` of `c::Pipe<T>`), as an inherent impl's symbol is; any other type (a reference,
/// tuple, unit, array, slice, pointer or primitive self type of a Rust impl) by its text as written
/// on one line: each whitespace run is one space, or none inside a bracket or before a separator,
/// so `&mut T`, `(IpAddr, u16)`, `()` and `&[SocketAddr]` read the same however they are wrapped.
fn implementor_name(node: Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "scoped_type_identifier" => implementor_name(node.child_by_field_name("name")?, source),
        "generic_type" => implementor_name(node.child_by_field_name("type")?, source),
        _ => {
            let mut name = String::with_capacity(node.byte_range().len());
            for word in node.utf8_text(source).ok()?.split_ascii_whitespace() {
                if !name.is_empty() && !name.ends_with(['(', '[', '<']) && !word.starts_with([')', ']', '>', ',', ';'])
                {
                    name.push(' ');
                }
                name.push_str(word);
            }
            (!name.is_empty()).then_some(name)
        }
    }
}

/// Walk up the tree from `node` to find the nearest named ancestor that has an
/// identifier / type-identifier child in the `name` field. Returns the text of
/// that identifier. Used to infer the implementing type from TSLP patterns that
/// only capture the trait name and the whole expression node.
fn implementor_from_ancestor(node: Node, source: &[u8]) -> Option<String> {
    /// Extract non-empty text from a node field, returning `None` if absent or empty.
    fn field_text<'a>(parent: Node<'a>, field: &str, src: &'a [u8]) -> Option<&'a str> {
        let n = parent.child_by_field_name(field)?;
        let t = n.utf8_text(src).ok()?;
        if t.is_empty() { None } else { Some(t) }
    }

    let mut current = node;
    for _ in 0..8 {
        let parent = current.parent()?;
        if let Some(text) = field_text(parent, "name", source) {
            return Some(text.to_string());
        }
        if let Some(type_node) = parent.child_by_field_name("type") {
            let leaf_text = (type_node.child_count() == 0)
                .then(|| type_node.utf8_text(source).ok())
                .flatten()
                .filter(|t| !t.is_empty());
            if let Some(text) = leaf_text {
                return Some(text.to_string());
            }
        }
        current = parent;
    }
    None
}

/// The node a definition's range starts at: the one after its leading `attributes` field, which
/// Rust's grammar nests inside the item, so a symbol starts at `pub fn`, not at `#[test]`.
fn after_attributes(node: Node<'_>) -> Node<'_> {
    let mut next = node.child_by_field_name("attributes").and_then(|a| a.next_sibling());
    while let Some(sibling) = next.filter(|n| n.is_extra()) {
        next = sibling.next_sibling();
    }
    next.unwrap_or(node)
}

fn build_import(q: &Query, m: &QueryMatch, source: &[u8]) -> Option<Import> {
    let mut range_node = None;
    let mut module: Option<String> = None;

    for cap in m.captures() {
        let cname = capture_name(q, cap.index);
        match cname {
            "import.range" => range_node = Some(cap.node),
            "import.module" => {
                module = cap.node.utf8_text(source).ok().map(|s| s.to_string());
            }
            _ => {}
        }
    }

    let node = range_node?;
    let raw = node.utf8_text(source).ok()?.to_string();
    Some(Import {
        module,
        raw,
        start_byte: node.start_byte() as u32,
        end_byte: node.end_byte() as u32,
    })
}

#[cfg(test)]
#[path = "l1_tests.rs"]
mod tests;
