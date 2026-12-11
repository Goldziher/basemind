//! The memory and document verb tools of `BasemindServer`: `memory_save`, `memory_search` and
//! `docs_search` (ADR-0018).
//!
//! All three are registered in every build. The `memory` gate is enforced in the engine op
//! (`engine/ops/memory.rs`), so a binary without it answers "rebuild with `--features memory`"
//! instead of hiding the tool. `docs_search` answers in every build too: a binary without the
//! `documents` tier ranks the stored chunks by keyword (`engine/ops/docs_search_keyword.rs`) and
//! says so in the answer's notice. See `tools.rs` for the shim contract.

use rmcp::ErrorData as McpError;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::tool;

use super::BasemindServer;
use super::strict::Strict;
use super::tools::READ_CANCEL;
use super::types_tools::{DocsSearchParams, MemorySaveParams, MemorySearchToolParams};
use crate::engine::types::memory::{MemoryClearParams, MemoryDeleteParams};

#[rmcp::tool_router(vis = "pub(super)", router = "tool_router_memory")]
impl BasemindServer {
    #[tool(
        title = "Search documents",
        description = "Use to find where a topic is discussed in the repository's documents \
        (markdown, PDFs, Office, HTML, email, notebooks) instead of opening them. Ranks passages \
        by meaning and words after the filters, citing path, pages, section and lines. Code: \
        `code_grep`/`code_search`. \
        Example: {\"query\":\"how releases are versioned\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn docs_search(
        &self,
        Parameters(args): Parameters<Strict<DocsSearchParams>>,
        ctx: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        READ_CANCEL
            .scope(ctx.ct, self.answer(args, |p| self.docs_search_call(p)))
            .await
    }

    #[tool(
        title = "Save a note",
        description = "Use to remember a decision, convention or finding for later sessions and \
        other agents. Replaces an existing `key`. Notes are plain text on local disk: never \
        save secrets. \
        Example: {\"key\":\"decision/auth-tokens\",\"value\":\"Tokens rotate every 24h.\",\"tags\":[\"auth\"]}",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn memory_save(
        &self,
        Parameters(args): Parameters<Strict<MemorySaveParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.memory_save_call(p)).await
    }

    #[tool(
        title = "Recall notes",
        description = "Use to recall notes saved with `memory_save`: `query` searches by meaning (by \
        words when no model loads), `key` reads one, `prefix` lists by key prefix, no arguments lists \
        all. Lists show 200 characters of a value; `key` reads it whole. \
        Example: {\"query\":\"token rotation\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn memory_search(
        &self,
        Parameters(args): Parameters<Strict<MemorySearchToolParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.memory_search_call(p)).await
    }
}

impl BasemindServer {
    /// Body of the `docs_search` tool, shared with `basemind docs search`.
    pub(crate) async fn docs_search_call(&self, p: DocsSearchParams) -> Result<CallToolResult, McpError> {
        self.op_cancellable(p).await
    }

    /// Body of the `memory_save` tool, shared with `basemind memory put`.
    pub(crate) async fn memory_save_call(&self, p: MemorySaveParams) -> Result<CallToolResult, McpError> {
        self.op_unpaged(p).await
    }

    /// Body of the `memory_search` tool, shared with `basemind memory get|list|search`.
    pub(crate) async fn memory_search_call(&self, p: MemorySearchToolParams) -> Result<CallToolResult, McpError> {
        self.op(p).await
    }

    /// Delete one note. No MCP tool: `basemind memory delete`.
    pub(crate) async fn memory_delete_call(&self, p: MemoryDeleteParams) -> Result<CallToolResult, McpError> {
        self.cli_request(p).await
    }

    /// Remove every note of the repository group. No MCP tool: `basemind memory clear`.
    pub(crate) async fn memory_clear_call(&self, p: MemoryClearParams) -> Result<CallToolResult, McpError> {
        self.cli_request(p).await
    }
}
