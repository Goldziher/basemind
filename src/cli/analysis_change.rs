//! `basemind code safe-delete`, `basemind code rename-plan` and `basemind code signature-check`: read-only checks of what a change
//! to a symbol breaks. Engine ops: `Workspace::code_safe_delete` and `Workspace::code_rename_plan`,
//! answered by the daemon by name as `code_safe_delete` and `code_rename_plan`. Nothing is written.

use clap::Args;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use crate::engine::Workspace;
use crate::engine::types::change::{RenamePlanParams, SafeDeleteParams, SignatureCheckParams};

use super::super::context::CliContext;

/// The CLI-only command name of `code safe-delete`.
pub(super) const SAFE_DELETE: &str = "code_safe_delete";
/// The CLI-only command name of `code rename-plan`.
pub(super) const RENAME_PLAN: &str = "code_rename_plan";

#[derive(Args, Debug)]
pub struct SafeDeleteArgs {
    /// The symbol name; every indexed definition of it is checked.
    symbol: String,
}

/// The CLI-only command name of `code signature-check`.
pub(super) const SIGNATURE_CHECK: &str = "code_signature_check";

#[derive(Args, Debug)]
pub struct SignatureCheckArgs {
    /// The symbol name; every indexed definition of it is compared with the new signature.
    symbol: String,
    /// The signature it would take, as written at its definition.
    new_signature: String,
}

#[derive(Args, Debug)]
pub struct RenamePlanArgs {
    /// The symbol name to rename.
    symbol: String,
    /// The name it would take.
    new_name: String,
}

pub(super) async fn safe_delete(tools: &CliContext, args: SafeDeleteArgs) -> Result<CallToolResult, McpError> {
    let p = SafeDeleteParams { symbol: args.symbol };
    tools
        .call(SAFE_DELETE, p, async |s, p| {
            s.cli_op(SAFE_DELETE, p, Workspace::code_safe_delete).await
        })
        .await
}

pub(super) async fn rename_plan(tools: &CliContext, args: RenamePlanArgs) -> Result<CallToolResult, McpError> {
    let p = RenamePlanParams {
        symbol: args.symbol,
        new_name: args.new_name,
    };
    tools
        .call(RENAME_PLAN, p, async |s, p| {
            s.cli_op(RENAME_PLAN, p, Workspace::code_rename_plan).await
        })
        .await
}

pub(super) async fn signature_check(tools: &CliContext, args: SignatureCheckArgs) -> Result<CallToolResult, McpError> {
    let p = SignatureCheckParams {
        symbol: args.symbol,
        new_signature: args.new_signature,
    };
    tools
        .call(SIGNATURE_CHECK, p, async |s, p| {
            s.cli_op(SIGNATURE_CHECK, p, Workspace::code_signature_check).await
        })
        .await
}
