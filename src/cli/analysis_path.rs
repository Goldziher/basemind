//! `basemind code path <from> <to>` (#687): the shortest call routes from one definition to
//! another over proven edges, each edge graded, or why there is none. Engine op:
//! `Workspace::code_path`.

use clap::Args;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use crate::engine::Workspace;
use crate::engine::types::path::PathParams;

use super::super::context::CliContext;
use super::explain::normalized;

#[derive(Args, Debug)]
pub struct PathArgs {
    /// The definition the route starts at: a symbol name (`name`, `Type::name`) or `path:line`.
    from: String,
    /// The definition the route ends at, spelled as `from`.
    to: String,
    /// Routes to list, 1 to 10 (default 3): up to this many of the shortest length.
    #[arg(long)]
    routes: Option<u32>,
    /// Calls a route may have at most, 1 to 12 (default 6).
    #[arg(long)]
    max_depth: Option<u32>,
}

pub(super) async fn call(tools: &CliContext, args: PathArgs) -> Result<CallToolResult, McpError> {
    let p = PathParams {
        from: normalized(tools.root(), &args.from),
        to: normalized(tools.root(), &args.to),
        routes: args.routes,
        max_depth: args.max_depth,
    };
    tools
        .call("code_path", p, async |s, p| {
            s.cli_op("code_path", p, Workspace::code_path).await
        })
        .await
}
