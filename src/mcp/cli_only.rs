//! The CLI-only commands a CLI session answers by name, off `tools/list` (ADR-0018, ADR-0039 rule
//! 4): the [`CLI_ONLY`] table and [`BasemindServer::cli_only_call`], which dispatches each to its
//! handler. A new CLI-only daemon op adds its name to the table and one match arm.

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, JsonObject};
use serde::de::DeserializeOwned;

use super::BasemindServer;
use crate::engine::Workspace;
use crate::engine::types::change::{RenamePlanParams, SafeDeleteParams, SignatureCheckParams};
use crate::engine::types::contracts::ContractsParams;
use crate::engine::types::deadcode::DeadcodeParams;
use crate::engine::types::explain::ExplainParams;
use crate::engine::types::git::{CochangeParams, FindCommitsByPathParams, HotFilesParams, HotspotsParams};
use crate::engine::types::graph::{CyclesParams, ImpactParams};
use crate::engine::types::memory::{MemoryClearParams, MemoryDeleteParams, MemoryExportParams, MemoryImportParams};
use crate::engine::types::migration::MigrationCheckParams;
use crate::engine::types::overview::OverviewParams;
use crate::engine::types::path::PathParams;
use crate::engine::types::search::GetChunkParams;
use crate::engine::types::symbol_diff::SymbolDiffParams;
use crate::engine::types::task_context::TaskContextParams;
use crate::engine::types::tests_reach::UntestedParams;

/// The CLI-only commands (`git churn`, `git by-path`, `git cochange`, `git symbol-diff`, `code chunk`, `memory delete|clear|export|import`, and the
/// analyses of ADR-0047 such as `code impact`, `code cycles`, `code explain`, `code path`, `code tests`, `code untested` and `overview`), which ADR-0018 keeps
/// off the agent surface. A CLI session ([`BasemindServer::for_cli`]) answers them by name,
/// off `tools/list`; any other session answers them as unknown tools.
pub(super) const CLI_ONLY: &[&str] = &[
    "git_churn",
    "git_by_path",
    "code_chunk",
    "memory_delete",
    "memory_clear",
    "memory_export",
    "memory_import",
    "code_impact",
    "code_cycles",
    "overview",
    "git_hotspots",
    "git_symbol_diff",
    "git_cochange",
    "code_migration_check",
    "code_explain",
    "code_deadcode",
    "code_safe_delete",
    "code_rename_plan",
    "code_signature_check",
    "code_context",
    "code_tests",
    "code_untested",
    "code_contracts",
    "code_path",
];

/// `arguments` as the command's params; a mismatch is a usage error, as a verb tool's is.
fn params<P: DeserializeOwned>(name: &str, arguments: Option<JsonObject>) -> Result<P, McpError> {
    serde_json::from_value(serde_json::Value::Object(arguments.unwrap_or_default()))
        .map_err(|error| McpError::invalid_params(format!("`{name}`: {error}"), None))
}

impl BasemindServer {
    /// Answer `name`, one of [`CLI_ONLY`], for a CLI session. Any other session never gets here: the
    /// router answers it as an unknown tool.
    pub(super) async fn cli_only_call(
        &self,
        name: &str,
        arguments: Option<JsonObject>,
    ) -> Result<CallToolResult, McpError> {
        debug_assert!(self.cli && CLI_ONLY.contains(&name));
        match name {
            "git_churn" => match params::<HotFilesParams>(name, arguments) {
                Ok(p) => self.cli_op("git_churn", p, Workspace::git_churn).await,
                Err(error) => Err(error),
            },
            "git_by_path" => match params::<FindCommitsByPathParams>(name, arguments) {
                Ok(p) => self.cli_op("git_by_path", p, Workspace::git_by_path).await,
                Err(error) => Err(error),
            },
            "code_chunk" => match params::<GetChunkParams>(name, arguments) {
                Ok(p) => self.code_chunk_call(p).await,
                Err(error) => Err(error),
            },
            "memory_delete" => match params::<MemoryDeleteParams>(name, arguments) {
                Ok(p) => self.memory_delete_call(p).await,
                Err(error) => Err(error),
            },
            "memory_clear" => match params::<MemoryClearParams>(name, arguments) {
                Ok(p) => self.memory_clear_call(p).await,
                Err(error) => Err(error),
            },
            "memory_export" => match params::<MemoryExportParams>(name, arguments) {
                Ok(p) => self.cli_op("memory_export", p, Workspace::memory_export).await,
                Err(error) => Err(error),
            },
            "memory_import" => match params::<MemoryImportParams>(name, arguments) {
                Ok(p) => self.cli_op("memory_import", p, Workspace::memory_import).await,
                Err(error) => Err(error),
            },
            "code_impact" => match params::<ImpactParams>(name, arguments) {
                Ok(p) => self.cli_op("code_impact", p, Workspace::code_impact).await,
                Err(error) => Err(error),
            },
            "code_cycles" => match params::<CyclesParams>(name, arguments) {
                Ok(p) => self.cli_op("code_cycles", p, Workspace::code_cycles).await,
                Err(error) => Err(error),
            },
            "overview" => match params::<OverviewParams>(name, arguments) {
                Ok(p) => self.cli_op("overview", p, Workspace::overview).await,
                Err(error) => Err(error),
            },
            "git_hotspots" => match params::<HotspotsParams>(name, arguments) {
                Ok(p) => self.cli_op("git_hotspots", p, Workspace::git_hotspots).await,
                Err(error) => Err(error),
            },
            "git_symbol_diff" => match params::<SymbolDiffParams>(name, arguments) {
                Ok(p) => self.cli_op("git_symbol_diff", p, Workspace::symbol_diff).await,
                Err(error) => Err(error),
            },
            "git_cochange" => match params::<CochangeParams>(name, arguments) {
                Ok(p) => self.cli_op("git_cochange", p, Workspace::git_cochange).await,
                Err(error) => Err(error),
            },
            "code_migration_check" => match params::<MigrationCheckParams>(name, arguments) {
                Ok(p) => {
                    self.cli_op("code_migration_check", p, Workspace::code_migration_check)
                        .await
                }
                Err(error) => Err(error),
            },
            "code_explain" => match params::<ExplainParams>(name, arguments) {
                Ok(p) => self.cli_op("code_explain", p, Workspace::code_explain).await,
                Err(error) => Err(error),
            },
            "code_tests" => match params::<ImpactParams>(name, arguments) {
                Ok(p) => self.cli_op("code_tests", p, Workspace::code_tests).await,
                Err(error) => Err(error),
            },
            "code_untested" => match params::<UntestedParams>(name, arguments) {
                Ok(p) => self.cli_op("code_untested", p, Workspace::code_untested).await,
                Err(error) => Err(error),
            },
            "code_contracts" => match params::<ContractsParams>(name, arguments) {
                Ok(p) => self.cli_op("code_contracts", p, Workspace::code_contracts).await,
                Err(error) => Err(error),
            },
            "code_deadcode" => match params::<DeadcodeParams>(name, arguments) {
                Ok(p) => self.cli_op("code_deadcode", p, Workspace::code_deadcode).await,
                Err(error) => Err(error),
            },
            "code_safe_delete" => match params::<SafeDeleteParams>(name, arguments) {
                Ok(p) => self.cli_op("code_safe_delete", p, Workspace::code_safe_delete).await,
                Err(error) => Err(error),
            },
            "code_rename_plan" => match params::<RenamePlanParams>(name, arguments) {
                Ok(p) => self.cli_op("code_rename_plan", p, Workspace::code_rename_plan).await,
                Err(error) => Err(error),
            },
            "code_signature_check" => match params::<SignatureCheckParams>(name, arguments) {
                Ok(p) => {
                    self.cli_op("code_signature_check", p, Workspace::code_signature_check)
                        .await
                }
                Err(error) => Err(error),
            },
            "code_context" => match params::<TaskContextParams>(name, arguments) {
                Ok(p) => self.cli_op("code_context", p, Workspace::task_context).await,
                Err(error) => Err(error),
            },
            "code_path" => match params::<PathParams>(name, arguments) {
                Ok(p) => self.cli_op("code_path", p, Workspace::code_path).await,
                Err(error) => Err(error),
            },
            _ => Err(McpError::invalid_params(
                format!("`{name}` is not a CLI-only command"),
                None,
            )),
        }
    }
}
