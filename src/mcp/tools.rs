//! The code verb tools of `BasemindServer`: `code_outline`, `code_symbols`, `code_read`,
//! `code_grep`, `code_search`, `code_refs` and `find_files` (ADR-0018).
//!
//! Each `#[tool]` is a thin shim: [`BasemindServer::answer`] rejects inexact arguments and reports
//! failures as `isError` results, and the `*_call` method beside it (also what `basemind code …`
//! runs) runs an engine op through the adapter, which records telemetry around it.
//!
//! No tool declares an `output_schema`: the response structs nest, schemars emits nested structs
//! as `$ref` into `$defs` (the construct that dropped the whole registry in GH #50), and inlining
//! them would put `tools/list` over its byte ceiling.
//!
//! The pagination / cap helpers the code-map bodies share stay at the bottom of the file.

use rmcp::ErrorData as McpError;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::tool;

use super::BasemindServer;
use super::adapter::{self, Op};
use super::strict::Strict;
use super::types_tools::{
    CodeGrepParams, CodeOutlineParams, CodeReadParams, CodeRefsParams, CodeSearchParams, CodeSymbolsParams,
    FindFilesToolParams,
};
use crate::engine::Workspace;

tokio::task_local! {
    /// The cancellation token of the MCP read (`code_grep`, `code_search`, `docs_search`) running on
    /// this task. Its body runs on blocking or rayon threads that aborting the tool's task does not
    /// stop, so its long loops check the token ([`read_cancel_check`]).
    pub(super) static READ_CANCEL: tokio_util::sync::CancellationToken;
}

/// Whether the MCP read running on this task was cancelled, as a check its body can make from any
/// thread. Read in the call's task, before the body moves to a blocking thread; never true outside
/// an MCP read (the `basemind` command running the same body).
pub(super) fn read_cancel_check() -> impl Fn() -> bool + Send + Sync + 'static {
    let cancel = READ_CANCEL.try_with(Clone::clone).ok();
    move || {
        cancel
            .as_ref()
            .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
    }
}

#[rmcp::tool_router(vis = "pub(super)", router = "tool_router_core")]
impl BasemindServer {
    #[tool(
        title = "Outline a file",
        description = "Use to see what a file contains before, or instead of, reading it: each \
        symbol's kind, signature and 1-based `line`/`end_line`, plus its imports. Feed a span to \
        `code_read`. Code files only. `stale`: edited since indexing; outlined as it is now. \
        Example: {\"path\":\"src/store.rs\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn code_outline(
        &self,
        Parameters(args): Parameters<Strict<CodeOutlineParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.code_outline_call(p)).await
    }

    #[tool(
        title = "Find a definition",
        description = "Use for \"where is X defined\" when you know (part of) the name: finds \
        functions, types, constants and other symbols; a row is `\"<path>:<line>: <signature>\"`. \
        Ranked exact, prefix, substring, then `fuzzy`; `stale`: files edited since indexing (lines \
        current). Definitions only; for other text, `code_grep`. \
        Example: {\"name\":\"parse_config\",\"kind\":\"function\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn code_symbols(
        &self,
        Parameters(args): Parameters<Strict<CodeSymbolsParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.code_symbols_call(p)).await
    }

    #[tool(
        title = "Read a symbol or line span",
        description = "Use to read one function or type, or an exact line span, instead of the \
        whole file. A body over 128 KiB is cut (at a line end if it can) and flagged `truncated`: \
        read on from `end_line` + 1. `stale`: edited since indexing; parsed as it is now. \
        Example: {\"path\":\"src/store.rs\",\"symbol\":\"open\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn code_read(
        &self,
        Parameters(args): Parameters<Strict<CodeReadParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.code_read_call(p)).await
    }

    #[tool(
        title = "Search code and text files",
        description = "Use instead of `rg`/`grep` for exact text (a string, identifier or comment) \
        in indexed code and text files (markdown, config, data; not PDFs). Rows `<line>: <text>` \
        (`<line>-`: context) sit under `# <file>` and `## <symbol>` headers, after `stale` (edited \
        since indexing), `skipped_files` (unsearchable) and `total` (with `next_cursor`: hits from \
        `cursor` on). A `path` or `language` matching no indexed file is an error. \
        Example: {\"pattern\":\"cache_root(\",\"path\":\"src/\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn code_grep(
        &self,
        Parameters(args): Parameters<Strict<CodeGrepParams>>,
        ctx: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        READ_CANCEL
            .scope(ctx.ct, self.answer(args, |p| self.code_grep_call(p)))
            .await
    }

    #[tool(
        title = "Search code by meaning",
        description = "Use when you know what the code does but not a name or string in it: \
        searches code by meaning and returns pointers (path, `line`/`end_line`, symbol), not \
        bodies; copies of a file share a hit (`also_at`). `lanes_unavailable`: lanes that did not \
        run. Read a hit with `code_read`. \
        Example: {\"query\":\"retry a failed upload with backoff\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn code_search(
        &self,
        Parameters(args): Parameters<Strict<CodeSearchParams>>,
        ctx: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        READ_CANCEL
            .scope(ctx.ct, self.answer(args, |p| self.code_search_call(p)))
            .await
    }

    #[tool(
        title = "Find call sites, implementations and importers",
        description = "Use for what calls, implements or imports X, or which definition a use \
        binds to (`relation`). Callers are call sites. `hits` maps files to rows: `line`, `callee` \
        if not `name`, `stale` if edited since. A row without `resolution` takes the page default: \
        same_file, imported, scope_resolved, elsewhere \
        (not the pinned one), name_only (unchecked), external (not indexed), path_match (HTTP call \
        to route `name`; `ambiguous` routes tie). \
        Example: {\"name\":\"open_store\",\"path\":\"src/store.rs\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn code_refs(
        &self,
        Parameters(args): Parameters<Strict<CodeRefsParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.code_refs_call(p)).await
    }

    #[tool(
        title = "Find files",
        description = "Use instead of `find`/`fd`/`ls -R` to locate a file by a fuzzy fragment of \
        its name or path (one typo allowed), or to list files without `query`. Covers every file \
        git tracks. A `path` or `language` no listed file has is an error. \
        Example: {\"query\":\"readme\"}",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(crate) async fn find_files(
        &self,
        Parameters(args): Parameters<Strict<FindFilesToolParams>>,
    ) -> Result<CallToolResult, McpError> {
        self.answer(args, |p| self.find_files_call(p)).await
    }
}

impl BasemindServer {
    /// Run the engine operation `p` as a verb-tool call: the body both a `#[tool]` shim and the
    /// matching `basemind` command run ([`adapter::call`]). The operation is dispatched through
    /// [`crate::engine::Workspace::call`].
    pub(crate) async fn op<T>(&self, p: T) -> Result<CallToolResult, McpError>
    where
        T: crate::engine::api::Operation + crate::engine::paging::Paged + Send + 'static,
    {
        adapter::call(&self.state, p).await
    }

    /// [`op`](Self::op) for a read that checks the request's cancellation token between steps.
    pub(crate) async fn op_cancellable<T>(&self, p: T) -> Result<CallToolResult, McpError>
    where
        T: crate::engine::api::Operation + crate::engine::paging::Paged + Send + 'static,
    {
        adapter::call_cancellable(&self.state, p).await
    }

    /// [`op`](Self::op) for a verb tool that pages nothing (`git_diff`): no cursor to bind, the same
    /// telemetry row ([`adapter::call_unpaged`]).
    pub(crate) async fn op_unpaged<T>(&self, p: T) -> Result<CallToolResult, McpError>
    where
        T: crate::engine::api::Operation + super::strict::ToolArgs + serde::Serialize + Send + 'static,
    {
        adapter::call_unpaged(&self.state, p).await
    }

    /// [`op_unpaged`](Self::op_unpaged) for a body the table does not describe (`index_status`, whose
    /// answer this adapter completes with its own admission lanes).
    pub(crate) async fn op_unpaged_custom<P, R>(
        &self,
        name: &'static str,
        p: P,
        op: impl FnOnce(&Workspace, P) -> Result<R, crate::engine::EngineError> + Send + 'static,
    ) -> Result<CallToolResult, McpError>
    where
        P: super::strict::ToolArgs + serde::Serialize + Send + 'static,
        R: serde::Serialize + 'static,
    {
        adapter::call_unpaged_custom(&self.state, name, p, op).await
    }

    /// Run the operation `p` for a CLI-only command (`git churn`, `git by-path`): no MCP tool, so no
    /// cursor binding and no telemetry row ([`adapter::run_request`]).
    pub(crate) async fn cli_request<T>(&self, p: T) -> Result<CallToolResult, McpError>
    where
        T: crate::engine::api::Operation + Send + 'static,
    {
        adapter::run_request(&self.state, p).await
    }

    /// Run the engine operation `op`, named `name` in its `op` span, for a command that is not an
    /// operation of the table (`gc`, `warm`): no MCP tool, so no cursor binding and no telemetry row
    /// ([`adapter::run`]).
    pub(crate) async fn cli_op<P, R>(&self, name: &'static str, p: P, op: Op<P, R>) -> Result<CallToolResult, McpError>
    where
        P: Send + 'static,
        R: serde::Serialize + 'static,
    {
        adapter::run(&self.state.shared, name, p, op).await
    }

    /// Body of `code_outline`, shared with `basemind code outline`.
    pub(crate) async fn code_outline_call(&self, p: CodeOutlineParams) -> Result<CallToolResult, McpError> {
        self.op(p).await
    }

    /// Body of the `code_symbols` tool.
    pub(crate) async fn code_symbols_call(&self, p: CodeSymbolsParams) -> Result<CallToolResult, McpError> {
        self.op(p).await
    }

    /// Body of the `code_read` tool.
    pub(crate) async fn code_read_call(&self, p: CodeReadParams) -> Result<CallToolResult, McpError> {
        self.op_unpaged(p).await
    }

    /// Body of the `code_grep` tool: [`Workspace::code_grep`], stopped when the MCP request running
    /// it is cancelled ([`READ_CANCEL`]).
    pub(crate) async fn code_grep_call(&self, p: CodeGrepParams) -> Result<CallToolResult, McpError> {
        self.op_cancellable(p).await
    }

    /// Body of the `code_search` tool, stopped when the MCP request running it is cancelled
    /// ([`READ_CANCEL`]).
    pub(crate) async fn code_search_call(&self, p: CodeSearchParams) -> Result<CallToolResult, McpError> {
        self.op_cancellable(p).await
    }

    /// Body of the `code_refs` tool.
    pub(crate) async fn code_refs_call(&self, p: CodeRefsParams) -> Result<CallToolResult, McpError> {
        self.op(p).await
    }

    /// Body of the `find_files` tool.
    pub(crate) async fn find_files_call(&self, p: FindFilesToolParams) -> Result<CallToolResult, McpError> {
        self.op(p).await
    }

    /// Fetch one semantic-search chunk body. No MCP tool (`code_read` reads a hit's span):
    /// `basemind code chunk`.
    pub(crate) async fn code_chunk_call(
        &self,
        p: crate::engine::types::search::GetChunkParams,
    ) -> Result<CallToolResult, McpError> {
        self.cli_request(p).await
    }
}
