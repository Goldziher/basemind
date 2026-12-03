//! Stack-graph resolution engine (feature `code-intel-stack`).
//!
//! Turns a Python or Java file into precise intra-file `FileResolvedRefs` by executing the
//! vendored `.tsg` name-binding rules against the file's tree-sitter parse tree, building a
//! per-file `StackGraph`, and running the `ForwardPartialPathStitcher` to resolve every
//! reference node to the definition node(s) it binds to *within the same file*.
//!
//! The `.tsg` rulesets are the same ones tree-sitter-stack-graphs ships upstream. They are
//! compiled into a `StackGraphLanguage` **once per language** and cached, because parsing +
//! validating the DSL is expensive relative to per-file work.
//!
//! ## Byte-span extraction
//!
//! Each resolved (reference, definition) pair is mapped to a `ResolvedEdge` of BYTE offsets.
//! A stack-graph node carries a `lsp_positions::Span` in its `SourceInfo`; each endpoint is a
//! `Position { column: Offset { utf8_offset }, containing_line: Range<usize>, .. }`, so the
//! absolute byte offset of a position is `containing_line.start + column.utf8_offset`.
//!
//! ## Imports / exports
//!
//! `imports` and `exports` are derived from small dedicated per-language tree-sitter queries (see
//! `extract_imports` / `extract_exports`) rather than mined from the stack graph: the queries
//! capture the local-name / export identifier nodes directly, so `local_start` / `name_start` are
//! byte-precise, and this avoids re-deriving fiddly root/jump-to-scope reachability from the graph.
//! `intra` — the hard part — comes from the stack graph.
//!
//! Never panics: a parse failure, `.tsg` build error, or stitch error yields `None`, so the
//! dispatcher falls back to the tree-sitter `locals` engine.

use std::sync::{Arc, LazyLock};

use stack_graphs::arena::Handle;
use stack_graphs::graph::{Node, StackGraph};
use stack_graphs::stitching::{DatabaseCandidates, ForwardPartialPathStitcher, StitcherConfig};
use tree_sitter_graph::Variables;
use tree_sitter_stack_graphs::StackGraphLanguage;

use crate::intel::model::{DegradedReason, FileResolvedRefs, ResolveEngine, ResolvedEdge};
use crate::lang::LangId;
use crate::once_map::OnceMap;

#[path = "stackgraph_admission.rs"]
mod admission;
#[path = "stackgraph_scratch.rs"]
mod scratch;
pub use admission::{ResolveStats, snapshot_stats, take_stats};

/// The vendored Python name-binding rules.
const PYTHON_TSG: &str = include_str!("tsg/python.tsg");
/// The vendored Java name-binding rules.
const JAVA_TSG: &str = include_str!("tsg/java.tsg");

/// True for the languages this engine has a `.tsg` ruleset for. Callers dispatch to
/// [`resolve_stackgraph`] only when this returns true.
pub fn has_tsg_ruleset(lang: LangId) -> bool {
    matches!(lang, "python" | "java")
}

/// The raw `.tsg` source for a supported language, with grammar-drift adaptations applied.
///
/// GRAMMAR DRIFT: basemind's tree-sitter Python grammar (TSLP 1.12.5) has no `except_group_clause`
/// node (the `except*` construct). The upstream `python.tsg` references it in two places — an
/// alternation entry and a standalone stanza — both of which fail to compile against our grammar.
/// We strip both; `except*` handling folds into the existing `except_clause` rules already present.
fn tsg_source(lang: LangId) -> Option<String> {
    match lang {
        "python" => Some(adapt_python_tsg(&normalize_newlines(PYTHON_TSG))),
        "java" => Some(normalize_newlines(JAVA_TSG)),
        _ => None,
    }
}

/// Rewrite CRLF line endings to LF. A Windows checkout with `core.autocrlf` turns the vendored
/// `.tsg` files into CRLF, which would defeat the newline-anchored patterns in
/// [`adapt_python_tsg`] and leave the grammar-drift references in place.
fn normalize_newlines(src: &str) -> String {
    src.replace("\r\n", "\n")
}

/// Remove the two `except_group_clause` references that don't exist in basemind's Python grammar.
/// Both are self-contained: one alternation list entry and one empty stanza.
fn adapt_python_tsg(src: &str) -> String {
    src.replace("  (except_group_clause)\n", "")
        .replace("(except_group_clause) {}\n", "")
}

/// Per-language compiled `.tsg`. A build failure (e.g. residual grammar drift) is cached as `None`
/// so we don't retry a hopeless compile on every file.
struct LangEngine {
    sgl: StackGraphLanguage,
}

// StackGraphLanguage owns a tree_sitter::Language + parsed AST; both are Send+Sync.
static ENGINES: LazyLock<OnceMap<LangId, Option<Arc<LangEngine>>>> = LazyLock::new(OnceMap::default);

/// Compile (once) and return the cached engine for `lang`, or `None` if the `.tsg` won't build.
///
/// Workers that reach a language's first file together wait for one compile and share it.
fn engine(lang: LangId) -> Option<Arc<LangEngine>> {
    ENGINES.get_or_init(lang, || build_engine(lang))
}

/// Compile the `.tsg` for `lang`.
fn build_engine(lang: LangId) -> Option<Arc<LangEngine>> {
    let ts_language = match crate::lang::language(lang) {
        Ok(l) => l,
        Err(err) => {
            tracing::debug!(lang, error = %err, "stackgraph: tree-sitter language unavailable");
            return None;
        }
    };
    let source = tsg_source(lang)?;
    let sgl = match StackGraphLanguage::from_str(ts_language, &source) {
        Ok(mut sgl) => {
            // Resolution reads spans, symbols and edges only. The per-node debug attributes (a
            // formatted string each) and the containing-line, syntax-type and definiens metadata
            // (an interned string each) are never read, so building them is wasted work.
            sgl.set_debug_attributes(false);
            sgl.set_source_metadata(false);
            sgl
        }
        Err(err) => {
            tracing::warn!(
                lang,
                error = %err,
                "stackgraph: .tsg failed to compile — precise resolution disabled for this language, falling back to tree-sitter locals"
            );
            return None;
        }
    };
    Some(Arc::new(LangEngine { sgl }))
}

/// Largest source the stack-graph engine builds. A 100-200 KB file already holds 1-2 GB while it
/// stitches; beyond this the cost is out of proportion to the intra-file edges gained, and the
/// tree-sitter `locals` engine (the fallback) resolves the file cheaply.
pub(crate) const MAX_STACKGRAPH_BYTES: usize = 512 * 1024;

/// A line longer than this marks a minified or generated file: hand-written Python and Java do not
/// have 20 KB lines.
pub(crate) const MINIFIED_LINE_BYTES: usize = 20_000;

/// Files at least this large whose average line is longer than [`MINIFIED_AVG_LINE_BYTES`] are
/// treated as generated even when no single line passes [`MINIFIED_LINE_BYTES`].
pub(crate) const MINIFIED_MIN_BYTES: usize = 4 * 1024;

/// Average line length that marks a large file as generated.
pub(crate) const MINIFIED_AVG_LINE_BYTES: usize = 1_000;

/// True when `src` is too large, or too much like minified or generated code, for the stack-graph
/// engine to add value over the locals fallback.
pub(crate) fn skips_stackgraph(src: &str) -> bool {
    if src.len() > MAX_STACKGRAPH_BYTES {
        return true;
    }
    if src.len() < MINIFIED_MIN_BYTES {
        return false;
    }
    let (lines, longest) = src
        .split('\n')
        .fold((0usize, 0usize), |(n, max), line| (n + 1, max.max(line.len())));
    longest > MINIFIED_LINE_BYTES || src.len() / lines > MINIFIED_AVG_LINE_BYTES
}

/// Release the stack-graph arenas every worker of the current rayon pool keeps between files.
/// Called when a resolve pass ends so the arenas do not stay pinned until the next pass.
pub(crate) fn release_worker_scratch() {
    scratch::discard_kept_on_all_workers();
}

/// Set the admission budget from the resolved footprint ceiling in MiB (`0` keeps the default).
/// The resolve pass calls this once before it fans out.
pub fn configure_admission_budget(footprint_limit_mb: u64) {
    admission::ADMISSION.set_budget(admission::budget_for_footprint_mb(footprint_limit_mb));
}

/// Resolve a single file's intra-file references via its stack graph. Returns `None` on any
/// failure, or when the file is too large or minified for the engine, so the dispatcher can fall
/// back to the tree-sitter `locals` engine. [`resolve_stackgraph_detailed`] says why.
pub fn resolve_stackgraph(lang: LangId, source: &[u8]) -> Option<FileResolvedRefs> {
    resolve_stackgraph_detailed(lang, source).ok()
}

/// [`resolve_stackgraph`], with the [`DegradedReason`] the file was given up on as the error.
pub fn resolve_stackgraph_detailed(lang: LangId, source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    let src = std::str::from_utf8(source).map_err(|_| DegradedReason::NonUtf8)?;
    if skips_stackgraph(src) {
        admission::record(admission::Outcome::FallbackLarge);
        return Err(DegradedReason::NodeCap);
    }
    let engine = engine(lang).ok_or(DegradedReason::Unsupported)?;

    let intra = {
        let _permit = admission::ADMISSION.acquire(admission::weight_for(src.len()));
        resolve_intra(&engine, lang, src)
    };
    let (intra, tree) = match intra {
        Ok(built) => built,
        Err(failure) => {
            admission::record(admission::Outcome::FallbackBudget);
            tracing::debug!(lang, bytes = source.len(), error = %failure.detail, "stackgraph: intra-file resolution failed");
            return Err(failure.reason);
        }
    };
    admission::record(admission::Outcome::Resolved);

    let mut out = FileResolvedRefs::new(lang);
    out.intra = intra;
    populate_from_tree(lang, source, tree.root_node(), &mut out);
    out.engine = Some(ResolveEngine::Stackgraph);
    Ok(out)
}

/// A failed stack-graph build: the reason the file degrades and the detail for the debug log.
#[derive(Debug)]
struct StitchFailure {
    reason: DegradedReason,
    detail: String,
}

/// Per-file wall-clock budget shared by the stack-graph build and both partial-path stitcher
/// passes. The parse step is already timeout-bounded (`parse_with_default_timeout`); this bounds the
/// graph construction + path-stitching that follow, which are worst-case combinatorial in scope
/// nesting / reference count, so a crafted or pathological file (within `max_file_bytes`) can't pin
/// a scanner rayon worker indefinitely. On expiry the call errors and `resolve_stackgraph` degrades
/// to the tree-sitter `locals` fallback. Generous enough to never trip on legitimate source.
const STACKGRAPH_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Cap on partial paths one file may produce before resolution is abandoned. The wall-clock budget
/// does not bound memory: several scan workers each stitching a pathological file for 5 s grew the
/// process from ~2 GB to >11 GB on a large monorepo. Legitimate files stay orders of magnitude below.
const MAX_PARTIAL_PATHS: usize = 50_000;

/// Cap on graph-builder steps (one per executed `.tsg` statement / evaluated value) per file. A 5 s
/// wall-clock budget alone let four parallel workers each reach several GB on files of only 3-12 KB.
const MAX_STEPS: usize = 600_000;

/// Upper bound on the extension work (candidate paths appended) one stitching phase performs before
/// it yields to the cancellation check. This is the bound that actually limits memory. The vendored
/// stitcher polls its cancellation flag once per *phase*, and a phase used to extend every path of
/// the previous one without limit, so on a file whose path frontier multiplies each level one phase
/// could allocate gigabytes between two polls: [`MAX_STEPS`] and [`MAX_PARTIAL_PATHS`] were only ever
/// compared at those boundaries and never got the chance to trip. Unfinished work stays queued for
/// the next phase, so the paths found are unchanged. Small enough that one phase is ~100 KB of
/// transient state, large enough that the poll cost is noise.
const STITCH_PHASE_WORK: usize = 256;

/// Stitching phases one file may run (both passes together) before resolution is abandoned. With
/// [`STITCH_PHASE_WORK`] this caps the extension work per file at about one million candidate
/// paths, which bounds the per-file arenas to the hundreds of MB rather than the unbounded growth
/// seen before. A file that hits it degrades to the tree-sitter `locals` fallback.
const MAX_STITCH_PHASES: usize = 4_096;

/// The `at` label the vendored stitcher passes to its cancellation flag once per phase.
const STITCH_PHASE_CHECK: &str = "finding complete partial paths";

/// A shared wall-clock deadline implementing both the `stack_graphs` and `tree_sitter_stack_graphs`
/// `CancellationFlag` traits (identical `check` shape, distinct error types), so one budget covers
/// the build + both stitcher passes of a single file.
struct Deadline {
    limit: std::time::Duration,
    start: std::time::Instant,
    /// Partial paths produced so far across the stitcher passes; see [`MAX_PARTIAL_PATHS`].
    paths: std::sync::atomic::AtomicUsize,
    /// Graph-builder cancellation checks so far — one per executed statement.
    steps: std::sync::atomic::AtomicUsize,
    /// Stitching phases started so far; see [`MAX_STITCH_PHASES`].
    phases: std::sync::atomic::AtomicUsize,
}

impl Deadline {
    fn start(limit: std::time::Duration) -> Self {
        Self {
            limit,
            start: std::time::Instant::now(),
            paths: std::sync::atomic::AtomicUsize::new(0),
            steps: std::sync::atomic::AtomicUsize::new(0),
            phases: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    /// Count one produced path; the stitchers keep every path in an arena, so this is the memory
    /// proxy that a wall-clock budget alone cannot provide.
    fn note_path(&self) {
        self.paths.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    /// True once a budget is spent. `stitching` selects which counter this poll advances: the
    /// vendored stitcher polls once per phase, the graph builder once per statement.
    fn expired(&self, stitching: bool) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let over_count = if stitching {
            self.phases.fetch_add(1, Relaxed) > MAX_STITCH_PHASES
        } else {
            self.steps.fetch_add(1, Relaxed) > MAX_STEPS
        };
        over_count || self.paths.load(Relaxed) > MAX_PARTIAL_PATHS || self.start.elapsed() > self.limit
    }

    /// Why a failed build or stitch gave up: a spent count cap is [`DegradedReason::NodeCap`], a
    /// spent clock [`DegradedReason::Timeout`], and neither is an engine [`DegradedReason::Error`].
    fn failure(&self, detail: String) -> StitchFailure {
        use std::sync::atomic::Ordering::Relaxed;
        // The counters hold the polls made, and `expired` cancels on the value before its own
        // increment, so a count-cancelled poll leaves at least `MAX + 2`; `MAX + 1` is the poll the
        // clock cancelled while the count was still within budget.
        let over_count = self.steps.load(Relaxed) > MAX_STEPS + 1
            || self.phases.load(Relaxed) > MAX_STITCH_PHASES + 1
            || self.paths.load(Relaxed) > MAX_PARTIAL_PATHS;
        let reason = if over_count {
            DegradedReason::NodeCap
        } else if self.start.elapsed() > self.limit {
            DegradedReason::Timeout
        } else {
            DegradedReason::Error
        };
        StitchFailure { reason, detail }
    }

    /// Counters for the debug log, so a file that tripped a budget can be told from one that did not.
    fn summary(&self) -> String {
        use std::sync::atomic::Ordering::Relaxed;
        format!(
            "steps={} phases={} paths={} elapsed_ms={}",
            self.steps.load(Relaxed),
            self.phases.load(Relaxed),
            self.paths.load(Relaxed),
            self.start.elapsed().as_millis()
        )
    }
}

impl stack_graphs::CancellationFlag for Deadline {
    fn check(&self, at: &'static str) -> Result<(), stack_graphs::CancellationError> {
        if self.expired(at == STITCH_PHASE_CHECK) {
            return Err(stack_graphs::CancellationError(at));
        }
        Ok(())
    }
}

impl tree_sitter_stack_graphs::CancellationFlag for Deadline {
    fn check(&self, at: &'static str) -> Result<(), tree_sitter_stack_graphs::CancellationError> {
        if self.expired(false) {
            return Err(tree_sitter_stack_graphs::CancellationError(at));
        }
        Ok(())
    }
}

/// The stitcher configuration for both passes: default behaviour, with each phase's work bounded
/// by [`STITCH_PHASE_WORK`] so the [`Deadline`] is polled often enough to enforce its budgets.
fn stitcher_config() -> StitcherConfig {
    StitcherConfig::default().with_max_work_per_phase(STITCH_PHASE_WORK)
}

/// Build the stack graph for `src` and stitch reference→definition partial paths, keeping only
/// edges whose definition lands in THIS file. Returns the edges with the parse tree the graph was
/// built from, so the import and export queries need no second parse.
///
/// Runs in this thread's reusable [`scratch::Scratch`], which is empty on entry and emptied again on
/// exit.
fn resolve_intra(
    engine: &LangEngine,
    lang: LangId,
    src: &str,
) -> Result<(Vec<ResolvedEdge>, tree_sitter::Tree), StitchFailure> {
    scratch::with_scratch(|scratch| stitch_file(engine, lang, src, scratch))
}

fn stitch_file(
    engine: &LangEngine,
    lang: LangId,
    src: &str,
    scratch: &mut scratch::Scratch,
) -> Result<(Vec<ResolvedEdge>, tree_sitter::Tree), StitchFailure> {
    let scratch::Scratch { graph, partials, db } = scratch;
    let file = graph.get_or_create_file("<file>");
    let globals = Variables::new();
    let deadline = Deadline::start(STACKGRAPH_BUDGET);

    let tree = engine
        .sgl
        .build_stack_graph_into_with_tree(graph, file, src, &globals, &deadline)
        .map_err(|e| deadline.failure(format!("build_stack_graph_into: {e}")))?;

    ForwardPartialPathStitcher::find_minimal_partial_path_set_in_file(
        graph,
        partials,
        file,
        stitcher_config(),
        &deadline,
        |g, ps, path| {
            deadline.note_path();
            db.add_partial_path(g, ps, path.clone());
        },
    )
    .map_err(|_| {
        deadline.failure(format!(
            "find_minimal_partial_path_set_in_file cancelled ({})",
            deadline.summary()
        ))
    })?;

    let references: Vec<Handle<Node>> = graph.iter_nodes().filter(|h| graph[*h].is_reference()).collect();

    let mut edges: Vec<ResolvedEdge> = Vec::new();
    let mut seen: ahash::AHashSet<(u32, u32, u32, u32)> = ahash::AHashSet::new();
    ForwardPartialPathStitcher::find_all_complete_partial_paths(
        &mut DatabaseCandidates::new(graph, partials, db),
        references,
        stitcher_config(),
        &deadline,
        |g, _ps, path| {
            deadline.note_path();
            let use_node = path.start_node;
            let def_node = path.end_node;
            if !g[def_node].is_definition() || !g[def_node].is_in_file(file) {
                return;
            }
            if !g[use_node].is_in_file(file) {
                return;
            }
            if let (Some((us, ue)), Some((ds, de))) = (span_bytes(g, use_node), span_bytes(g, def_node)) {
                let key = (us, ue, ds, de);
                if seen.insert(key) {
                    edges.push(ResolvedEdge {
                        use_start: us,
                        use_end: ue,
                        def_start: ds,
                        def_end: de,
                    });
                }
            }
        },
    )
    .map_err(|_| {
        deadline.failure(format!(
            "find_all_complete_partial_paths cancelled ({})",
            deadline.summary()
        ))
    })?;
    edges.sort_by_key(|edge| edge.use_start);

    tracing::debug!(
        lang,
        bytes = src.len(),
        budget = %deadline.summary(),
        "stackgraph: resolved"
    );
    Ok((edges, tree))
}

/// Absolute (start, end) byte offsets of a node's source span, or `None` for nodes with no source
/// span (root, jump-to-scope, synthetic scopes). A position's byte offset is the start byte of its
/// containing line plus the UTF-8 column offset within that line.
fn span_bytes(graph: &StackGraph, node: Handle<Node>) -> Option<(u32, u32)> {
    let info = graph.source_info(node)?;
    let span = &info.span;
    let start = span.start.containing_line.start + span.start.column.utf8_offset;
    let end = span.end.containing_line.start + span.end.column.utf8_offset;
    if end <= start {
        return None;
    }
    Some((start as u32, end as u32))
}

/// Fill `imports`/`exports` best-effort from the file's parse tree.
///
/// Both sides are extracted with small per-language tree-sitter queries that capture the **identifier
/// node** directly, so `name_start` / `local_start` are byte-precise:
///
/// - **Exports** must record the byte of the export *identifier*, not the definition node. L1's
///   `Symbol.start_byte` is the definition-node start (the `def` / `class` keyword), which is the
///   wrong anchor for the cross-file join: `goto_definition` would land on the keyword and
///   `resolved_callers_page`'s identifier-byte containment check would miss. The query captures the
///   `name:` identifier of each module-level definition, which is exactly the `name_start` an
///   `ExportEdge` needs (and the byte the resolver's intra `def_start` shares).
/// - **Imports** capture the local-name identifier node, since L1's `Import` only records the
///   whole-statement range, not the per-name local span an `ImportEdge` needs.
///
/// The tree is the one the stack-graph build already parsed, so a file is parsed once.
fn populate_from_tree(lang: LangId, source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    extract_exports(lang, source, root, out);
    extract_imports(lang, source, root, out);
}

/// Reference implementation of the imports/exports extraction that parses `source` itself, as the
/// engine did before it shared the stack-graph build's parse tree. Tests compare the shared-tree
/// path against it; a parse or query failure leaves `out` untouched.
#[cfg(test)]
fn populate_imports_exports(lang: LangId, source: &[u8], out: &mut FileResolvedRefs) {
    use crate::lang::{ParseOutcome, parse_with_default_timeout, with_parser};

    let Ok(ParseOutcome::Ok(tree)) = with_parser(lang, |p| parse_with_default_timeout(p, source)) else {
        return;
    };
    populate_from_tree(lang, source, tree.root_node(), out);
}

/// Extract module-level export identifiers with a cached per-language tree-sitter query. Captures
/// the export **identifier** node (not the definition node), so `name_start` is the byte the
/// cross-file join keys on and `goto_definition` lands on.
fn extract_exports(lang: LangId, source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    use crate::intel::model::ExportEdge;
    use streaming_iterator::StreamingIterator;

    let Some(query) = export_query(lang) else { return };
    let Some(export_idx) = query.capture_index_for_name("export") else {
        return;
    };

    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(&query, root, source);
    while let Some(m) = matches.next() {
        let Some(node) = m.captures().iter().find(|c| c.index == export_idx).map(|c| c.node) else {
            continue;
        };
        let Ok(name) = node.utf8_text(source) else { continue };
        out.exports.push(ExportEdge {
            name: name.to_string(),
            name_start: node.start_byte() as u32,
        });
    }
}

/// Extract import local-name bindings with a cached per-language tree-sitter query.
///
/// Each match yields one `ImportEdge` from three captures: `@local` (required) is the identifier
/// the import binds in this file, `@module` the module specifier, and `@imported` the name bound in
/// that module. A match without `@imported` imports the module itself (Python `import a.b`), so its
/// `imported` is `None`.
fn extract_imports(lang: LangId, source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    use crate::intel::model::ImportEdge;
    use streaming_iterator::StreamingIterator;

    let Some(query) = import_query(lang) else { return };
    let Some(local_idx) = query.capture_index_for_name("local") else {
        return;
    };
    let module_idx = query.capture_index_for_name("module");
    let imported_idx = query.capture_index_for_name("imported");

    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(&query, root, source);
    while let Some(m) = matches.next() {
        let node_of = |idx: Option<u32>| {
            idx.and_then(|idx| m.captures().iter().find(|c| c.index == idx))
                .map(|c| c.node)
        };
        let text_of = |idx: Option<u32>| node_of(idx).and_then(|node| node.utf8_text(source).ok());
        let Some(local_node) = node_of(Some(local_idx)) else {
            continue;
        };
        let Ok(local) = local_node.utf8_text(source) else {
            continue;
        };
        out.imports.push(ImportEdge {
            local: local.to_string(),
            specifier: text_of(module_idx).unwrap_or("").to_string(),
            imported: text_of(imported_idx).map(str::to_string),
            is_type: false,
            local_start: local_node.start_byte() as u32,
            module_only: false,
        });
    }
}

/// Compiled import query per language, built once and cached for the process lifetime.
fn import_query(lang: LangId) -> Option<Arc<tree_sitter::Query>> {
    static IMPORT_QUERIES: LazyLock<OnceMap<LangId, Option<Arc<tree_sitter::Query>>>> = LazyLock::new(OnceMap::default);
    IMPORT_QUERIES.get_or_init(lang, || build_import_query(lang))
}

fn build_import_query(lang: LangId) -> Option<Arc<tree_sitter::Query>> {
    let src = match lang {
        "python" => {
            "(import_from_statement module_name: (_) @module name: (dotted_name . (identifier) @local .) @imported)\n\
             (import_from_statement module_name: (_) @module \
                name: (aliased_import name: (dotted_name) @imported alias: (identifier) @local))\n\
             (import_statement name: (dotted_name . (identifier) @local) @module)\n\
             (import_statement name: (aliased_import name: (dotted_name) @module alias: (identifier) @local))"
        }
        "java" => "(import_declaration (scoped_identifier name: (identifier) @local @imported) @module)",
        _ => return None,
    };
    let ts_language = crate::lang::language(lang).ok()?;
    match tree_sitter::Query::new(&ts_language, src) {
        Ok(q) => Some(Arc::new(q)),
        Err(err) => {
            tracing::debug!(lang, error = %err, "stackgraph: import query failed to compile");
            None
        }
    }
}

/// Compiled export query per language, built once and cached for the process lifetime.
fn export_query(lang: LangId) -> Option<Arc<tree_sitter::Query>> {
    static EXPORT_QUERIES: LazyLock<OnceMap<LangId, Option<Arc<tree_sitter::Query>>>> = LazyLock::new(OnceMap::default);
    EXPORT_QUERIES.get_or_init(lang, || build_export_query(lang))
}

fn build_export_query(lang: LangId) -> Option<Arc<tree_sitter::Query>> {
    let src = match lang {
        "python" => {
            "(module (function_definition name: (identifier) @export))\n\
             (module (class_definition name: (identifier) @export))\n\
             (module (decorated_definition (function_definition name: (identifier) @export)))\n\
             (module (decorated_definition (class_definition name: (identifier) @export)))\n\
             (module (assignment left: (identifier) @export))"
        }
        "java" => {
            "(program (class_declaration name: (identifier) @export))\n\
             (program (interface_declaration name: (identifier) @export))\n\
             (program (enum_declaration name: (identifier) @export))\n\
             (program (record_declaration name: (identifier) @export))"
        }
        _ => return None,
    };
    let ts_language = crate::lang::language(lang).ok()?;
    match tree_sitter::Query::new(&ts_language, src) {
        Ok(q) => Some(Arc::new(q)),
        Err(err) => {
            tracing::debug!(lang, error = %err, "stackgraph: export query failed to compile");
            None
        }
    }
}

#[cfg(all(test, feature = "code-intel-stack"))]
mod tests {
    use super::*;

    /// True when `lang`'s grammar cannot be loaded, reported through [`crate::testing::unavailable`],
    /// which fails the test unless the environment allows a missing grammar.
    fn grammar_unavailable(lang: LangId) -> bool {
        let _ = crate::lang::ensure_grammars();
        if crate::lang::language(lang).is_ok() {
            return false;
        }
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            &format!("the {lang} grammar is unavailable"),
        );
        true
    }

    /// Resolve `src` with the grammar present: a `None` is an engine or resolution failure, not a
    /// missing precondition, so it fails the test.
    fn resolved(lang: LangId, src: &str) -> FileResolvedRefs {
        resolve_stackgraph(lang, src.as_bytes())
            .unwrap_or_else(|| panic!("{lang} stack-graph resolution returned None for {src:?}"))
    }

    #[test]
    fn crlf_tsg_source_is_adapted_like_lf() {
        let lf = "a\n  (except_group_clause)\nb\n(except_group_clause) {}\nc\n";
        let crlf = lf.replace('\n', "\r\n");
        assert_eq!(normalize_newlines(&crlf), lf);
        assert_eq!(adapt_python_tsg(&normalize_newlines(&crlf)), "a\nb\nc\n");
        assert_eq!(normalize_newlines("x\ny\n"), "x\ny\n");
    }

    #[test]
    fn typed_splat_parameter_does_not_abort_resolution() {
        if grammar_unavailable("python") {
            return;
        }
        let src = "from m import f\n\n\ndef g(a: str, **kw: str) -> None:\n    return f(a)\n";
        let refs = resolved("python", src);
        let import_binding = src.find("from m import f").unwrap() as u32 + "from m import ".len() as u32;
        let use_site = src.find("return f(a)").unwrap() as u32 + "return ".len() as u32;
        assert_eq!(
            refs.intra.iter().find(|e| e.use_start == use_site).map(|e| e.def_start),
            Some(import_binding),
            "imported `f` must resolve even when the function has a typed **kwargs param; edges: {:?}",
            refs.intra
        );
    }

    /// Assert `f` (imported at `from m import f`) resolves to its import binding when used at the
    /// `use_marker` site — i.e. the surrounding construct did not abort the whole-file build. These
    /// lock the grammar-drift / upstream-rule fixes found by sweeping real Python (grantflow).
    fn assert_import_resolves(src: &str, use_marker: &str) {
        let refs = resolved("python", src);
        let import_binding =
            src.find("from m import f").expect("import present") as u32 + "from m import ".len() as u32;
        let use_site = src.find(use_marker).expect("use present") as u32 + (use_marker.len() - 3) as u32;
        assert_eq!(
            refs.intra.iter().find(|e| e.use_start == use_site).map(|e| e.def_start),
            Some(import_binding),
            "imported `f` must resolve (construct must not abort the build); edges: {:?}",
            refs.intra
        );
    }

    #[test]
    fn class_keyword_base_does_not_abort_resolution() {
        if grammar_unavailable("python") {
            return;
        }
        assert_import_resolves(
            "from m import f\n\n\nclass Cfg(dict, total=False):\n    pass\n\n\ndef g():\n    return f()\n",
            "return f()",
        );
    }

    #[test]
    fn parameterless_lambda_does_not_abort_resolution() {
        if grammar_unavailable("python") {
            return;
        }
        assert_import_resolves(
            "from m import f\n\n\nnoop = lambda: 0\n\n\ndef g():\n    return f()\n",
            "return f()",
        );
    }

    #[test]
    fn chained_assignment_does_not_abort_resolution() {
        if grammar_unavailable("python") {
            return;
        }
        assert_import_resolves(
            "from m import f\n\n\ndef g():\n    a = b = f()\n    return a\n",
            "b = f()",
        );
    }

    /// Find the intra edge whose use starts at `use_start`; panics if absent.
    fn edge_for_use(refs: &FileResolvedRefs, use_start: u32) -> &ResolvedEdge {
        refs.intra
            .iter()
            .find(|e| e.use_start == use_start)
            .unwrap_or_else(|| panic!("no intra edge for use at byte {use_start}; edges: {:?}", refs.intra))
    }

    #[test]
    fn python_local_shadows_module_and_import() {
        if grammar_unavailable("python") {
            return;
        }
        let src = "from m import x\nX_MODULE = 1\ndef f():\n    x = 2\n    return x\n";
        let refs = resolved("python", src);
        let local_def = src.find("    x = 2").unwrap() as u32 + 4;
        let return_use = src.rfind("return x").unwrap() as u32 + "return ".len() as u32;
        let edge = edge_for_use(&refs, return_use);
        assert_eq!(
            edge.def_start, local_def,
            "the `return x` use must resolve to the local `x = 2` def, not the module/import x"
        );
        assert!(
            edge.use_end > edge.use_start && edge.def_end > edge.def_start,
            "spans non-empty"
        );
        assert_eq!(edge.def_end - edge.def_start, 1, "`x` def is one byte wide");
    }

    #[test]
    fn python_per_function_params_are_distinct() {
        if grammar_unavailable("python") {
            return;
        }
        let src = "def first(x):\n    return x\ndef second(x):\n    return x * 2\n";
        let refs = resolved("python", src);
        let first_param = src.find("first(x)").unwrap() as u32 + "first(".len() as u32;
        let second_param = src.find("second(x)").unwrap() as u32 + "second(".len() as u32;
        let first_use = src.find("return x\n").unwrap() as u32 + "return ".len() as u32;
        let second_use = src.find("return x * 2").unwrap() as u32 + "return ".len() as u32;

        assert_eq!(
            edge_for_use(&refs, first_use).def_start,
            first_param,
            "first fn's `x` use resolves to first fn's param"
        );
        assert_eq!(
            edge_for_use(&refs, second_use).def_start,
            second_param,
            "second fn's `x` use resolves to second fn's param (distinct from first)"
        );
    }

    #[test]
    fn python_comprehension_var_shadows_outer() {
        if grammar_unavailable("python") {
            return;
        }
        let src = "def g():\n    x = \"outer\"\n    values = [x for x in range(3)]\n    return x\n";
        let refs = resolved("python", src);
        let outer_def = src.find("    x = \"outer\"").unwrap() as u32 + 4;
        let comp_binding = src.find("for x in").unwrap() as u32 + "for ".len() as u32;
        let comp_use = src.find("[x for").unwrap() as u32 + 1;
        let comp_edge = edge_for_use(&refs, comp_use);
        assert_eq!(
            comp_edge.def_start, comp_binding,
            "comprehension element `x` must bind to the comprehension var, not outer `x` at {outer_def}"
        );
    }

    #[test]
    fn java_field_vs_local_resolve_correctly() {
        if grammar_unavailable("java") {
            return;
        }
        let src = "class C {\n    private int value = 1;\n    public int m() {\n        int value = 2;\n        return value;\n    }\n}\n";
        let refs = resolved("java", src);
        let local_def = src.find("int value = 2").unwrap() as u32 + "int ".len() as u32;
        let return_use = src.find("return value;").unwrap() as u32 + "return ".len() as u32;
        let edge = edge_for_use(&refs, return_use);
        assert_eq!(
            edge.def_start, local_def,
            "`return value` inside m() must resolve to the local `value`, not the field"
        );
    }

    #[test]
    fn java_imported_class_not_conflated_with_local_method() {
        if grammar_unavailable("java") {
            return;
        }
        let src = "import a.b.Foo;\nclass C {\n    String greet() { return \"local\"; }\n    String use() {\n        String s = Foo.greet();\n        return s;\n    }\n}\n";
        let refs = resolved("java", src);
        let local_s_def = src.find("String s =").unwrap() as u32 + "String ".len() as u32;
        let return_use = src.find("return s;").unwrap() as u32 + "return ".len() as u32;
        assert_eq!(
            edge_for_use(&refs, return_use).def_start,
            local_s_def,
            "the file resolved: `return s` binds to the local `s`"
        );
        let local_greet_def = src.find("String greet()").unwrap() as u32 + "String ".len() as u32;
        let foo_greet_use = src.find("Foo.greet()").unwrap() as u32 + "Foo.".len() as u32;
        if let Some(edge) = refs.intra.iter().find(|e| e.use_start == foo_greet_use) {
            assert_ne!(
                edge.def_start, local_greet_def,
                "`Foo.greet()` must not conflate with the local `greet` method"
            );
        }
    }

    #[test]
    fn a_clock_cancel_at_the_step_boundary_is_a_timeout_not_a_node_cap() {
        use std::sync::atomic::Ordering::Relaxed;
        let deadline = Deadline::start(std::time::Duration::ZERO);
        std::thread::sleep(std::time::Duration::from_millis(2));
        deadline.steps.store(MAX_STEPS, Relaxed);
        assert!(tree_sitter_stack_graphs::CancellationFlag::check(&deadline, "executing statement").is_err());
        assert_eq!(deadline.failure(String::new()).reason, DegradedReason::Timeout);

        let deadline = Deadline::start(std::time::Duration::ZERO);
        std::thread::sleep(std::time::Duration::from_millis(2));
        deadline.phases.store(MAX_STITCH_PHASES, Relaxed);
        assert!(stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_err());
        assert_eq!(deadline.failure(String::new()).reason, DegradedReason::Timeout);
    }

    #[test]
    fn a_spent_step_count_is_a_node_cap_even_with_the_clock_spent() {
        use std::sync::atomic::Ordering::Relaxed;
        let deadline = Deadline::start(std::time::Duration::ZERO);
        std::thread::sleep(std::time::Duration::from_millis(2));
        deadline.steps.store(MAX_STEPS + 1, Relaxed);
        assert!(tree_sitter_stack_graphs::CancellationFlag::check(&deadline, "executing statement").is_err());
        assert_eq!(deadline.failure(String::new()).reason, DegradedReason::NodeCap);
    }

    #[test]
    fn stitch_polls_are_counted_apart_from_builder_steps() {
        let deadline = Deadline::start(std::time::Duration::from_secs(3600));
        for _ in 0..MAX_STITCH_PHASES {
            assert!(
                stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_ok(),
                "phases within the budget must not cancel"
            );
        }
        assert_eq!(
            deadline.steps.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "stitcher polls must not spend the graph-builder step budget"
        );
        assert!(
            tree_sitter_stack_graphs::CancellationFlag::check(&deadline, "executing statement").is_ok(),
            "the builder budget is untouched by stitching"
        );
        let mut cancelled = false;
        for _ in 0..8 {
            cancelled |= stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_err();
        }
        assert!(cancelled, "polling past MAX_STITCH_PHASES must cancel");
    }

    #[test]
    fn stitcher_phases_are_work_bounded() {
        assert_eq!(stitcher_config().max_work_per_phase(), STITCH_PHASE_WORK);
        assert!(
            STITCH_PHASE_WORK.saturating_mul(MAX_STITCH_PHASES) < 4_000_000,
            "the per-file extension budget is the memory bound; keep it in the low millions"
        );
    }

    /// Enough references that the stitcher needs many bounded phases: the edges must still all be
    /// found, because bounding a phase defers work and never drops it.
    #[test]
    fn many_references_still_resolve_across_bounded_phases() {
        if grammar_unavailable("python") {
            return;
        }
        let mut src = String::new();
        for i in 0..120 {
            src.push_str(&format!("def f{i}(a):\n    return a\n\n"));
        }
        src.push_str("def main():\n");
        for i in 0..120 {
            src.push_str(&format!("    v{i} = f{i}({i})\n"));
        }
        let refs = resolved("python", &src);
        for i in 0..120 {
            let def = src.find(&format!("def f{i}(")).unwrap() as u32 + "def ".len() as u32;
            let call = src.find(&format!("= f{i}(")).unwrap() as u32 + "= ".len() as u32;
            let edge = refs
                .intra
                .iter()
                .find(|e| e.use_start == call)
                .unwrap_or_else(|| panic!("the call to f{i} must resolve"));
            assert_eq!(edge.def_start, def, "f{i} must resolve to its own definition");
        }
    }

    /// The resolve pass reaches its first Java files on every worker at once: one `.tsg` compile,
    /// one engine and one import / export query per language, shared, none leaked.
    #[test]
    fn concurrent_first_use_builds_one_engine_per_language() {
        if grammar_unavailable("java") {
            return;
        }
        const THREADS: usize = 8;
        let barrier = std::sync::Barrier::new(THREADS);
        type Built = (
            Option<Arc<LangEngine>>,
            Option<Arc<tree_sitter::Query>>,
            Option<Arc<tree_sitter::Query>>,
        );
        let built: Vec<Built> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        (engine("java"), import_query("java"), export_query("java"))
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("worker")).collect()
        });
        fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        }
        let (engine0, import0, export0) = &built[0];
        assert!(engine0.is_some() && import0.is_some() && export0.is_some());
        for (engine, import, export) in &built {
            assert!(same(engine, engine0) && same(import, import0) && same(export, export0));
        }
    }

    #[test]
    fn java_for_lambda_and_constructor_calls_resolve() {
        if grammar_unavailable("java") {
            return;
        }
        let src = "class C {\n  int f(java.util.List<Integer> xs) {\n    int t = 0;\n    for (int i = 0; i < 3; i++) { t += i; }\n    Runnable r = () -> { t2(); };\n    Object o = new C(t, 1);\n    xs.forEach(x -> x + 1);\n    return t;\n  }\n  void t2() {}\n}\n";
        let refs = resolved("java", src);
        let use_t = src.rfind("return t;").unwrap() as u32 + "return ".len() as u32;
        let def_t = src.find("int t = 0").unwrap() as u32 + "int ".len() as u32;
        assert_eq!(edge_for_use(&refs, use_t).def_start, def_t);
    }

    #[test]
    fn java_static_method_is_reached_through_its_class() {
        if grammar_unavailable("java") {
            return;
        }
        let src = "class C {\n  public static int s() { return 1; }\n  int i() { return 2; }\n  int u() { return C.s() + C.s(); }\n  int w(Object o) {\n    switch (o) { case String t -> { return 1; } default -> { return 0; } }\n  }\n}\n";
        let refs = resolved("java", src);
        let def_s = src.find("s() {").unwrap() as u32;
        let use_s = src.find("C.s()").unwrap() as u32 + "C.".len() as u32;
        assert_eq!(
            edge_for_use(&refs, use_s).def_start,
            def_s,
            "C.s() reaches the static method"
        );
    }
}

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_import_tests.rs"]
mod import_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_skip_tests.rs"]
mod skip_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_reuse_tests.rs"]
mod reuse_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_export_tests.rs"]
mod export_tests;
