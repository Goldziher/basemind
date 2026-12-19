//! Per-file resolution dispatch: turn a file's source into [`FileResolvedRefs`] using the best
//! available engine for its language.
//!
//! - **JS/TS/JSX/TSX** (feature `code-intel-js`) → oxc: full scope + import/export resolution
//!   with precise use/def spans. Needs no tree-sitter grammar.
//! - **PHP** (feature `code-intel-php`) → mago's names tier: fully-qualified names joined across
//!   files through composer's PSR-4 roots.
//! - **Lua** (feature `code-intel-lua`, `[code_intel] lua_resolver`) → the EmmyLua analyzer: in-file
//!   bindings of locals, upvalues, parameters and globals.
//! - **Solidity** (feature `code-intel-solidity`) → Slang's binding graph, parsed under the version
//!   the file's `pragma solidity` names.
//! - **everything else** → tree-sitter `locals`: intra-file scope binding across ~80+ grammars.
//!
//! This is the compute half of the scanner's second pass; the pass itself (caching + index
//! staging) lives in `src/scanner.rs`.

use std::path::Path;

use crate::config::ProtoResolver;
#[cfg(any(
    feature = "code-intel-js",
    feature = "code-intel-stack",
    feature = "code-intel-lua",
    feature = "code-intel-solidity"
))]
use crate::intel::model::DegradedReason;
use crate::intel::model::{FileResolvedRefs, ResolveEngine, ResolvedEdge};
use crate::lang::LangId;

/// TSLP pack names oxc handles. JSX lives under the `javascript` grammar; `.jsx`/`.tsx`/`.mjs`
/// source-type nuances are resolved from the path by `source_type_for_path`.
#[cfg(feature = "code-intel-js")]
fn is_js_ts(lang: LangId) -> bool {
    matches!(lang, "javascript" | "typescript" | "tsx")
}

/// Whether [`resolve_file`] has an engine for `language` (a TSLP pack name): oxc, a stack-graphs
/// ruleset, or a tree-sitter `locals` query. A file of a supported language can still yield no
/// facts, in which case the scan writes no blob for it, so "no blob" does not mean "unsupported".
pub fn supports(language: &str) -> bool {
    let Some(lang) = crate::lang::intern(language) else {
        return false;
    };
    #[cfg(feature = "code-intel-js")]
    if is_js_ts(lang) {
        return true;
    }
    #[cfg(feature = "code-intel-php")]
    if lang == "php" {
        return true;
    }
    #[cfg(feature = "code-intel-solidity")]
    if lang == "solidity" && crate::intel::slang::selected() {
        return true;
    }
    #[cfg(feature = "code-intel-stack")]
    if crate::intel::stackgraph::has_tsg_ruleset(lang) {
        return true;
    }
    matches!(crate::extract::locals::locals_query(lang), Ok(Some(_)))
}

/// Compute a file's resolution facts. Never fails — a parse error or unsupported language yields
/// empty facts (the caller simply writes no resolved edges for that file).
///
/// `precise` is the `[code_intel] precise_resolution` master switch: when `false`, the precise
/// engines (oxc for JS/TS, stack-graphs for Python, Java, Bash and C#, EmmyLua for Lua, Slang for Solidity) are skipped and
/// every language falls back to tree-sitter `locals` scope binding. Under `[code_intel] python_resolver = "ruff"` a
/// Python file that parses resolves through ruff's semantic model instead of its stack graph.
pub fn resolve_file(lang: LangId, path: &Path, source: &[u8], precise: bool) -> FileResolvedRefs {
    resolve_file_with(lang, path, source, precise, proto_resolver())
}

/// [`resolve_file`] with the Protocol Buffers engine given instead of read from the process setting.
pub(crate) fn resolve_file_with(
    lang: LangId,
    path: &Path,
    source: &[u8],
    precise: bool,
    proto: ProtoResolver,
) -> FileResolvedRefs {
    let mut refs = resolve_with_engine(lang, path, source, precise, proto);
    match import_binding_policy(lang) {
        ImportBindings::Keep => {}
        ImportBindings::Join => refs.import_bound = take_import_bound_edges(&mut refs),
    }
    refs
}

/// What becomes of the edges from a use to one of the file's own import bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportBindings {
    /// They stay in `intra`: the binding stitch redirects them to the imported definition
    /// (JavaScript, TypeScript, Python, Java, PHP, Ruby, Starlark).
    Keep,
    /// They move to `import_bound`, where the import join ([`crate::intel::module_import_join`])
    /// redirects each to the imported definition. An import the join cannot resolve leaves its uses
    /// unbound, which grade by name.
    Join,
}

/// The policy of `language`.
fn import_binding_policy(language: &str) -> ImportBindings {
    match language {
        "rust" | "kotlin" | "csharp" | "scala" | "swift" => ImportBindings::Join,
        _ => ImportBindings::Keep,
    }
}

/// Remove the edges that bind a use to one of the file's own import bindings from `intra` and return
/// them.
fn take_import_bound_edges(refs: &mut FileResolvedRefs) -> Vec<ResolvedEdge> {
    if refs.imports.is_empty() {
        return Vec::new();
    }
    let import_starts: ahash::AHashSet<u32> = refs.imports.iter().map(|import| import.local_start).collect();
    let (bound, free): (Vec<ResolvedEdge>, Vec<ResolvedEdge>) = std::mem::take(&mut refs.intra)
        .into_iter()
        .partition(|edge| import_starts.contains(&edge.def_start));
    refs.intra = free;
    bound
}

fn resolve_with_engine(
    lang: LangId,
    path: &Path,
    source: &[u8],
    precise: bool,
    proto: ProtoResolver,
) -> FileResolvedRefs {
    #[cfg(not(feature = "code-intel-proto"))]
    let _ = proto;
    #[cfg(not(any(feature = "code-intel-js", feature = "code-intel-stack", feature = "code-intel-lua")))]
    let _ = (path, precise);
    #[cfg(all(
        feature = "code-intel-lua",
        not(any(feature = "code-intel-js", feature = "code-intel-stack"))
    ))]
    let _ = path;
    #[cfg(feature = "code-intel-js")]
    if precise && is_js_ts(lang) {
        match resolve_js(lang, path, source) {
            Ok(refs) => return refs,
            Err(reason) => return degraded(resolve_via_locals(lang, source), reason),
        }
    }
    #[cfg(feature = "code-intel-python")]
    if precise
        && lang == "python"
        && crate::intel::python_resolver::active() == crate::config::PythonResolver::Ruff
        && let Some(refs) = crate::intel::python_facts::resolve(lang, source)
    {
        return refs;
    }
    #[cfg(all(feature = "code-intel-stack", not(feature = "code-intel-js")))]
    let _ = path;
    #[cfg(feature = "code-intel-starlark")]
    if precise && lang == "starlark" && crate::intel::starlark_facts::engine_selected() {
        match crate::intel::starlark_facts::resolve(source) {
            Ok(refs) => return refs,
            Err(reason) => return degraded_stackgraph(lang, source, reason),
        }
    }
    #[cfg(feature = "code-intel-proto")]
    if precise && lang == "proto" && proto == ProtoResolver::Protox {
        return match crate::intel::proto_facts::resolve(source) {
            Ok(refs) => refs,
            Err(reason) => degraded(resolve_proto_fallback(source), reason),
        };
    }
    #[cfg(feature = "code-intel-php")]
    if precise && lang == "php" && crate::intel::php_mago::enabled() {
        return match crate::intel::php_mago::resolve(source) {
            Ok(refs) => refs,
            Err(reason) => degraded(resolve_via_locals(lang, source), reason),
        };
    }
    #[cfg(feature = "code-intel-ruby")]
    if precise && lang == "ruby" && crate::intel::ruby_prism::enabled() {
        return match crate::intel::ruby_prism::resolve(source) {
            Ok(refs) => refs,
            Err(reason) => degraded(resolve_via_locals(lang, source), reason),
        };
    }
    #[cfg(feature = "code-intel-ty")]
    if precise && lang == "python" {
        let mode = crate::intel::python_resolver::active();
        if mode != crate::config::PythonResolver::Stackgraph {
            return crate::intel::python_hybrid::resolve(mode, source);
        }
    }
    #[cfg(feature = "code-intel-stack")]
    if precise && crate::intel::stackgraph::has_tsg_ruleset(lang) {
        match crate::intel::stackgraph::resolve_stackgraph_diagnosed(lang, source) {
            Ok(refs) => return refs,
            Err(failure) => return degraded_with(resolve_via_locals(lang, source), failure.give_up()),
        }
    }
    #[cfg(feature = "code-intel-lua")]
    if precise && lang == "lua" && crate::intel::resolve_lua::enabled() {
        match crate::intel::resolve_lua::resolve(lang, source) {
            Ok(refs) => return refs,
            Err(reason) => return degraded(resolve_via_locals(lang, source), reason),
        }
    }
    #[cfg(feature = "code-intel-solidity")]
    if precise && lang == "solidity" && crate::intel::slang::selected() {
        match crate::intel::slang::resolve_solidity(lang, source) {
            Ok(refs) => return refs,
            Err(reason) => return degraded(resolve_via_locals(lang, source), reason),
        }
    }
    let facts = resolve_via_locals(lang, source);
    #[cfg(feature = "code-intel-stack")]
    let facts = with_import_facts(facts, source);
    #[cfg(feature = "code-intel-graphql")]
    let facts = tag_graphql(facts, source, precise);
    facts
}

/// Add the imports, exports and import uses of a Scala or Swift file, languages with no stack-graph
/// rules whose `locals` facts carry none, so the import join has the names to bind.
#[cfg(feature = "code-intel-stack")]
fn with_import_facts(mut facts: FileResolvedRefs, source: &[u8]) -> FileResolvedRefs {
    match facts.language.as_str() {
        "scala" => {
            crate::intel::stackgraph::populate_imports_exports("scala", source, &mut facts);
            crate::intel::import_use_facts::populate_uses("scala", source, &mut facts);
        }
        "swift" => crate::intel::import_use_facts::populate_swift(source, &mut facts),
        _ => {}
    }
    facts
}

/// Mark a GraphQL file `apollo-compiler` parsed as resolved by it, and one it rejected as degraded:
/// its cross-file edges come from the schema-root join, so the file keeps its tree-sitter facts.
#[cfg(feature = "code-intel-graphql")]
fn tag_graphql(mut facts: FileResolvedRefs, source: &[u8], precise: bool) -> FileResolvedRefs {
    if !precise || facts.language != "graphql" {
        return facts;
    }
    match crate::intel::module_graphql_analysis::parse_outcome(source) {
        Ok(()) => {
            facts.engine = Some(ResolveEngine::Apollo);
            facts
        }
        Err(reason) => degraded(facts, reason),
    }
}

/// The stack-graph facts of a file the preferred engine could not parse, marked degraded with the
/// reason; `locals` facts when the stack graph gives up too.
#[cfg(feature = "code-intel-starlark")]
fn degraded_stackgraph(lang: LangId, source: &[u8], reason: DegradedReason) -> FileResolvedRefs {
    match crate::intel::stackgraph::resolve_stackgraph_detailed(lang, source) {
        Ok(refs) => degraded(refs, reason),
        Err(_) => degraded(resolve_via_locals(lang, source), reason),
    }
}

/// Select the engine that resolves Starlark files, from `[code_intel] starlark_resolver`. Call
/// before the resolve pass fans out.
pub fn configure_starlark_resolver(resolver: crate::config::StarlarkResolver) {
    #[cfg(feature = "code-intel-starlark")]
    crate::intel::starlark_facts::select_engine(resolver);
    #[cfg(not(feature = "code-intel-starlark"))]
    let _ = resolver;
}

/// The stack-graph facts of a `.proto` file `protox-parse` gave up on, else the `locals` facts.
#[cfg(feature = "code-intel-proto")]
fn resolve_proto_fallback(source: &[u8]) -> FileResolvedRefs {
    crate::intel::stackgraph::resolve_stackgraph("proto", source).unwrap_or_else(|| resolve_via_locals("proto", source))
}

/// Select the engine that resolves PHP files for the rest of the process, from `[code_intel]
/// php_resolver`. Call before the resolve pass fans out.
#[cfg(feature = "code-intel-php")]
pub fn configure_php_resolver(resolver: crate::config::PhpResolver) {
    crate::intel::php_mago::configure(resolver);
}

/// Apply the `[code_intel]` choices that pick an engine (`solidity_resolver`, `ruby_resolver`) and
/// the Ruby autoload roots the cross-file join reads. Call before a scan resolves files; the engine
/// choices are part of the resolve cache key.
pub fn configure_engines(config: &crate::config::CodeIntelConfig) {
    #[cfg(feature = "code-intel-solidity")]
    crate::intel::slang::configure(config.solidity_resolver);
    #[cfg(feature = "code-intel-ruby")]
    {
        crate::intel::ruby_prism::configure(config.ruby_resolver);
        crate::intel::resolver::configure_ruby_autoload_paths(&config.ruby_autoload_paths);
    }
    #[cfg(not(any(feature = "code-intel-solidity", feature = "code-intel-ruby")))]
    let _ = config;
}

/// Record that a precise engine gave up on the file and `facts` are the fallback's.
#[cfg(any(
    feature = "code-intel-js",
    feature = "code-intel-stack",
    feature = "code-intel-lua",
    feature = "code-intel-solidity"
))]
pub(crate) fn degraded(mut facts: FileResolvedRefs, reason: DegradedReason) -> FileResolvedRefs {
    facts.degraded_reason = Some(reason);
    facts
}

/// [`degraded`] with the specific cause the engine reported, for the sweep to count.
#[cfg(feature = "code-intel-stack")]
pub(crate) fn degraded_with(facts: FileResolvedRefs, give_up: crate::intel::model::GiveUp) -> FileResolvedRefs {
    let mut facts = degraded(facts, give_up.reason);
    facts.degraded_cause = give_up.cause.map(str::to_owned);
    facts.degraded_detail = give_up.detail;
    facts
}

/// Whether `[code_intel] proto_resolver` selects `protox`; the scan sets it before the resolve pass.
#[cfg(feature = "code-intel-proto")]
static PROTOX_SELECTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Select the Protocol Buffers engine from `[code_intel] proto_resolver`. Call once before the
/// resolve pass fans out; a build without `code-intel-proto` always uses the stack-graph rules.
pub fn configure_proto_resolver(choice: ProtoResolver) {
    #[cfg(feature = "code-intel-proto")]
    PROTOX_SELECTED.store(choice == ProtoResolver::Protox, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "code-intel-proto"))]
    let _ = choice;
}

/// The Protocol Buffers engine [`configure_proto_resolver`] selected.
pub(crate) fn proto_resolver() -> ProtoResolver {
    #[cfg(feature = "code-intel-proto")]
    if !PROTOX_SELECTED.load(std::sync::atomic::Ordering::Relaxed) {
        return ProtoResolver::Stackgraph;
    }
    ProtoResolver::Protox
}

/// The Protocol Buffers ruleset stamp `stack_stamp` becomes under `choice`, so facts from one engine
/// never answer a lookup for the other. A build without `code-intel-proto` keeps the stamp.
pub(crate) fn proto_stamp(stack_stamp: u32, choice: ProtoResolver) -> u32 {
    #[cfg(feature = "code-intel-proto")]
    if choice == ProtoResolver::Protox {
        return (stack_stamp ^ PROTOX_STAMP_SALT).max(1);
    }
    #[cfg(not(feature = "code-intel-proto"))]
    let _ = choice;
    stack_stamp
}

/// Mixed into the stamp of the Protocol Buffers ruleset while `protox` resolves them.
#[cfg(feature = "code-intel-proto")]
const PROTOX_STAMP_SALT: u32 = 0x9E37_79B9;

/// Size the stack-graph admission budget from the resolved footprint ceiling in MiB (`0` keeps the
/// default). Call once before the resolve pass fans out.
#[cfg(feature = "code-intel-stack")]
pub fn configure_stack_budget(footprint_limit_mb: u64) {
    crate::intel::stackgraph::configure_admission_budget(footprint_limit_mb);
}

/// Emit, and reset, the stack-graph counters as one debug event. Call after the resolve pass.
#[cfg(feature = "code-intel-stack")]
pub fn report_stack_stats() {
    let stats = crate::intel::stackgraph::take_stats();
    tracing::debug!(
        stackgraph = stats.stackgraph,
        fallback_large = stats.fallback_large,
        fallback_budget = stats.fallback_budget,
        slot_wait_ms = stats.slot_wait_ms,
        "resolve: stack-graph counters"
    );
}

/// oxc-backed resolution for JS/TS. Fails with [`DegradedReason::NonUtf8`] when the source isn't
/// UTF-8 and [`DegradedReason::Unsupported`] when the path isn't a recognized JS/TS extension (the
/// dispatcher then falls back to locals).
#[cfg(feature = "code-intel-js")]
fn resolve_js(lang: LangId, path: &Path, source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    use crate::intel::model::{ExportEdge, ImportEdge};

    let src = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    let source_type = crate::intel::js::source_type_for_path(path).ok_or(DegradedReason::Unsupported)?;
    let analysis = crate::intel::js::analyze(src, source_type);

    let mut out = FileResolvedRefs::new(lang);
    out.intra = analysis
        .resolved
        .iter()
        .map(|r| ResolvedEdge {
            use_start: r.use_start,
            use_end: r.use_end,
            def_start: r.def_start,
            def_end: r.def_end,
        })
        .collect();
    out.intra.sort_by_key(|edge| edge.use_start);
    out.imports = analysis
        .imports
        .into_iter()
        .map(|i| ImportEdge {
            local: i.local,
            specifier: i.specifier,
            imported: i.imported,
            is_type: i.is_type,
            local_start: i.local_start,
            module_only: i.module_only,
        })
        .collect();
    out.exports = analysis
        .exports
        .into_iter()
        .map(|e| ExportEdge {
            name: e.name,
            name_start: e.name_start,
        })
        .collect();
    out.reexports = analysis.reexports;
    out.engine = Some(ResolveEngine::Oxc);
    Ok(out)
}

/// tree-sitter `locals`-backed intra-file resolution for any language with a locals query.
///
/// Emits real identifier spans via `LocalBindings::edges_spanned` — the end bytes come straight
/// from the tree-sitter capture nodes, so `goto_definition` name extraction and span-containment
/// work on non-JS languages instead of degrading against zero-width spans.
pub(crate) fn resolve_via_locals(lang: LangId, source: &[u8]) -> FileResolvedRefs {
    use crate::lang::{ParseOutcome, parse_with_default_timeout, with_parser};

    let mut out = FileResolvedRefs::new(lang);
    out.engine = Some(ResolveEngine::None);
    let tree = match with_parser(lang, |p| parse_with_default_timeout(p, source)) {
        Ok(ParseOutcome::Ok(tree)) => tree,
        _ => return out,
    };
    let Ok(bindings) = crate::extract::locals::resolve_locals(lang, &tree, source) else {
        return out;
    };
    if matches!(crate::extract::locals::locals_query(lang), Ok(Some(_))) {
        out.engine = Some(ResolveEngine::Locals);
    }
    out.intra = bindings
        .edges_spanned()
        .map(|(use_start, use_end, def_start, def_end)| ResolvedEdge {
            use_start,
            use_end,
            def_start,
            def_end,
        })
        .collect();
    out.intra.sort_by_key(|edge| edge.use_start);
    out
}

#[cfg(all(test, feature = "code-intel-js"))]
mod tests {
    use super::*;

    #[test]
    fn resolve_file_js_yields_intra_edges_and_imports() {
        let src = b"import { helper } from './util';\nfunction f() {\n  const x = 1;\n  return x + helper();\n}\n";
        let refs = resolve_file("typescript", Path::new("app.ts"), src, true);

        let x_def = b"import { helper } from './util';\nfunction f() {\n  const ".len() as u32;
        assert!(
            refs.intra.iter().any(|e| e.def_start == x_def),
            "the `x` use must resolve to the local `const x` definition"
        );
        assert!(
            refs.imports
                .iter()
                .any(|i| i.local == "helper" && i.specifier == "./util"),
            "the `helper` import edge must be captured"
        );
    }

    #[test]
    fn resolve_via_locals_emits_real_spans() {
        let _ = crate::lang::ensure_grammars();
        if !matches!(crate::extract::locals::locals_query("python"), Ok(Some(_))) {
            crate::testing::unavailable(
                "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
                "the python grammar or its locals query is unavailable",
            );
            return;
        }
        let src = b"def outer(a):\n    count = 1\n    return count + a\n";
        let refs = resolve_via_locals("python", src);
        assert!(
            refs.intra
                .iter()
                .all(|e| e.use_end > e.use_start && e.def_end > e.def_start),
            "locals-path edges must carry real (non-zero-width) spans"
        );
        let count_use = b"def outer(a):\n    count = 1\n    return ".len() as u32;
        let edge = refs
            .intra
            .iter()
            .find(|e| e.use_start == count_use)
            .expect("the `count` use edge must be present");
        assert_eq!(
            edge.use_end - edge.use_start,
            "count".len() as u32,
            "count ref span width"
        );
        assert_eq!(
            edge.def_end - edge.def_start,
            "count".len() as u32,
            "count def span width"
        );
    }

    #[test]
    fn resolve_file_non_utf8_yields_empty() {
        let refs = resolve_file("typescript", Path::new("bad.ts"), &[0xff, 0xfe, 0x00], true);
        assert!(refs.is_empty(), "non-UTF-8 source must yield empty facts, not panic");
    }

    #[test]
    fn a_non_utf8_typescript_file_reports_why_it_degraded() {
        let refs = resolve_file("typescript", Path::new("bad.ts"), &[0xff, 0xfe, 0x00], true);
        assert_eq!(refs.degraded_reason, Some(DegradedReason::NonUtf8));
    }

    #[test]
    fn an_unrecognised_typescript_extension_reports_unsupported() {
        let refs = resolve_file("typescript", Path::new("app.unknown"), b"const a = 1;", true);
        assert_eq!(refs.degraded_reason, Some(DegradedReason::Unsupported));
    }

    #[test]
    fn a_resolved_typescript_file_is_not_degraded() {
        let refs = resolve_file("typescript", Path::new("app.ts"), b"const a = 1;\nlet b = a;\n", true);
        assert_eq!((refs.engine, refs.degraded_reason), (Some(ResolveEngine::Oxc), None));
    }

    #[test]
    fn precise_false_skips_oxc_so_no_import_edges() {
        let src = b"import { helper } from './util';\nfunction f() { return helper(); }\n";
        let refs = resolve_file("typescript", Path::new("app.ts"), src, false);
        assert!(
            refs.imports.is_empty() && refs.exports.is_empty(),
            "precise=false must skip oxc, so no import/export edges are produced: {refs:?}"
        );
    }
}

#[cfg(test)]
mod support_tests {
    use super::supports;

    #[test]
    fn support_is_a_property_of_the_language_not_of_a_file() {
        let _ = crate::lang::ensure_grammars().expect("grammar bootstrap");
        assert!(supports("python"), "python has a vendored locals query");
        assert!(supports("go"), "go has a vendored locals query");
        assert!(supports("ruby"), "ruby ships an upstream locals query");
        assert!(supports("rust"), "rust has a stack-graph ruleset");
        assert!(!supports("not-a-language"));
    }
}

#[cfg(all(test, feature = "code-intel-stack"))]
mod degraded_tests {
    use super::*;

    #[test]
    fn a_non_utf8_python_file_falls_back_to_locals_and_says_why() {
        let _ = crate::lang::ensure_grammars();
        if !matches!(crate::extract::locals::locals_query("python"), Ok(Some(_))) {
            crate::testing::unavailable(
                "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
                "the python grammar or its locals query is unavailable",
            );
            return;
        }
        let refs = resolve_file("python", Path::new("bad.py"), b"x = 1\n\xff\xfe\n", true);
        assert_eq!(refs.engine, Some(ResolveEngine::Locals));
        assert_eq!(refs.degraded_reason, Some(DegradedReason::NonUtf8));
    }

    #[test]
    fn precise_resolution_switched_off_is_a_choice_not_a_degradation() {
        let _ = crate::lang::ensure_grammars();
        let refs = resolve_file("python", Path::new("a.py"), b"x = 1\n", false);
        assert_eq!(refs.degraded_reason, None);
    }
}
