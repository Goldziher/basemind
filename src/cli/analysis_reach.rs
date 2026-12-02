//! `basemind code tests <target>` and `basemind code untested`: the test files that reach a file, a
//! symbol or a change, each with the grade of its weakest edge and a command that runs it; and the
//! symbols no test file reaches, most imported first. Engine ops: `Workspace::code_tests` and
//! `Workspace::code_untested`.

use clap::Args;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use crate::engine::Workspace;
use crate::engine::types::graph::ImpactParams;
use crate::engine::types::tests_reach::UntestedParams;

use super::super::context::CliContext;
use super::super::resolve_path;
use super::impact::file_target;

#[derive(Args, Debug)]
pub struct TestsArgs {
    /// A file (`path` or `path:line`) or a symbol name. A target naming an existing file, or holding
    /// a `/`, is a file; anything else is a symbol.
    #[arg(conflicts_with_all = ["symbol", "diff", "changed"])]
    target: Option<String>,
    /// The target is this symbol, whatever files exist.
    #[arg(long, conflicts_with_all = ["diff", "changed"])]
    symbol: Option<String>,
    /// The files a change touches: a revision's merge base with `HEAD` diffed against the working
    /// tree, `A..B` or `A...B`.
    #[arg(long, conflicts_with = "changed")]
    diff: Option<String>,
    /// The uncommitted changes: `--diff HEAD`.
    #[arg(long)]
    changed: bool,
    /// Importer and caller levels to walk, 1 to 5 (default 5).
    #[arg(long)]
    depth: Option<u8>,
}

#[derive(Args, Debug)]
pub struct UntestedArgs {
    /// Only symbols in a file at this path or under this directory.
    #[arg(long)]
    path: Option<String>,
    /// Symbols listed (default 100, at most 10000); the counts cover the rest.
    #[arg(long)]
    limit: Option<u32>,
}

pub(super) async fn call_tests(tools: &CliContext, args: TestsArgs) -> Result<CallToolResult, McpError> {
    let mut p = ImpactParams {
        symbol: args.symbol,
        diff: if args.changed {
            Some("HEAD".to_string())
        } else {
            args.diff
        },
        depth: args.depth,
        ..ImpactParams::default()
    };
    if let Some(target) = args.target {
        match file_target(tools.root(), &target) {
            Some(path) => p.path = Some(path),
            None => p.symbol = Some(target),
        }
    }
    tools
        .call("code_tests", p, async |s, p| {
            s.cli_op("code_tests", p, Workspace::code_tests).await
        })
        .await
}

pub(super) async fn call_untested(tools: &CliContext, args: UntestedArgs) -> Result<CallToolResult, McpError> {
    let p = UntestedParams {
        path: args.path.map(|path| resolve_path(tools, &path).to_string()),
        limit: args.limit,
    };
    tools
        .call("code_untested", p, async |s, p| {
            s.cli_op("code_untested", p, Workspace::code_untested).await
        })
        .await
}
