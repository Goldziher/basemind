//! `basemind code context <task>` (#681): the working set for a task, packed under a token budget.
//! Engine op: `Workspace::task_context`.

use clap::Args;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use crate::engine::Workspace;
use crate::engine::types::task_context::TaskContextParams;

use super::super::context::CliContext;

#[derive(Args, Debug)]
pub struct ContextArgs {
    /// The task, in plain words: what the code to find does or what is to be changed.
    #[arg(required_unless_present = "symbol")]
    task: Option<String>,
    /// Seed the pack with the definitions of this exact name instead of searching, so a caller who
    /// knows the entry point skips the search step.
    #[arg(long)]
    symbol: Option<String>,
    /// Narrow the search for seeds to a path prefix, or a glob when it has `*`, e.g. `src/`.
    #[arg(long)]
    path: Option<String>,
    /// Token budget of the whole pack (default 6000).
    #[arg(long)]
    token_budget: Option<u32>,
    /// Report what the pack would cost and the fidelity each item would get, reading no source.
    #[arg(long)]
    estimate: bool,
    /// The `etag` of a pack already held; an unchanged pack is answered `unchanged` with no items.
    #[arg(long)]
    if_none_match: Option<String>,
}

pub(super) async fn call(tools: &CliContext, args: ContextArgs) -> Result<CallToolResult, McpError> {
    let p = TaskContextParams {
        task: args.task.unwrap_or_default(),
        symbol: args.symbol,
        path: args.path,
        token_budget: args.token_budget,
        estimate: args.estimate,
        if_none_match: args.if_none_match,
    };
    tools
        .call("code_context", p, async |s, p| {
            s.cli_op("code_context", p, Workspace::task_context).await
        })
        .await
}
