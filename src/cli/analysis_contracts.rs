//! `basemind code contracts` (#685): gRPC providers and message topics linked to their consumers by
//! contract id, and with `--check` the orphans. Engine op: `Workspace::code_contracts`, answered by the daemon by name
//! as `code_contracts`.

use clap::Args;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use crate::engine::Workspace;
use crate::engine::types::contracts::ContractsParams;

use super::super::context::CliContext;
use super::super::exit::{CliExit, ERROR};
use super::super::resolve_path;

/// The CLI-only command name the daemon answers.
pub(super) const TOOL: &str = "code_contracts";

#[derive(Args, Debug)]
pub struct ContractsArgs {
    /// List only the findings (providers with no consumer, consumers with no provider, ambiguous
    /// matches) and exit 1 when there is one, for CI.
    #[arg(long)]
    pub(super) check: bool,
    /// Only contracts with a provider or a consumer in a file at this path or under this directory.
    #[arg(long)]
    path: Option<String>,
    /// Findings listed per kind (default 100, at most 10000); the counts cover the rest.
    #[arg(long)]
    limit: Option<u32>,
}

pub(super) async fn call(tools: &CliContext, args: ContractsArgs) -> Result<CallToolResult, McpError> {
    let p = ContractsParams {
        check: args.check.then_some(true),
        path: args.path.map(|path| resolve_path(tools, &path).to_string()),
        limit: args.limit,
    };
    tools
        .call(TOOL, p, async |s, p| {
            s.cli_op("code_contracts", p, Workspace::code_contracts).await
        })
        .await
}

/// `--check`: exit 1 when the report counts an orphan or an ambiguous match, for gRPC or topics.
pub(super) fn fail_on_finding(result: &CallToolResult) -> anyhow::Result<()> {
    let report = super::super::render::result_to_value(result)?;
    let count = |kind: &str| report["counts"][kind].as_u64().unwrap_or(0);
    let (providers, consumers, ambiguous) = (count("orphan_providers"), count("orphan_consumers"), count("ambiguous"));
    let (producers, readers, wildcards) = (
        count("orphan_topic_producers"),
        count("orphan_topic_consumers"),
        count("ambiguous_topics"),
    );
    if providers + consumers + ambiguous + producers + readers + wildcards == 0 {
        return Ok(());
    }
    Err(CliExit::with_code(
        ERROR,
        format!(
            "contracts: {providers} provider(s) with no consumer, {consumers} consumer(s) with no provider, \
             {ambiguous} ambiguous call(s), {producers} topic(s) with no consumer, {readers} topic(s) with no \
             producer, {wildcards} wildcard subscription(s)"
        ),
    ))
}
