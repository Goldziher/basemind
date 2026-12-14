//! Stack-graph resolution engine (feature `code-intel-stack`).
//!
//! Turns a Python, Java, Bash, C#, HCL, Terraform, Go, C, C++, Rust, Kotlin, Starlark or Protocol Buffers file into precise intra-file `FileResolvedRefs` by executing the
//! vendored `.tsg` name-binding rules against the file's tree-sitter parse tree, building a
//! per-file `StackGraph`, and running the `ForwardPartialPathStitcher` to resolve every
//! reference node to the definition node(s) it binds to *within the same file*.
//!
//! The Python and Java `.tsg` rulesets are the ones tree-sitter-stack-graphs ships upstream; the
//! other rulesets are written for basemind and resolve within one file. They are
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
//! A language whose scope spans several files (Terraform and Go) also records its declarations as
//! exports and the references it left unbound as `unbound` facts, read from the same parse tree (see
//! `stackgraph_unbound.rs`); a join over the files binds the one to the other.
//!
//! Never panics: a parse failure, `.tsg` build error, or stitch error yields `None`, so the
//! dispatcher falls back to the tree-sitter `locals` engine.

use std::sync::{Arc, LazyLock};

use stack_graphs::arena::Handle;
use stack_graphs::graph::{Node, StackGraph};
use stack_graphs::partial::PartialPath;
use stack_graphs::stitching::{DatabaseCandidates, ForwardPartialPathStitcher, StitcherConfig};
use tree_sitter_graph::Variables;
use tree_sitter_stack_graphs::StackGraphLanguage;

use crate::intel::model::{DegradedReason, FileResolvedRefs, ResolveEngine, ResolvedEdge};
use crate::lang::LangId;
use crate::once_map::OnceMap;

#[path = "stackgraph_admission.rs"]
mod admission;
#[path = "stackgraph_bash.rs"]
mod bash;
#[path = "stackgraph_go.rs"]
mod go;
#[path = "stackgraph_hcl.rs"]
mod hcl;
#[path = "stackgraph_rust.rs"]
mod rust;
#[path = "stackgraph_scratch.rs"]
mod scratch;
#[path = "stackgraph_starlark.rs"]
mod starlark;
#[path = "stackgraph_unbound.rs"]
mod unbound;
pub use admission::{ResolveStats, snapshot_stats, take_stats};

/// The vendored Python name-binding rules.
const PYTHON_TSG: &str = include_str!("tsg/python.tsg");
/// The vendored Java name-binding rules.
const JAVA_TSG: &str = include_str!("tsg/java.tsg");
/// The Bash name-binding rules. Shell `source` imports are the extractor's, not this ruleset's.
const BASH_TSG: &str = include_str!("tsg/bash.tsg");
/// The C# name-binding rules.
const CSHARP_TSG: &str = include_str!("tsg/csharp.tsg");
/// The HCL and Terraform name-binding rules, shared by the `hcl` and `terraform` grammars.
const HCL_TSG: &str = include_str!("tsg/hcl.tsg");
/// The Go name-binding rules.
const GO_TSG: &str = include_str!("tsg/go.tsg");
/// The Rust name-binding rules. The `use` imports and the exports for the cross-file side are read
/// from the parse tree (`stackgraph_rust.rs`); `mod` and `use` paths map onto files in `module_rust.rs`.
const RUST_TSG: &str = include_str!("tsg/rust.tsg");
/// The C name-binding rules. `#include` imports and file-scope exports are the extractor's.
const C_TSG: &str = include_str!("tsg/c.tsg");
/// The C++ name-binding rules, an extension of the C rules. `#include` imports and file-scope
/// exports are the extractor's.
const CPP_TSG: &str = include_str!("tsg/cpp.tsg");
/// The Kotlin name-binding rules. Imports and top-level exports are the extractor's.
const KOTLIN_TSG: &str = include_str!("tsg/kotlin.tsg");
/// The Starlark name-binding rules. `load()` imports are the extractor's, not this ruleset's.
const STARLARK_TSG: &str = include_str!("tsg/starlark.tsg");
/// The Protocol Buffers name-binding rules. `import` statements are the file-import graph's.
const PROTO_TSG: &str = include_str!("tsg/proto.tsg");

/// The languages this engine has a `.tsg` ruleset for.
const TSG_LANGS: [&str; 13] = [
    "python",
    "java",
    "bash",
    "csharp",
    "hcl",
    "terraform",
    "go",
    "rust",
    "c",
    "cpp",
    "kotlin",
    "starlark",
    "proto",
];

/// True for the languages this engine has a `.tsg` ruleset for. Callers dispatch to
/// [`resolve_stackgraph`] only when this returns true.
pub fn has_tsg_ruleset(lang: LangId) -> bool {
    TSG_LANGS.contains(&lang)
}

/// A non-zero stamp of the ruleset `lang` resolves with, or `0` for a language without one. It
/// changes whenever the embedded `.tsg` source does, so a cached resolution computed under older
/// rules reads as a miss with no manual `RESOLVE_EPOCH` bump.
pub fn ruleset_stamp(lang: LangId) -> u32 {
    static STAMPS: LazyLock<Vec<(&'static str, u32)>> = LazyLock::new(|| {
        TSG_LANGS
            .iter()
            .filter_map(|&lang| tsg_source(lang).map(|src| (lang, stamp_of(src.as_bytes()))))
            .collect()
    });
    STAMPS
        .iter()
        .find_map(|&(name, stamp)| (name == lang).then_some(stamp))
        .unwrap_or(0)
}

/// One stamp over every ruleset: what the resolve pass records to learn that any rule changed.
pub fn rulesets_stamp() -> u32 {
    static STAMP: LazyLock<u32> = LazyLock::new(|| {
        let joined: Vec<u8> = TSG_LANGS
            .iter()
            .flat_map(|&lang| ruleset_stamp(lang).to_be_bytes())
            .collect();
        stamp_of(&joined)
    });
    *STAMP
}

/// The first four bytes of the digest of `bytes`, never zero (zero means "no ruleset").
fn stamp_of(bytes: &[u8]) -> u32 {
    let digest = crate::intel::resolver_io::digest(bytes);
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]).max(1)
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
        "bash" => Some(normalize_newlines(BASH_TSG)),
        "csharp" => Some(normalize_newlines(CSHARP_TSG)),
        "hcl" | "terraform" => Some(normalize_newlines(HCL_TSG)),
        "go" => Some(normalize_newlines(GO_TSG)),
        "rust" => Some(normalize_newlines(RUST_TSG)),
        "c" => Some(normalize_newlines(C_TSG)),
        "cpp" => Some(normalize_newlines(CPP_TSG)),
        "kotlin" => Some(normalize_newlines(KOTLIN_TSG)),
        "starlark" => Some(normalize_newlines(STARLARK_TSG)),
        "proto" => Some(normalize_newlines(PROTO_TSG)),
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

/// A line longer than this marks a minified or generated file: hand-written source does not have
/// 20 KB lines.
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

/// Set the admission budget, and the measured footprint above which builds wait, from the resolved
/// footprint ceiling in MiB (`0` keeps the default budget and no footprint gate). The resolve pass
/// calls this once before it fans out.
pub fn configure_admission_budget(footprint_limit_mb: u64) {
    admission::ADMISSION.set_budget(admission::budget_for_footprint_mb(footprint_limit_mb));
    admission::ADMISSION.set_footprint_ceiling(admission::admit_ceiling_for_footprint_mb(footprint_limit_mb));
}

/// Bytes of admission weight held by stack-graph builds in flight.
pub fn admission_in_use_bytes() -> u64 {
    u64::try_from(admission::ADMISSION.in_use()).unwrap_or(u64::MAX)
}

/// Resolve a single file's intra-file references via its stack graph. Returns `None` on any
/// failure, or when the file is too large or minified for the engine, so the dispatcher can fall
/// back to the tree-sitter `locals` engine. [`resolve_stackgraph_detailed`] says why.
pub fn resolve_stackgraph(lang: LangId, source: &[u8]) -> Option<FileResolvedRefs> {
    resolve_stackgraph_detailed(lang, source).ok()
}

/// [`resolve_stackgraph`], with the [`DegradedReason`] the file was given up on as the error.
pub fn resolve_stackgraph_detailed(lang: LangId, source: &[u8]) -> Result<FileResolvedRefs, DegradedReason> {
    resolve_stackgraph_diagnosed(lang, source).map_err(|failure| failure.reason)
}

/// [`resolve_stackgraph_detailed`], with the failure's [`StackgraphFailure::detail`] too. Nothing
/// is stored: the detail exists for the robustness sweep (`tests/tsg_sweep.rs`) and the debug log,
/// so default behaviour and the cache layout are unchanged.
pub fn resolve_stackgraph_diagnosed(lang: LangId, source: &[u8]) -> Result<FileResolvedRefs, StackgraphFailure> {
    let src = std::str::from_utf8(source).map_err(|e| StackgraphFailure {
        reason: DegradedReason::NonUtf8,
        detail: format!("source is not UTF-8: {e}"),
    })?;
    if skips_stackgraph(src) {
        admission::record(admission::Outcome::FallbackLarge);
        return Err(StackgraphFailure {
            reason: DegradedReason::NodeCap,
            detail: format!("source of {} bytes is too large or minified for the engine", source.len()),
        });
    }
    let engine = engine(lang).ok_or_else(|| StackgraphFailure {
        reason: DegradedReason::Unsupported,
        detail: format!("no stack-graph ruleset for {lang}"),
    })?;

    let intra = {
        let _permit = admission::ADMISSION.acquire(admission::weight_for(src.len()));
        resolve_intra(&engine, lang, src)
    };
    let (intra, tree) = match intra {
        Ok(built) => built,
        Err(mut failure) => {
            admission::record(admission::Outcome::FallbackBudget);
            if failure.reason == DegradedReason::Error
                && let Some(location) = first_syntax_error(lang, source)
            {
                failure.detail = format!("{}; first syntax error {location}", failure.detail);
            }
            tracing::debug!(lang, bytes = source.len(), error = %failure.detail, "stackgraph: intra-file resolution failed");
            return Err(failure);
        }
    };
    admission::record(admission::Outcome::Resolved);

    let mut out = FileResolvedRefs::new(lang);
    out.intra = intra;
    populate_from_tree(lang, source, tree.root_node(), &mut out);
    out.engine = Some(ResolveEngine::Stackgraph);
    Ok(out)
}

/// Where the first tree-sitter `ERROR` or `MISSING` node of `source` starts, as `line:column
/// (kind)` with 1-based numbers, or `None` when it parses cleanly. Runs only on the failure path.
fn first_syntax_error(lang: LangId, source: &[u8]) -> Option<String> {
    use crate::lang::{ParseOutcome, parse_with_default_timeout, with_parser};

    let Ok(ParseOutcome::Ok(tree)) = with_parser(lang, |p| parse_with_default_timeout(p, source)) else {
        return None;
    };
    let root = tree.root_node();
    if !root.has_error() {
        return None;
    }
    let mut node = root;
    loop {
        if node.is_error() || node.is_missing() {
            let at = node.start_position();
            let kind = if node.is_missing() { "missing" } else { "error" };
            return Some(format!("{}:{} ({kind} {})", at.row + 1, at.column + 1, node.kind()));
        }
        let mut cursor = node.walk();
        let next = node.children(&mut cursor).find(tree_sitter::Node::has_error)?;
        node = next;
    }
}

/// A failed stack-graph resolution: the reason the file degrades and the detail behind it.
#[derive(Debug)]
pub struct StackgraphFailure {
    /// The reason recorded for the file.
    pub reason: DegradedReason,
    /// Free text: the build or stitch error, the budget counters, or the first syntax error.
    pub detail: String,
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
    /// Set once the clock budget is seen spent, so later polls answer without reading the clock.
    timed_out: std::sync::atomic::AtomicBool,
}

/// The clock is read on one poll in this many: a poll comes once per executed statement, and reading
/// the clock each time cost more CPU than the statement.
const CLOCK_POLL_EVERY: usize = 64;

impl Deadline {
    fn start(limit: std::time::Duration) -> Self {
        Self {
            limit,
            start: std::time::Instant::now(),
            paths: std::sync::atomic::AtomicUsize::new(0),
            steps: std::sync::atomic::AtomicUsize::new(0),
            phases: std::sync::atomic::AtomicUsize::new(0),
            timed_out: std::sync::atomic::AtomicBool::new(false),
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
        let (seen, over_count) = if stitching {
            let seen = self.phases.fetch_add(1, Relaxed);
            (seen, seen > MAX_STITCH_PHASES)
        } else {
            let seen = self.steps.fetch_add(1, Relaxed);
            (seen, seen > MAX_STEPS)
        };
        over_count || self.paths.load(Relaxed) > MAX_PARTIAL_PATHS || self.clock_spent(seen)
    }

    /// True once the wall-clock budget is spent; reads the clock on one poll in [`CLOCK_POLL_EVERY`]
    /// (the first poll included) and remembers a spent budget.
    fn clock_spent(&self, poll: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.timed_out.load(Relaxed) {
            return true;
        }
        if !poll.is_multiple_of(CLOCK_POLL_EVERY) {
            return false;
        }
        let spent = self.start.elapsed() > self.limit;
        if spent {
            self.timed_out.store(true, Relaxed);
        }
        spent
    }

    /// Why a failed build or stitch gave up: a spent count cap is [`DegradedReason::NodeCap`], a
    /// spent clock [`DegradedReason::Timeout`], and neither is an engine [`DegradedReason::Error`].
    fn failure(&self, detail: String) -> StackgraphFailure {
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
        StackgraphFailure { reason, detail }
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
) -> Result<(Vec<ResolvedEdge>, tree_sitter::Tree), StackgraphFailure> {
    scratch::with_scratch(|scratch| stitch_file(engine, lang, src, scratch))
}

fn stitch_file(
    engine: &LangEngine,
    lang: LangId,
    src: &str,
    scratch: &mut scratch::Scratch,
) -> Result<(Vec<ResolvedEdge>, tree_sitter::Tree), StackgraphFailure> {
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

    let mut found: Vec<PartialPath> = Vec::new();
    ForwardPartialPathStitcher::find_all_complete_partial_paths(
        &mut DatabaseCandidates::new(graph, partials, db),
        references,
        stitcher_config(),
        &deadline,
        |g, _ps, path| {
            deadline.note_path();
            let (use_node, def_node) = (path.start_node, path.end_node);
            if g[def_node].is_definition() && g[def_node].is_in_file(file) && g[use_node].is_in_file(file) {
                found.push(path.clone());
            }
        },
    )
    .map_err(|_| {
        deadline.failure(format!(
            "find_all_complete_partial_paths cancelled ({})",
            deadline.summary()
        ))
    })?;

    // A path whose reference has another path that shadows it (an inner declaration over an outer
    // one, a local over a field) is not a binding: keep only the paths nothing shadows.
    found.sort_by_key(|path| path.start_node);
    let mut edges: Vec<ResolvedEdge> = Vec::new();
    let mut seen: ahash::AHashSet<(u32, u32, u32, u32)> = ahash::AHashSet::new();
    for group in found.chunk_by(|a, b| a.start_node == b.start_node) {
        for path in group {
            if group.iter().any(|other| other.shadows(partials, path)) {
                continue;
            }
            if let (Some((us, ue)), Some((ds, de))) =
                (span_bytes(graph, path.start_node), span_bytes(graph, path.end_node))
                && seen.insert((us, ue, ds, de))
            {
                edges.push(ResolvedEdge {
                    use_start: us,
                    use_end: ue,
                    def_start: ds,
                    def_end: de,
                });
            }
        }
    }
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
    if !populate_python_facts(lang, source, out) {
        extract_exports(lang, source, root, out);
        extract_imports(lang, source, root, out);
    }
    unbound::populate(lang, source, root, out);
}

/// Fill a Python file's imports, exports and star re-exports from ruff's parser when the build has
/// it and the file parses; `false` leaves the tree-sitter extraction to run.
#[cfg(feature = "code-intel-python")]
fn populate_python_facts(lang: LangId, source: &[u8], out: &mut FileResolvedRefs) -> bool {
    lang == "python" && crate::intel::python_facts::populate(source, out)
}

#[cfg(not(feature = "code-intel-python"))]
fn populate_python_facts(_lang: LangId, _source: &[u8], _out: &mut FileResolvedRefs) -> bool {
    false
}

/// The imports/exports extraction on its own: parses `source` itself instead of sharing the
/// stack-graph build's parse tree. The `ty` Python mode, which builds no stack graph, takes its
/// cross-file facts from it, and tests compare the shared-tree path against it; a parse or query
/// failure leaves `out` untouched.
pub(crate) fn populate_imports_exports(lang: LangId, source: &[u8], out: &mut FileResolvedRefs) {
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
    let storage_idx = query.capture_index_for_name("storage");

    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(&query, root, source);
    while let Some(m) = matches.next() {
        let Some(node) = m.captures().iter().find(|c| c.index == export_idx).map(|c| c.node) else {
            continue;
        };
        if is_file_private(m.captures(), storage_idx, source) {
            continue;
        }
        let Ok(name) = node.utf8_text(source) else { continue };
        out.exports.push(ExportEdge {
            name: name.to_string(),
            name_start: node.start_byte() as u32,
        });
    }
}

/// True when a match of an export query carries a `static` storage-class specifier (C) or a
/// `private` visibility modifier (Kotlin): a name only this file can see, which no other file
/// imports. `storage_idx` is the query's `@storage` capture.
fn is_file_private(captures: &[tree_sitter::QueryCapture<'_>], storage_idx: Option<u32>, source: &[u8]) -> bool {
    storage_idx.is_some_and(|idx| {
        captures
            .iter()
            .filter(|capture| capture.index == idx)
            .any(|capture| matches!(capture.node.utf8_text(source), Ok("static" | "private")))
    })
}

/// Extract import local-name bindings with a cached per-language tree-sitter query.
///
/// Each match yields one `ImportEdge` from three captures: `@local` (required) is the identifier
/// the import binds in this file, `@module` the module specifier, and `@imported` the name bound in
/// that module. A match without `@imported` imports the module itself (Python `import a.b`), so its
/// `imported` is `None`.
/// The module path of an import capture: a whole `import a.b.C` declaration (Scala's grammar gives the
/// path no node of its own) is cut down to `a.b.C`.
fn import_specifier(captured: &str) -> String {
    captured.strip_prefix("import ").unwrap_or(captured).trim().to_string()
}

fn extract_imports(lang: LangId, source: &[u8], root: tree_sitter::Node<'_>, out: &mut FileResolvedRefs) {
    use crate::intel::model::ImportEdge;
    use streaming_iterator::StreamingIterator;

    let Some(query) = import_query(lang) else { return };
    let local_idx = query.capture_index_for_name("local");
    let module_idx = query.capture_index_for_name("module");
    if local_idx.is_none() && module_idx.is_none() {
        return;
    }
    let imported_idx = query.capture_index_for_name("imported");

    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(&query, root, source);
    while let Some(m) = matches.next() {
        let node_of = |idx: Option<u32>| {
            idx.and_then(|idx| m.captures().iter().find(|c| c.index == idx))
                .map(|c| c.node)
        };
        let text_of = |idx: Option<u32>| node_of(idx).and_then(|node| node.utf8_text(source).ok());
        // An import that binds no name (`#include "x.h"`) has a `@module` and no `@local`: a file
        // edge for the import graph, anchored at the specifier.
        let Some(local_idx) = local_idx else {
            if let (Some(module_node), Some(specifier)) = (node_of(module_idx), text_of(module_idx)) {
                out.imports.push(ImportEdge {
                    local: String::new(),
                    specifier: specifier.to_string(),
                    imported: None,
                    is_type: false,
                    local_start: module_node.start_byte() as u32,
                    module_only: true,
                });
            }
            continue;
        };
        let Some(local_node) = node_of(Some(local_idx)) else {
            continue;
        };
        let Ok(local) = local_node.utf8_text(source) else {
            continue;
        };
        out.imports.push(ImportEdge {
            local: local.to_string(),
            specifier: import_specifier(text_of(module_idx).unwrap_or("")),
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

/// A Kotlin import binds the last segment of its path, or its alias; a wildcard import binds nothing.
const KOTLIN_IMPORTS: &str = "\
(import_header (identifier (simple_identifier) @local @imported .) @module .)\n\
(import_header (identifier (simple_identifier) @imported .) @module (import_alias (type_identifier) @local))";

/// A C# `using` binds a name only as an alias (`using Foo = A.B.Foo;`): the alias, anchored where the
/// rules define it, imports the last segment of the path after it. A `using` of a namespace binds none.
const CSHARP_IMPORTS: &str = "\
(using_directive name: (identifier) @local . (qualified_name name: (identifier) @imported) @module)\n\
(using_directive name: (identifier) @local . (identifier) @imported @module)";

/// A Scala `import a.b.C` binds its last segment. A wildcard (`a.b._`), a selector group
/// (`a.b.{C, D}`) and an import with a rename bind no single name here, so the path must be the last
/// child of the declaration.
const SCALA_IMPORTS: &str = "\
(import_declaration (identifier) @local @imported .) @module";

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
        "c" | "cpp" => "(preproc_include path: (string_literal (string_content) @module))",
        "kotlin" => KOTLIN_IMPORTS,
        "csharp" => CSHARP_IMPORTS,
        "scala" => SCALA_IMPORTS,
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

/// The names a C file declares at file scope that another file can use: functions and variables
/// without `static` (prototypes included, as a header declares what a source file defines), typedef
/// names, and macros. `@storage` collects the storage-class specifiers, which `extract_exports`
/// reads to leave a `static` name out. A declaration inside `#if` is not listed.
const C_EXPORTS: &str = "\
(translation_unit (function_definition (storage_class_specifier)* @storage \
    declarator: (function_declarator declarator: (identifier) @export)))\n\
(translation_unit (function_definition (storage_class_specifier)* @storage \
    declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @export))))\n\
(translation_unit (declaration (storage_class_specifier)* @storage \
    declarator: (function_declarator declarator: (identifier) @export)))\n\
(translation_unit (declaration (storage_class_specifier)* @storage declarator: (identifier) @export))\n\
(translation_unit (declaration (storage_class_specifier)* @storage \
    declarator: (pointer_declarator declarator: (identifier) @export)))\n\
(translation_unit (declaration (storage_class_specifier)* @storage \
    declarator: (array_declarator declarator: (identifier) @export)))\n\
(translation_unit (declaration (storage_class_specifier)* @storage \
    declarator: (init_declarator declarator: (identifier) @export)))\n\
(translation_unit (type_definition declarator: (type_identifier) @export))\n\
(translation_unit (preproc_def name: (identifier) @export))\n\
(translation_unit (preproc_function_def name: (identifier) @export))";

/// What a C++ file declares at file scope beyond [`C_EXPORTS`]: classes, structs, unions and enums
/// written with a body, namespaces, aliases, and the same under a `template`. A name inside a
/// namespace is not listed.
const CPP_EXPORTS: &str = "\
(translation_unit [\n\
    (class_specifier name: (type_identifier) @export body: (_))\n\
    (struct_specifier name: (type_identifier) @export body: (_))\n\
    (union_specifier name: (type_identifier) @export body: (_))\n\
    (enum_specifier name: (type_identifier) @export body: (_))\n\
    (declaration type: (class_specifier name: (type_identifier) @export body: (_)))\n\
    (declaration type: (struct_specifier name: (type_identifier) @export body: (_)))\n\
    (declaration type: (union_specifier name: (type_identifier) @export body: (_)))\n\
    (declaration type: (enum_specifier name: (type_identifier) @export body: (_)))\n\
    (namespace_definition name: (namespace_identifier) @export)\n\
    (alias_declaration name: (type_identifier) @export)\n\
    (template_declaration (class_specifier name: (type_identifier) @export body: (_)))\n\
    (template_declaration (struct_specifier name: (type_identifier) @export body: (_)))\n\
    (template_declaration \
        (function_definition (storage_class_specifier)* @storage \
            declarator: (function_declarator declarator: (identifier) @export)))])";
/// The names a Kotlin file declares at the top level that another file can use: classes, objects,
/// functions, properties and type aliases without `private`. `@storage` collects the visibility
/// modifiers, which `extract_exports` reads to leave a `private` name out.
const KOTLIN_EXPORTS: &str = "\
(source_file (class_declaration (modifiers (visibility_modifier) @storage)? (type_identifier) @export))\n\
(source_file (object_declaration (modifiers (visibility_modifier) @storage)? (type_identifier) @export))\n\
(source_file (type_alias (modifiers (visibility_modifier) @storage)? (type_identifier) @export))\n\
(source_file (function_declaration (modifiers (visibility_modifier) @storage)? (simple_identifier) @export))\n\
(source_file (property_declaration (modifiers (visibility_modifier) @storage)? \
    (variable_declaration (simple_identifier) @export)))";

/// The types a Scala file declares at the top level, beside or after its `package` clause, that
/// another file can import.
const SCALA_EXPORTS: &str = "\
(compilation_unit [\n\
    (class_definition name: (identifier) @export)\n\
    (object_definition name: (identifier) @export)\n\
    (trait_definition name: (identifier) @export)\n\
    (enum_definition name: (identifier) @export)])";

fn build_export_query(lang: LangId) -> Option<Arc<tree_sitter::Query>> {
    let cpp_exports = format!("{C_EXPORTS}\n{CPP_EXPORTS}");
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
        "csharp" => {
            "(compilation_unit [\n\
                (class_declaration name: (identifier) @export)\n\
                (struct_declaration name: (identifier) @export)\n\
                (interface_declaration name: (identifier) @export)\n\
                (record_declaration name: (identifier) @export)\n\
                (enum_declaration name: (identifier) @export)])\n\
             (namespace_declaration (declaration_list [\n\
                (class_declaration name: (identifier) @export)\n\
                (struct_declaration name: (identifier) @export)\n\
                (interface_declaration name: (identifier) @export)\n\
                (record_declaration name: (identifier) @export)\n\
                (enum_declaration name: (identifier) @export)]))"
        }
        "c" => C_EXPORTS,
        "cpp" => cpp_exports.as_str(),
        "kotlin" => KOTLIN_EXPORTS,
        "scala" => SCALA_EXPORTS,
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
#[path = "stackgraph_tests.rs"]
mod tests;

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

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_fixture_tests.rs"]
mod fixture_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_unbound_tests.rs"]
mod unbound_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_go_tests.rs"]
mod go_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_rust_tests.rs"]
mod rust_tests;

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_script_facts_tests.rs"]
mod script_facts_tests;
