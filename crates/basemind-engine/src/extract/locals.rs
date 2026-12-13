//! Intra-file scope resolution via tree-sitter `locals` queries.
//!
//! This is Phase 1 of the code-intelligence tier: make name-based navigation scope-aware
//! *within a single file*. tree-sitter grammars ship a `locals.scm` query using the standard
//! capture convention — `@local.scope` marks a lexical scope, `@local.definition[.*]` marks a
//! binding, `@local.reference` marks a use. This module compiles that query (from a vendored
//! override or straight from TSLP) and resolves each reference to the nearest enclosing
//! definition of the same name.
//!
//! Beyond the standard captures a query may use `@local.definition.*.outer` (bind in the scope
//! around the node's own: a function's name), `@local.scope.start` with `@local.scope.end` (one
//! scope from the first node to the second) and `@local.ignore` (not a lexical reference).
//!
//! The output ([`LocalBindings`]) answers "does the identifier at this byte offset bind to a
//! definition in *this* file, and where?" — which lets `find_references` / `find_callers`
//! stop conflating a locally-bound `bar` with same-named symbols in other files.
//!
//! ## Layering
//!
//! The scope-resolution algorithm (`resolve_bindings`) is deliberately separated from the
//! tree-sitter query walk (`build_bindings`) so it can be unit-tested with synthetic
//! scope/definition/reference data — no grammar download required. Only the thin walk wrapper
//! needs a real grammar.

use std::sync::{Arc, LazyLock};

use ahash::{AHashMap, AHashSet};
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Query, QueryCursor, Tree};

use crate::lang::{self, LangError, LangId};
use crate::once_map::OnceMap;

/// Vendored `locals.scm` for the languages TSLP ships no usable upstream locals for: python,
/// typescript, tsx and go (empirically `None` from `get_locals_query` in the 1.12.3 bundle; only
/// `javascript` shipped one) and rust, c, cpp, kotlin, dart and elixir (none in 1.29.0). C++ is the
/// C query followed by its own additions, as its grammar extends C's. Each follows the standard
/// tree-sitter locals capture convention so [`build_bindings`] treats them identically to upstream
/// queries. Returns a `&'static str` built at compile time: no runtime allocation. Any language not listed here
/// falls through to the raw TSLP `get_locals_query`.
fn vendored_locals(lang: LangId) -> Option<&'static str> {
    match lang {
        "python" => Some(include_str!("../queries/python-locals.scm")),
        "typescript" => Some(include_str!("../queries/typescript-locals.scm")),
        "tsx" => Some(include_str!("../queries/tsx-locals.scm")),
        "go" => Some(include_str!("../queries/go-locals.scm")),
        "rust" => Some(include_str!("../queries/rust-locals.scm")),
        "c" => Some(include_str!("../queries/c-locals.scm")),
        "cpp" => Some(concat!(
            include_str!("../queries/c-locals.scm"),
            "\n",
            include_str!("../queries/cpp-locals.scm")
        )),
        "kotlin" => Some(include_str!("../queries/kotlin-locals.scm")),
        "dart" => Some(include_str!("../queries/dart-locals.scm")),
        "elixir" => Some(include_str!("../queries/elixir-locals.scm")),
        _ => None,
    }
}

type CachedQuery = Option<Arc<Query>>;
static LOCALS_QUERIES: LazyLock<OnceMap<LangId, lang::QueryOutcome>> = LazyLock::new(OnceMap::default);

/// Compile + cache the `locals` query for a language.
///
/// Prefers a vendored override (see `vendored_locals`), else the raw TSLP `locals.scm` via
/// `get_locals_query`. Compiled with basemind's own tree-sitter runtime — deliberately *not*
/// TSLP's compiled `get_query(_, Locals)`, which binds the query to TSLP's bundled runtime
/// version and would break under a runtime-version skew (the crate documents this caveat).
///
/// Returns `Ok(None)` when the language ships no locals query at all (the resolver then yields
/// empty bindings and callers fall back to today's name-based behavior). The negative result is
/// cached to skip the lookup on every subsequent file of that language.
pub fn locals_query(lang: LangId) -> Result<CachedQuery, LangError> {
    LOCALS_QUERIES.get_or_try_init(lang, || {
        let source = vendored_locals(lang).or_else(|| tree_sitter_language_pack::get_locals_query(lang));
        lang::compile_outcome(lang, "locals", source.map(str::to_string))
    })?
}

/// The definition span (and the reference's own end byte) a resolved reference binds to.
///
/// Kept `Copy` and value-sized so the binding map stays a flat `AHashMap<u32, ResolvedSpan>` with
/// no per-reference heap allocation. All three ends come straight from the tree-sitter capture
/// nodes — no extra tree walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedSpan {
    /// End byte of the reference identifier (its start is the map key).
    use_end: u32,
    /// Start byte of the bound definition identifier.
    def_start: u32,
    /// End byte of the bound definition identifier.
    def_end: u32,
}

/// Intra-file scope-resolution result.
///
/// Maps a reference identifier's start byte to the nearest enclosing local definition of the same
/// name, carrying both identifiers' end bytes so callers can recover real spans (name extraction,
/// span-containment). References that bind to no in-file definition (module-imported or otherwise
/// free names) are simply absent — callers treat those as cross-file candidates.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LocalBindings {
    ref_to_def: AHashMap<u32, ResolvedSpan>,
}

impl LocalBindings {
    /// Start byte of the in-file definition the reference at `ref_start_byte` binds to, if any.
    pub fn resolved_def(&self, ref_start_byte: u32) -> Option<u32> {
        self.ref_to_def.get(&ref_start_byte).map(|span| span.def_start)
    }

    /// True when the reference at `ref_start_byte` binds to a definition in this file.
    pub fn is_local(&self, ref_start_byte: u32) -> bool {
        self.ref_to_def.contains_key(&ref_start_byte)
    }

    /// Iterate the resolved `(use_start_byte, def_start_byte)` edges. Order is unspecified.
    pub fn edges(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.ref_to_def
            .iter()
            .map(|(&use_start, span)| (use_start, span.def_start))
    }

    /// Iterate the resolved edges with full spans: `(use_start, use_end, def_start, def_end)`.
    /// The end bytes come from the tree-sitter capture nodes, so both spans are real identifier
    /// extents — unlike the interim zero-width ends the locals path used to emit. Order is
    /// unspecified.
    pub fn edges_spanned(&self) -> impl Iterator<Item = (u32, u32, u32, u32)> + '_ {
        self.ref_to_def
            .iter()
            .map(|(&use_start, span)| (use_start, span.use_end, span.def_start, span.def_end))
    }

    pub fn is_empty(&self) -> bool {
        self.ref_to_def.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ref_to_def.len()
    }
}

/// Resolve intra-file local bindings for a parsed tree using the language's `locals` query.
///
/// Returns empty bindings when the language ships no locals query (the common
/// data-only-format case, and any grammar without a `locals.scm`).
pub fn resolve_locals(lang: LangId, tree: &Tree, source: &[u8]) -> Result<LocalBindings, LangError> {
    let Some(query) = locals_query(lang)? else {
        return Ok(LocalBindings::default());
    };
    Ok(build_bindings(&query, tree.root_node(), source))
}

/// What a capture of a `locals` query contributes, by its name.
enum Capture {
    /// `@local.scope`: the captured node is a lexical scope.
    Scope,
    /// `@local.scope.start` / `@local.scope.end`: one scope that runs from the start of the first
    /// to the end of the second, for grammars whose function signature and body are siblings.
    ScopeStart,
    ScopeEnd,
    /// `@local.definition[.*]`, bound this many scopes out from the innermost scope holding the
    /// node: one per trailing `.outer` in the capture name (`@local.definition.function.outer`).
    Definition {
        hoist: usize,
    },
    /// `@local.reference[.*]`.
    Reference,
    /// `@local.ignore`: an identifier that is no lexical reference (a member after a `.`), dropped
    /// from the references even where another pattern captures it.
    Ignore,
    Other,
}

fn classify(name: &str) -> Capture {
    match name {
        "local.scope" => Capture::Scope,
        "local.scope.start" => Capture::ScopeStart,
        "local.scope.end" => Capture::ScopeEnd,
        "local.ignore" => Capture::Ignore,
        _ if name.starts_with("local.definition") => Capture::Definition {
            hoist: name.rsplit('.').take_while(|part| *part == HOIST_SEGMENT).count(),
        },
        _ if name.starts_with("local.reference") => Capture::Reference,
        _ => Capture::Other,
    }
}

/// The last segment of a definition capture that binds one scope further out. A function's name
/// lies inside the function's own scope range, so without it the name would be visible only to the
/// function itself: `@local.definition.function.outer` binds it in the scope the function is
/// declared in, and `.outer.outer` skips one more (a function wrapped in a template).
const HOIST_SEGMENT: &str = "outer";

/// Walk the compiled locals query over `root`, collect scopes/definitions/references, and hand
/// them to the pure [`resolve_bindings`] core. Kept thin so the resolution logic stays
/// grammar-independent and unit-testable.
fn build_bindings(query: &Query, root: Node, source: &[u8]) -> LocalBindings {
    let names = query.capture_names();
    debug_assert!(source.len() <= u32::MAX as usize, "source exceeds u32 byte range");
    let src_len = source.len() as u32;

    let mut scopes: Vec<(u32, u32)> = vec![(0, src_len)];
    let mut defs: Vec<(&[u8], u32, u32)> = Vec::new();
    let mut hoisted: AHashMap<usize, usize> = AHashMap::new();
    let mut refs: Vec<(&[u8], u32, u32)> = Vec::new();
    let mut ignored: AHashSet<u32> = AHashSet::new();

    let mut cursor = QueryCursor::new();
    let mut iter = cursor.matches(query, root, source);
    while let Some(m) = iter.next() {
        let mut span: (Option<u32>, Option<u32>) = (None, None);
        for cap in m.captures() {
            let node = cap.node;
            let start = node.start_byte() as u32;
            let end = node.end_byte() as u32;
            let name = &source[node.start_byte()..node.end_byte()];
            match classify(names[cap.index as usize]) {
                Capture::Scope => scopes.push((start, end)),
                Capture::ScopeStart => span.0 = Some(start),
                Capture::ScopeEnd => span.1 = Some(end),
                Capture::Definition { hoist } => {
                    if hoist > 0 {
                        hoisted.insert(defs.len(), hoist);
                    }
                    defs.push((name, start, end));
                }
                Capture::Reference => refs.push((name, start, end)),
                Capture::Ignore => {
                    ignored.insert(start);
                }
                Capture::Other => {}
            }
        }
        if let (Some(start), Some(end)) = span
            && start < end
        {
            scopes.push((start, end));
        }
    }
    refs.retain(|&(_, start, _)| !ignored.contains(&start));

    LocalBindings {
        ref_to_def: resolve_bindings_hoisting(&scopes, &defs, &hoisted, &refs),
    }
}

/// Pure scope-resolution core: bind each reference to the nearest enclosing definition of the
/// same name. Grammar-independent — operates only on byte ranges and identifier bytes.
///
/// `scopes[0]` is assumed to be the whole-file root scope. Each definition is owned by the
/// innermost scope that contains it; a reference resolves by walking its own containing-scope
/// chain innermost-first and taking the first scope that owns a same-named definition. Binding
/// to the root scope (a module-level definition) still counts — the signal is "defined in this
/// file", which is what cross-file filtering needs.
///
/// Two deliberate simplifications, correct for the "is this name local to the file?" goal but
/// NOT for precise scope-exact goto-definition:
/// - **Source order is not enforced** — a reference may bind to a *later* definition in the same
///   scope (harmless for hoisted names; imprecise for `let`/`const` temporal-dead-zone cases).
/// - **`local.scope-inherits` predicates are ignored** — every scope inherits from all ancestors,
///   so an isolated scope (e.g. a grammar marking `(#set! local.scope-inherits false)`) may
///   over-resolve to an outer binding. Both are acceptable because over-resolving still yields an
///   in-file binding; JS/TS precise resolution goes through the oxc engine, not this path.
#[cfg(test)]
fn resolve_bindings(
    scopes: &[(u32, u32)],
    defs: &[(&[u8], u32, u32)],
    refs: &[(&[u8], u32, u32)],
) -> AHashMap<u32, ResolvedSpan> {
    resolve_bindings_hoisting(scopes, defs, &AHashMap::new(), refs)
}

/// [`resolve_bindings`] where the definition at index `i` of `defs` is owned by the scope `n`
/// scopes out from its innermost one when `hoisted` maps `i` to `n` (see [`HOIST_SEGMENT`]); the
/// root scope owns a hoisted definition that runs out of enclosing scopes.
fn resolve_bindings_hoisting(
    scopes: &[(u32, u32)],
    defs: &[(&[u8], u32, u32)],
    hoisted: &AHashMap<usize, usize>,
    refs: &[(&[u8], u32, u32)],
) -> AHashMap<u32, ResolvedSpan> {
    let mut defs_by_scope: AHashMap<usize, Vec<usize>> = AHashMap::new();
    for (di, &(_, ds, de)) in defs.iter().enumerate() {
        let mut owner = innermost_scope(scopes, ds, de);
        for _ in 0..hoisted.get(&di).copied().unwrap_or(0) {
            owner = enclosing_scope(scopes, owner);
        }
        defs_by_scope.entry(owner).or_default().push(di);
    }

    let mut scope_order: Vec<usize> = (0..scopes.len()).collect();
    scope_order.sort_by_key(|&i| scopes[i].1.saturating_sub(scopes[i].0));

    let mut ref_to_def: AHashMap<u32, ResolvedSpan> = AHashMap::new();
    for &(rname, rs, re) in refs {
        for &sc in &scope_order {
            let (s, e) = scopes[sc];
            if s <= rs
                && re <= e
                && let Some(dis) = defs_by_scope.get(&sc)
                && let Some(&di) = dis.iter().find(|&&di| defs[di].0 == rname)
            {
                let (_, def_start, def_end) = defs[di];
                ref_to_def.insert(
                    rs,
                    ResolvedSpan {
                        use_end: re,
                        def_start,
                        def_end,
                    },
                );
                break;
            }
        }
    }
    ref_to_def
}

/// Index of the innermost scope that strictly contains scope `inner` (larger area, covering its
/// range), or the root scope (index 0) when there is none.
fn enclosing_scope(scopes: &[(u32, u32)], inner: usize) -> usize {
    let (start, end) = scopes[inner];
    scopes
        .iter()
        .enumerate()
        .filter(|&(i, &(s, e))| i != inner && s <= start && end <= e && e - s > end - start)
        .min_by_key(|&(_, &(s, e))| e - s)
        .map_or(0, |(i, _)| i)
}

/// Index of the innermost scope (smallest area) that contains the byte range `[start, end]`.
/// Falls back to the root scope (index 0), which contains everything.
fn innermost_scope(scopes: &[(u32, u32)], start: u32, end: u32) -> usize {
    debug_assert!(!scopes.is_empty(), "scopes must contain at least the root scope");
    let mut best = 0usize;
    let mut best_area = scopes[0].1 - scopes[0].0;
    for (i, &(s, e)) in scopes.iter().enumerate() {
        if s <= start && end <= e {
            let area = e - s;
            if area < best_area {
                best = i;
                best_area = area;
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    type NamedSpan = (&'static [u8], u32, u32);
    type Fixture = (Vec<(u32, u32)>, Vec<NamedSpan>, Vec<NamedSpan>);
    fn fixture() -> Fixture {
        let scopes = vec![(0u32, 200u32), (10, 100), (50, 90)];
        let defs: Vec<(&[u8], u32, u32)> = vec![
            (b"a".as_slice(), 20, 21),
            (b"x".as_slice(), 30, 31),
            (b"inner".as_slice(), 45, 50),
            (b"b".as_slice(), 60, 61),
        ];
        let refs: Vec<(&[u8], u32, u32)> = vec![
            (b"x".as_slice(), 70, 71),
            (b"b".as_slice(), 74, 75),
            (b"inner".as_slice(), 95, 100),
            (b"a".as_slice(), 96, 97),
        ];
        (scopes, defs, refs)
    }

    #[test]
    fn reference_binds_to_nearest_enclosing_definition() {
        let (scopes, defs, refs) = fixture();
        let map = resolve_bindings(&scopes, &defs, &refs);
        let x = map.get(&70).expect("x should bind");
        assert_eq!(
            (x.def_start, x.def_end),
            (30, 31),
            "x should bind to outer let x@30..31"
        );
        assert_eq!(x.use_end, 71, "x ref end must be the identifier end, not the start");
        assert_eq!(
            map.get(&74).map(|s| s.def_start),
            Some(60),
            "b should bind to inner param b@60"
        );
        let inner = map.get(&95).expect("inner should bind");
        assert_eq!(
            (inner.def_start, inner.def_end),
            (45, 50),
            "inner should bind to function inner@45..50"
        );
        assert_eq!(inner.use_end, 100, "inner ref end must be the identifier end");
        assert_eq!(
            map.get(&96).map(|s| s.def_start),
            Some(20),
            "a should bind to outer param a@20"
        );
    }

    #[test]
    fn shadowing_prefers_inner_scope() {
        let scopes = vec![(0u32, 200u32), (10, 100), (50, 90)];
        let defs: Vec<(&[u8], u32, u32)> = vec![(b"v".as_slice(), 30, 31), (b"v".as_slice(), 55, 56)];
        let refs: Vec<(&[u8], u32, u32)> = vec![(b"v".as_slice(), 70, 71)];
        let map = resolve_bindings(&scopes, &defs, &refs);
        assert_eq!(
            map.get(&70).map(|s| s.def_start),
            Some(55),
            "inner v@55 must shadow outer v@30"
        );
    }

    #[test]
    fn unbound_reference_is_absent() {
        let (scopes, defs, _) = fixture();
        let refs: Vec<(&[u8], u32, u32)> = vec![(b"fetch".as_slice(), 70, 75)];
        let map = resolve_bindings(&scopes, &defs, &refs);
        assert!(map.get(&70).is_none(), "free name `fetch` must stay unresolved");
        assert!(!LocalBindings { ref_to_def: map }.is_local(70));
    }

    #[test]
    fn module_level_binding_resolves_to_root() {
        let scopes = vec![(0u32, 200u32), (10, 100)];
        let defs: Vec<(&[u8], u32, u32)> = vec![(b"helper".as_slice(), 5, 11)];
        let refs: Vec<(&[u8], u32, u32)> = vec![(b"helper".as_slice(), 50, 56)];
        let map = resolve_bindings(&scopes, &defs, &refs);
        assert_eq!(
            map.get(&50).map(|s| s.def_start),
            Some(5),
            "root-level helper must still bind"
        );
    }

    #[test]
    fn a_hoisted_definition_binds_in_the_scope_around_its_own() {
        // function scope 10..100 inside the root; its name sits at 12..16, inside it.
        let scopes = vec![(0u32, 200u32), (10, 100)];
        let defs: Vec<(&[u8], u32, u32)> = vec![(b"name".as_slice(), 12, 16)];
        let refs: Vec<(&[u8], u32, u32)> = vec![(b"name".as_slice(), 150, 154), (b"name".as_slice(), 50, 54)];
        let own = resolve_bindings(&scopes, &defs, &refs);
        assert!(
            !own.contains_key(&150),
            "unhoisted, the name is visible inside its function only"
        );
        let hoisted = AHashMap::from([(0usize, 1usize)]);
        let map = resolve_bindings_hoisting(&scopes, &defs, &hoisted, &refs);
        assert_eq!(map.get(&150).map(|s| s.def_start), Some(12), "a use outside binds");
        assert_eq!(map.get(&50).map(|s| s.def_start), Some(12), "a use inside still binds");
    }

    #[test]
    fn hoisting_twice_skips_a_second_scope_and_stops_at_the_root() {
        // root 0..300, template 10..200, function 20..100 with its name at 22..26.
        let scopes = vec![(0u32, 300u32), (10, 200), (20, 100)];
        let defs: Vec<(&[u8], u32, u32)> = vec![(b"f".as_slice(), 22, 23)];
        let refs: Vec<(&[u8], u32, u32)> = vec![(b"f".as_slice(), 250, 251), (b"f".as_slice(), 150, 151)];
        let once = resolve_bindings_hoisting(&scopes, &defs, &AHashMap::from([(0usize, 1usize)]), &refs);
        assert!(!once.contains_key(&250), "one hop lands in the template scope");
        assert!(once.contains_key(&150));
        let twice = resolve_bindings_hoisting(&scopes, &defs, &AHashMap::from([(0usize, 2usize)]), &refs);
        assert!(twice.contains_key(&250), "two hops reach the file");
        let far = resolve_bindings_hoisting(&scopes, &defs, &AHashMap::from([(0usize, 9usize)]), &refs);
        assert!(far.contains_key(&250), "hoisting past the root stays at the root");
    }

    #[test]
    fn capture_names_classify_by_their_trailing_outer_segments() {
        assert!(matches!(
            classify("local.definition.function"),
            Capture::Definition { hoist: 0 }
        ));
        assert!(matches!(
            classify("local.definition.function.outer"),
            Capture::Definition { hoist: 1 }
        ));
        assert!(matches!(
            classify("local.definition.type.outer.outer"),
            Capture::Definition { hoist: 2 }
        ));
        assert!(matches!(classify("local.scope"), Capture::Scope));
        assert!(matches!(classify("local.scope.start"), Capture::ScopeStart));
        assert!(matches!(classify("local.scope.end"), Capture::ScopeEnd));
        assert!(matches!(classify("local.reference.kind"), Capture::Reference));
        assert!(matches!(classify("local.ignore"), Capture::Ignore));
        assert!(matches!(classify("_helper"), Capture::Other));
    }

    /// Parse `bytes` with `lang`'s grammar. `None` only when the grammar or its locals query is
    /// unavailable, reported through [`crate::testing::unavailable`]; a failed or timed-out parse
    /// fails the test.
    fn try_parse(lang: LangId, bytes: &[u8]) -> Option<Tree> {
        use crate::lang::{self, ParseOutcome};
        let _ = lang::ensure_grammars();
        if !matches!(locals_query(lang), Ok(Some(_))) {
            crate::testing::unavailable(
                "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
                &format!("the {lang} grammar or its locals query is unavailable"),
            );
            return None;
        }
        match lang::with_parser(lang, |p| lang::parse_with_default_timeout(p, bytes)) {
            Ok(ParseOutcome::Ok(tree)) => Some(tree),
            Ok(outcome) => panic!("{lang}: the parse must succeed, got {outcome:?}"),
            Err(err) => panic!("{lang}: the parser could not be set up: {err}"),
        }
    }

    /// The full spanned edge `(use_start, use_end, def_start, def_end)` for the reference that
    /// starts at `use_start`, if it resolved. Used to assert the enriched end offsets.
    fn spanned_for(bindings: &LocalBindings, use_start: u32) -> Option<(u32, u32, u32, u32)> {
        bindings.edges_spanned().find(|&(us, ..)| us == use_start)
    }

    #[test]
    fn resolve_locals_binds_python_local() {
        let lang = "python";
        let src = "def outer(a):\n    x = 1\n    return x + a\n";
        let bytes = src.as_bytes();
        let Some(tree) = try_parse(lang, bytes) else {
            return;
        };
        let bindings = resolve_locals(lang, &tree, bytes).expect("resolve_locals must not error");
        let x_def = src.find("x = 1").expect("x def present");
        let a_def = src.find("(a)").expect("a param present") + "(".len();
        let x_use = src.rfind("x + a").expect("x use present");
        let a_use = src.rfind("x + a").expect("a use present") + "x + ".len();
        assert_eq!(
            bindings.resolved_def(x_use as u32),
            Some(x_def as u32),
            "python: `x` use must bind to local `x = 1`"
        );
        assert_eq!(
            bindings.resolved_def(a_use as u32),
            Some(a_def as u32),
            "python: `a` use must bind to param `a`"
        );
        let (us, ue, ds, de) = spanned_for(&bindings, x_use as u32).expect("python: x edge spanned");
        assert_eq!(
            ue - us,
            "x".len() as u32,
            "python: x ref end must be the identifier end"
        );
        assert_eq!(
            de - ds,
            "x".len() as u32,
            "python: x def end must be the identifier end"
        );
    }

    #[test]
    fn resolve_locals_binds_go_local() {
        let lang = "go";
        let src = "package main\n\nfunc outer(a int) int {\n\tx := 1\n\treturn x + a\n}\n";
        let bytes = src.as_bytes();
        let Some(tree) = try_parse(lang, bytes) else {
            return;
        };
        let bindings = resolve_locals(lang, &tree, bytes).expect("resolve_locals must not error");
        let x_def = src.find("x :=").expect("x def present");
        let a_def = src.find("a int").expect("a param present");
        let x_use = src.rfind("x + a").expect("x use present");
        let a_use = src.rfind("x + a").expect("a use present") + "x + ".len();
        assert_eq!(
            bindings.resolved_def(x_use as u32),
            Some(x_def as u32),
            "go: `x` use must bind to local `x := 1`"
        );
        assert_eq!(
            bindings.resolved_def(a_use as u32),
            Some(a_def as u32),
            "go: `a` use must bind to param `a`"
        );
        let (us, ue, ds, de) = spanned_for(&bindings, x_use as u32).expect("go: x edge spanned");
        assert_eq!(ue - us, "x".len() as u32, "go: x ref end must be the identifier end");
        assert_eq!(de - ds, "x".len() as u32, "go: x def end must be the identifier end");
    }

    #[test]
    fn resolve_locals_binds_typescript_local() {
        let lang = "typescript";
        let src = "function outer(a: number): number {\n  const x = 1;\n  return x + a;\n}\n";
        let bytes = src.as_bytes();
        let Some(tree) = try_parse(lang, bytes) else {
            return;
        };
        let bindings = resolve_locals(lang, &tree, bytes).expect("resolve_locals must not error");
        let x_def = src.find("x = 1").expect("x def present");
        let a_def = src.find("a: number").expect("a param present");
        let x_use = src.rfind("x + a").expect("x use present");
        let a_use = src.rfind("x + a").expect("a use present") + "x + ".len();
        assert_eq!(
            bindings.resolved_def(x_use as u32),
            Some(x_def as u32),
            "typescript: `x` use must bind to local `const x`"
        );
        assert_eq!(
            bindings.resolved_def(a_use as u32),
            Some(a_def as u32),
            "typescript: `a` use must bind to param `a`"
        );
        let (us, ue, ds, de) = spanned_for(&bindings, x_use as u32).expect("typescript: x edge spanned");
        assert_eq!(
            ue - us,
            "x".len() as u32,
            "typescript: x ref end must be the identifier end"
        );
        assert_eq!(
            de - ds,
            "x".len() as u32,
            "typescript: x def end must be the identifier end"
        );
    }

    #[test]
    fn resolve_locals_binds_tsx_local() {
        let lang = "tsx";
        let src = "function outer(a: number): number {\n  const x = 1;\n  return x + a;\n}\n";
        let bytes = src.as_bytes();
        let Some(tree) = try_parse(lang, bytes) else {
            return;
        };
        let bindings = resolve_locals(lang, &tree, bytes).expect("resolve_locals must not error");
        let x_def = src.find("x = 1").expect("x def present");
        let a_def = src.find("a: number").expect("a param present");
        let x_use = src.rfind("x + a").expect("x use present");
        let a_use = src.rfind("x + a").expect("a use present") + "x + ".len();
        assert_eq!(
            bindings.resolved_def(x_use as u32),
            Some(x_def as u32),
            "tsx: `x` use must bind to local `const x`"
        );
        assert_eq!(
            bindings.resolved_def(a_use as u32),
            Some(a_def as u32),
            "tsx: `a` use must bind to param `a`"
        );
        let (us, ue, ds, de) = spanned_for(&bindings, x_use as u32).expect("tsx: x edge spanned");
        assert_eq!(ue - us, "x".len() as u32, "tsx: x ref end must be the identifier end");
        assert_eq!(de - ds, "x".len() as u32, "tsx: x def end must be the identifier end");
    }

    #[test]
    fn resolve_locals_binds_real_javascript() {
        let lang = "javascript";
        let src = "function outer(a) {\n  let x = 1;\n  return function () { return x + a; };\n}\n";
        let bytes = src.as_bytes();
        let Some(tree) = try_parse(lang, bytes) else {
            return;
        };
        let bindings = resolve_locals(lang, &tree, bytes).expect("resolve_locals must not error");

        let x_def = src.find("let x").unwrap() + "let ".len();
        let a_def = src.find("(a)").unwrap() + "(".len();
        let x_use = src.rfind("x + a").unwrap();
        let a_use = src.rfind("x + a").unwrap() + "x + ".len();
        assert_eq!(
            bindings.resolved_def(x_use as u32),
            Some(x_def as u32),
            "inner `x` use must bind to outer `let x`"
        );
        assert_eq!(
            bindings.resolved_def(a_use as u32),
            Some(a_def as u32),
            "inner `a` use must bind to param `a`"
        );
        let (us, ue, ds, de) = spanned_for(&bindings, x_use as u32).expect("javascript: x edge spanned");
        assert_eq!(
            ue - us,
            "x".len() as u32,
            "javascript: x ref end must be the identifier end"
        );
        assert_eq!(
            de - ds,
            "x".len() as u32,
            "javascript: x def end must be the identifier end"
        );
    }
}
