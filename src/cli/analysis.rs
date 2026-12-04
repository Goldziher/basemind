//! `basemind code` analysis commands: reports with no verb tool, answered by the daemon by name
//! through `src/mcp/cli_only.rs` (ADR-0018, ADR-0039 rule 4). [`AnalysisCmd`] is flattened into
//! [`super::code::CodeCmd`], so each command is `basemind code <name>`.

use clap::Subcommand;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use super::analysis_migration::{self, MigrationCmd};
use super::context::CliContext;

#[path = "analysis_change.rs"]
mod change;
#[path = "analysis_context.rs"]
mod context;
#[path = "analysis_contracts.rs"]
mod contracts;
#[path = "analysis_cycles.rs"]
mod cycles;
#[path = "analysis_deadcode.rs"]
mod deadcode;
#[path = "analysis_explain.rs"]
mod explain;
#[path = "analysis_impact.rs"]
mod impact;
#[path = "analysis_path.rs"]
mod path;
#[path = "analysis_reach.rs"]
mod reach;

#[derive(Subcommand, Debug)]
pub enum AnalysisCmd {
    /// Files that depend on a file, on a symbol's definitions, or on a change, through the
    /// file-level import graph (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_IMPACT)]
    Impact(impact::ImpactArgs),
    /// Import cycles, smallest first, each with an import chain that closes it; or whether a new
    /// import would close one (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_CYCLES)]
    Cycles(cycles::CyclesArgs),
    /// One briefing on a symbol, a file, or the definition at `path:line`: definition, callers,
    /// callees, importers and history, or outline, imports, importers, hotspot and owners (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_EXPLAIN)]
    Explain(explain::ExplainArgs),
    /// The working set for a task under a token budget: the best matches of a search with their
    /// callers and callees, full bodies for the top ones, signatures and pointers for the rest
    /// (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_CONTEXT)]
    Context(context::ContextArgs),
    /// Files no entry point reaches, symbols nothing else names and imports that resolve to
    /// nothing, each with a confidence tier and its reason (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_DEADCODE)]
    Deadcode(deadcode::DeadcodeArgs),
    /// What deleting a symbol would break: proven callers in production code, tests and other
    /// roots, and name-only sites reported as unverified (CLI only, writes nothing).
    #[command(after_long_help = crate::cli::help_code::CODE_SAFE_DELETE)]
    SafeDelete(change::SafeDeleteArgs),
    /// The edit list of a rename, from the definitions and proven call sites; never applied (CLI
    /// only).
    #[command(after_long_help = crate::cli::help_code::CODE_RENAME_PLAN)]
    RenamePlan(change::RenamePlanArgs),
    /// What giving a symbol a new signature would break: proven callers, and name-only sites as
    /// unverified (CLI only, writes nothing).
    #[command(after_long_help = crate::cli::help_code::CODE_SIGNATURE_CHECK)]
    SignatureCheck(change::SignatureCheckArgs),
    /// Test files that reach a file, a symbol or a change through imports and call sites, each with
    /// the grade of its weakest edge and a command that runs it (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_TESTS)]
    Tests(reach::TestsArgs),
    /// Symbols no test file reaches through the import graph, most imported first (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_UNTESTED)]
    Untested(reach::UntestedArgs),
    /// The gRPC services the `.proto` files declare and the generated-stub clients that call them, and
    /// the message topics code produces to and consumes from, linked by contract id; `--check` lists
    /// the orphans (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_CONTRACTS)]
    Contracts(contracts::ContractsArgs),
    /// The shortest call routes from one definition to another over proven edges, each edge graded;
    /// when there is none, the unfollowed calls where the chain dies (CLI only).
    #[command(after_long_help = crate::cli::help_code::CODE_PATH)]
    Path(path::PathArgs),
    /// Track a migration away from old forms (`check`).
    #[command(subcommand)]
    Migration(MigrationCmd),
}

/// A check run on a command's result after it is printed, which may fail the process.
pub(super) type Gate = Box<dyn Fn(&CallToolResult) -> anyhow::Result<()>>;

/// Run an analysis command, returning its tool name and result for `code::run` to render.
pub(super) async fn call(tools: &CliContext, cmd: AnalysisCmd) -> (&'static str, Result<CallToolResult, McpError>) {
    match cmd {
        AnalysisCmd::Impact(args) => ("code_impact", impact::call(tools, args).await),
        AnalysisCmd::Cycles(args) => ("code_cycles", cycles::call(tools, args).await),
        AnalysisCmd::Explain(args) => ("code_explain", explain::call(tools, args).await),
        AnalysisCmd::Context(args) => ("code_context", context::call(tools, args).await),
        AnalysisCmd::Path(args) => ("code_path", path::call(tools, args).await),
        AnalysisCmd::Deadcode(args) => (deadcode::TOOL, deadcode::call(tools, args).await),
        AnalysisCmd::SafeDelete(args) => (change::SAFE_DELETE, change::safe_delete(tools, args).await),
        AnalysisCmd::RenamePlan(args) => (change::RENAME_PLAN, change::rename_plan(tools, args).await),
        AnalysisCmd::SignatureCheck(args) => (change::SIGNATURE_CHECK, change::signature_check(tools, args).await),
        AnalysisCmd::Tests(args) => ("code_tests", reach::call_tests(tools, args).await),
        AnalysisCmd::Untested(args) => ("code_untested", reach::call_untested(tools, args).await),
        AnalysisCmd::Contracts(args) => (contracts::TOOL, contracts::call(tools, args).await),
        AnalysisCmd::Migration(cmd) => analysis_migration::call(tools, cmd).await,
    }
}

/// The exit check `code::run` applies after printing `cmd`'s result, if it has one.
pub(super) fn gate(cmd: &AnalysisCmd) -> Option<Gate> {
    match cmd {
        AnalysisCmd::Migration(cmd) => analysis_migration::gate(cmd),
        AnalysisCmd::Contracts(args) if args.check => Some(Box::new(contracts::fail_on_finding)),
        AnalysisCmd::Deadcode(args) if args.fail_on_dead_code => Some(if args.tier.is_some() {
            Box::new(deadcode::fail_on_listed)
        } else {
            Box::new(deadcode::fail_on_high)
        }),
        AnalysisCmd::Cycles(args) if args.fail_on_cycle => Some(if args.strict {
            Box::new(cycles::fail_on_any_cycle)
        } else {
            Box::new(cycles::fail_on_cycle)
        }),
        AnalysisCmd::Impact(args) => args.fail_above.map(impact::fail_above),
        AnalysisCmd::Cycles(_)
        | AnalysisCmd::Deadcode(_)
        | AnalysisCmd::Explain(_)
        | AnalysisCmd::Context(_)
        | AnalysisCmd::SafeDelete(_)
        | AnalysisCmd::RenamePlan(_)
        | AnalysisCmd::SignatureCheck(_)
        | AnalysisCmd::Tests(_)
        | AnalysisCmd::Untested(_)
        | AnalysisCmd::Contracts(_)
        | AnalysisCmd::Path(_) => None,
    }
}
