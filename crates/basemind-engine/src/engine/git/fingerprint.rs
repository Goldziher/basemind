//! Structural-fingerprint helpers for `symbol_history` and `blame_symbol`: the hash a symbol's body
//! is compared by across revisions.

use std::sync::Arc;

use super::common::normalize_for_history;
use crate::engine::error::EngineError;
use crate::engine::outline_cache::{OutlineCache, OutlineEntry};
use crate::engine::pick::SignatureKey;
use crate::extract::SymbolKind;
use crate::lang::{LangId, ParseOutcome, parse_with_default_timeout, with_parser};

/// `symbol_history` fingerprint mode. Picked per-call via the `hash_mode` request param.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HashMode {
    /// Default. Byte-level fingerprint after `normalize_for_history` strips comments and
    /// collapses whitespace runs. Cheap, language-aware, but couples to string-literal
    /// whitespace (collapsing inside strings is documented as an accepted trade-off).
    Normalized,
    /// AST-shape fingerprint over the symbol's tree-sitter subtree. Formatter-stable,
    /// comment-stable. Includes literal *contents* so e.g. swapping a string-literal value
    /// still registers as a body change.
    Structural,
    /// Same as `Structural` but ignores literal contents — string/number leaves contribute
    /// only their node kind, not their text. Useful for "did the logic change, ignoring
    /// i18n / docstring churn" workflows. Will produce false negatives for changes that
    /// only modify literal values.
    StructuralLoose,
}

pub(super) fn parse_hash_mode(s: &str) -> Result<HashMode, EngineError> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "normalized" => HashMode::Normalized,
        "structural" => HashMode::Structural,
        "structural_loose" => HashMode::StructuralLoose,
        other => {
            return Err(EngineError::invalid_argument(format!(
                "unknown hash_mode: {other} (expected normalized|structural|structural_loose)"
            )));
        }
    })
}

/// Look up `(oid, lang)` in the outline cache; on miss, parse `source` via `extract_l1` and
/// insert a freshly built `OutlineEntry`. Returns the cached entry either way. Errors
/// surface as `None` so the caller can treat parse failures the same as "blob missing".
pub(super) fn outline_entry_for_blob(
    cache: &OutlineCache,
    oid: gix::ObjectId,
    lang: LangId,
    source: Vec<u8>,
) -> Option<Arc<OutlineEntry>> {
    let key = (oid, lang);
    if let Some(entry) = cache.get(&key) {
        return Some(entry);
    }
    let map = Arc::new(crate::extract::l1::extract_l1(lang, &source).ok()?);
    let entry = Arc::new(OutlineEntry {
        map,
        source: Arc::new(source),
    });
    cache.put(key, Arc::clone(&entry));
    Some(entry)
}

/// Compute a symbol-history fingerprint from an outline cache entry, choosing the strategy
/// based on `mode`. `signature` names the definition among the same-named symbols of the file by
/// its signature; when none has that signature (it was edited), `occurrence` picks among them, as
/// [`Picked::occurrence`](crate::engine::pick::Picked) counts them. Returns the fingerprint as a `Vec<u8>` so the caller can compare
/// successive results with `==` regardless of which mode produced them.
pub(super) fn symbol_fingerprint(
    entry: &OutlineEntry,
    name: &str,
    kind: Option<SymbolKind>,
    occurrence: usize,
    signature: Option<&SignatureKey>,
    lang: LangId,
    mode: HashMode,
) -> Option<Vec<u8>> {
    let symbols = &entry.map.symbols;
    let same_name = symbols
        .iter()
        .filter(|s| s.name == name && kind.is_none_or(|k| s.kind == k));
    let sym = signature
        .and_then(|key| crate::engine::pick::nth_with_signature(symbols, same_name.clone(), occurrence, key))
        .or_else(|| crate::engine::pick::nth_occurrence(symbols, same_name, occurrence))?;
    symbol_body_fingerprint(entry, sym, lang, mode)
}

/// The fingerprint of one chosen definition, in `mode`. Symbol history compares it between
/// revisions; the move detector compares it between two files of one commit.
pub(super) fn symbol_body_fingerprint(
    entry: &OutlineEntry,
    symbol: &crate::extract::Symbol,
    lang: LangId,
    mode: HashMode,
) -> Option<Vec<u8>> {
    let s = symbol.start_byte as usize;
    let e = (symbol.end_byte as usize).min(entry.source.len());
    if s >= e {
        return None;
    }
    match mode {
        HashMode::Normalized => Some(normalize_for_history(lang, &entry.source[s..e])),
        HashMode::Structural | HashMode::StructuralLoose => {
            let include_literals = matches!(mode, HashMode::Structural);
            structural_hash_of_symbol(lang, &entry.source, (s, e), include_literals).map(|h| h.to_vec())
        }
    }
}

/// AST-structural fingerprint for a symbol's subtree.
///
/// Re-parses `source` with tree-sitter, finds the node whose byte range matches `range`,
/// then DFS-walks the subtree feeding `(node_kind_name, identifier_or_literal_text)` pairs
/// into a blake3 hasher. Comments and other `is_extra()` nodes are skipped entirely,
/// non-named nodes (anonymous tokens like `{`, `(`) contribute nothing — this is what makes
/// the hash formatter-stable.
///
/// When `include_literals` is false, literal-leaf nodes (strings, numbers, booleans)
/// contribute only their kind name, not their text. Identifiers always contribute their
/// text — renaming a local variable always moves the hash.
fn structural_hash_of_symbol(
    lang: LangId,
    source: &[u8],
    range: (usize, usize),
    include_literals: bool,
) -> Option<[u8; 32]> {
    let tree = parse(lang, source)?;
    if let Some(node) = find_node_for_range(tree.root_node(), range.0, range.1) {
        return Some(hash_node(node, source, include_literals));
    }
    // No node spans exactly the symbol when it was read out of a macro body, which the file's own
    // parse leaves as an opaque token tree. Parse the symbol's text alone and hash the item it
    // holds; hashing the smallest enclosing node would fingerprint the whole macro body instead.
    let text = &source[range.0..range.1];
    let sub = parse(lang, text)?;
    let root = sub.root_node();
    let mut cursor = root.walk();
    let item = root
        .named_children(&mut cursor)
        .find(|n| !n.is_extra())
        .filter(|_| !root.has_error());
    Some(match item {
        Some(item) => hash_node(item, text, include_literals),
        None => *blake3::hash(&normalize_for_history(lang, text)).as_bytes(),
    })
}

fn parse(lang: LangId, source: &[u8]) -> Option<tree_sitter::Tree> {
    match with_parser(lang, |p| parse_with_default_timeout(p, source)).ok()? {
        ParseOutcome::Ok(t) => Some(t),
        _ => None,
    }
}

fn hash_node(node: tree_sitter::Node, source: &[u8], include_literals: bool) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    walk_structural(node, source, include_literals, &mut hasher);
    *hasher.finalize().as_bytes()
}

/// The node spanning exactly `start..end`, if the tree has one.
fn find_node_for_range(root: tree_sitter::Node, start: usize, end: usize) -> Option<tree_sitter::Node> {
    let mut node = root;
    let mut cursor = root.walk();
    loop {
        if node.start_byte() == start && node.end_byte() == end {
            return Some(node);
        }
        node = node
            .children(&mut cursor)
            .find(|c| c.start_byte() <= start && c.end_byte() >= end)?;
    }
}

/// Anonymous tokens that only lay code out (a line end that stands for `;` included). Every other anonymous token (operators, keywords)
/// carries meaning and moves the hash.
const LAYOUT_TOKENS: &[&str] = &["(", ")", "[", "]", "{", "}", ",", ";", ":", "\n", "\0"];

fn walk_structural(node: tree_sitter::Node, source: &[u8], include_literals: bool, hasher: &mut blake3::Hasher) {
    if node.is_extra() {
        return;
    }
    let kind_name = node.kind();
    hasher.update(&(kind_name.len() as u32).to_le_bytes());
    hasher.update(kind_name.as_bytes());

    let mut cursor = node.walk();
    let children: Vec<tree_sitter::Node> = node
        .children(&mut cursor)
        .filter(|c| !c.is_extra() && (c.is_named() || !LAYOUT_TOKENS.contains(&c.kind())))
        .collect();
    let has_named_child = children.iter().any(tree_sitter::Node::is_named);

    if !has_named_child {
        let leaf_literal = is_literal_kind(kind_name);
        let emit_text = is_identifier_kind(kind_name) || (include_literals && leaf_literal);
        if emit_text && let Ok(text) = node.utf8_text(source) {
            hasher.update(&(text.len() as u32).to_le_bytes());
            hasher.update(text.as_bytes());
            return;
        }
        if leaf_literal {
            hasher.update(&0u32.to_le_bytes());
            return;
        }
    }
    hasher.update(&(children.len() as u32).to_le_bytes());
    for child in children {
        if child.is_named() {
            walk_structural(child, source, include_literals, hasher);
        } else {
            let token = child.kind();
            hasher.update(&[1]);
            hasher.update(&(token.len() as u32).to_le_bytes());
            hasher.update(token.as_bytes());
        }
    }
}

fn is_identifier_kind(kind: &str) -> bool {
    matches!(
        kind,
        "identifier"
            | "property_identifier"
            | "type_identifier"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
            | "field_identifier"
            | "scoped_identifier"
            | "scoped_type_identifier"
            | "namespace_identifier"
    )
}

/// Whether a leaf of this kind holds a literal's contents. Grammars name theirs `*_literal`
/// (`integer_literal`, `decimal_integer_literal`, `number_literal`, `rune_literal`), so the suffix
/// covers every language; the list holds the names that do not follow it.
fn is_literal_kind(kind: &str) -> bool {
    kind.ends_with("literal")
        || matches!(
            kind,
            "string"
                | "string_fragment"
                | "string_content"
                | "interpreted_string_literal_content"
                | "raw_string_literal_content"
                | "escape_sequence"
                | "template_string"
                | "template_substitution"
                | "number"
                | "integer"
                | "float"
                | "true"
                | "false"
                | "null"
                | "none"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(src: &str) -> OutlineEntry {
        OutlineEntry {
            map: Arc::new(crate::extract::l1::extract_l1("rust", src.as_bytes()).expect("extract")),
            source: Arc::new(src.as_bytes().to_vec()),
        }
    }

    fn fingerprint(src: &str, name: &str, mode: HashMode) -> Vec<u8> {
        symbol_fingerprint(&entry(src), name, None, 0, None, "rust", mode).expect("fingerprint")
    }

    #[test]
    fn a_symbol_inside_a_macro_body_is_fingerprinted_on_its_own() {
        let before = "cfg_x! {\n    fn a() { one() }\n    fn b() { two() }\n}\n";
        let b_changed = "cfg_x! {\n    fn a() { one() }\n    fn b() { three() }\n}\n";
        let a_changed = "cfg_x! {\n    fn a() { four() }\n    fn b() { two() }\n}\n";
        for mode in [HashMode::Structural, HashMode::StructuralLoose] {
            let a = fingerprint(before, "a", mode);
            assert_ne!(a, fingerprint(before, "b", mode), "a and b hash the whole macro body");
            assert_eq!(a, fingerprint(b_changed, "a", mode), "a sibling's edit moved a's hash");
            assert_ne!(
                a,
                fingerprint(a_changed, "a", mode),
                "a's own edit did not move its hash"
            );
        }
    }

    #[test]
    fn a_macro_body_symbol_hashes_like_the_same_item_written_at_file_level() {
        let in_macro = "cfg_x! {\n    fn a() { one(1) }\n}\n";
        let top = "fn a() { one(1) }\n";
        assert_eq!(
            fingerprint(in_macro, "a", HashMode::Structural),
            fingerprint(top, "a", HashMode::Structural)
        );
    }

    #[test]
    fn a_signature_follows_its_definition_past_a_same_named_one_inserted_above() {
        let old = "impl B {\n    fn new() -> u32 { 1 }\n}\n";
        let new = "impl A {\n    fn new(a: u32) -> u32 { a }\n}\nimpl B {\n    fn new() -> u32 { 1 }\n}\n";
        let old_entry = entry(old);
        let new_entry = entry(new);
        let symbols = &new_entry.map.symbols;
        let candidates: Vec<&crate::extract::Symbol> = symbols.iter().filter(|s| s.name == "new").collect();
        let picked = candidates[1];
        let key = crate::engine::pick::signature_key(symbols, &candidates, picked);
        let in_new = symbol_fingerprint(&new_entry, "new", None, 1, Some(&key), "rust", HashMode::Normalized);
        let in_old = symbol_fingerprint(&old_entry, "new", None, 1, Some(&key), "rust", HashMode::Normalized);
        // The old file has one `new`, so position 1 does not exist there by order alone.
        assert_eq!(in_old, in_new);
        assert!(in_old.is_some());
        assert_eq!(
            symbol_fingerprint(&old_entry, "new", None, 1, None, "rust", HashMode::Normalized),
            None,
            "by order alone the definition is not found"
        );
    }

    #[test]
    fn a_container_tells_two_same_signature_methods_apart() {
        let old = "impl A {\n    fn new() -> u32 { 1 }\n}\nimpl B {\n    fn new() -> u32 { 2 }\n}\n";
        let inserted =
            "impl A {\n    fn newer() {}\n    fn new() -> u32 { 1 }\n}\nimpl B {\n    fn new() -> u32 { 2 }\n}\n";
        let old_entry = entry(old);
        let symbols = &old_entry.map.symbols;
        let candidates: Vec<&crate::extract::Symbol> = symbols.iter().filter(|s| s.name == "new").collect();
        let key = crate::engine::pick::signature_key(symbols, &candidates, candidates[1]);
        assert_eq!(key.container.as_deref(), Some("B"), "the second `new` is B's");
        assert_eq!(
            symbol_fingerprint(&old_entry, "new", None, 1, Some(&key), "rust", HashMode::Normalized),
            symbol_fingerprint(
                &entry(inserted),
                "new",
                None,
                1,
                Some(&key),
                "rust",
                HashMode::Normalized
            ),
            "the same key names B's `new` after a definition is inserted above A's"
        );
    }

    /// `(language, source, source with a comment added)`: `a + 1 < 7 && b` in each language, with
    /// an operator of each kind and a number, so one edit of each can be told apart.
    const SOURCES: [(LangId, &str, &str); 5] = [
        (
            "rust",
            "fn g(a: i32, b: bool) -> bool { a + 1 < 7 && b }",
            "fn g(a: i32, b: bool) -> bool { /* c */ a + 1 < 7 && b }",
        ),
        (
            "go",
            "func g(a int, b bool) bool { return a + 1 < 7 && b }",
            "func g(a int, b bool) bool { /* c */ return a + 1 < 7 && b }",
        ),
        (
            "java",
            "class A { boolean g(int a, boolean b) { return a + 1 < 7 && b; } }",
            "class A { boolean g(int a, boolean b) { /* c */ return a + 1 < 7 && b; } }",
        ),
        (
            "c",
            "int g(int a, int b) { return a + 1 < 7 && b; }",
            "int g(int a, int b) { /* c */ return a + 1 < 7 && b; }",
        ),
        (
            "typescript",
            "function g(a: number, b: boolean): boolean { return a + 1 < 7 && b; }",
            "function g(a: number, b: boolean): boolean { /* c */ return a + 1 < 7 && b; }",
        ),
    ];

    const PYTHON: (LangId, &str, &str) = (
        "python",
        "def g(a, b):\n    return a + 1 < 7 and b",
        "def g(a, b):\n    # c\n    return a + 1 < 7 and b",
    );

    fn cases() -> impl Iterator<Item = (LangId, &'static str, &'static str)> {
        SOURCES.into_iter().chain([PYTHON])
    }

    fn whole(lang: LangId, src: &str, include_literals: bool) -> [u8; 32] {
        structural_hash_of_symbol(lang, src.as_bytes(), (0, src.len()), include_literals).expect("hash")
    }

    #[test]
    fn an_operator_edit_moves_the_structural_hash_in_every_language() {
        for (lang, src, _) in cases() {
            let (and, or) = if lang == "python" { ("and", "or") } else { ("&&", "||") };
            let edits = [("+", "-"), ("<", "<="), (and, or)];
            for (from, to) in edits {
                let edited = src.replacen(from, to, 1);
                assert_ne!(edited, src, "{lang}: `{from}` is not in the fixture");
                for include_literals in [true, false] {
                    assert_ne!(
                        whole(lang, src, include_literals),
                        whole(lang, &edited, include_literals),
                        "{lang}: `{from}` to `{to}` did not move the hash (literals {include_literals})"
                    );
                }
            }
        }
    }

    #[test]
    fn a_literal_edit_moves_only_the_hash_that_includes_literals() {
        for (lang, src, _) in cases() {
            let edited = src.replacen('7', "8", 1);
            assert_ne!(
                whole(lang, src, true),
                whole(lang, &edited, true),
                "{lang}: literal ignored"
            );
            assert_eq!(
                whole(lang, src, false),
                whole(lang, &edited, false),
                "{lang}: literal moved the loose hash"
            );
        }
    }

    #[test]
    fn a_rename_moves_the_structural_hash_in_every_language() {
        for (lang, src, _) in cases() {
            let renamed = src.replacen("g(", "h(", 1);
            assert_ne!(
                whole(lang, src, true),
                whole(lang, &renamed, true),
                "{lang}: rename ignored"
            );
        }
    }

    #[test]
    fn whitespace_and_comment_edits_leave_the_structural_hash_alone() {
        for (lang, src, commented) in cases() {
            let spaced = src.replace(' ', "  ");
            for include_literals in [true, false] {
                let hash = whole(lang, src, include_literals);
                assert_eq!(
                    hash,
                    whole(lang, &spaced, include_literals),
                    "{lang}: whitespace moved the hash"
                );
                assert_eq!(
                    hash,
                    whole(lang, commented, include_literals),
                    "{lang}: a comment moved the hash"
                );
            }
        }
    }
}
