//! One entry point over the engine's operations: a [`Request`] names an operation and carries its
//! parameters, [`Workspace::call`] runs it and answers a [`Response`] holding the operation's own
//! result type.
//!
//! The `operations!` table below is the only place this module lists the operations. It generates
//! the two enums, their names, the [`Operation`] impls and the dispatch, so a new operation is one
//! row. Each row dispatches to the same `Workspace` method the MCP adapter and the CLI call; nothing
//! here re-implements one.
//!
//! The call is synchronous and plain: it blocks the calling thread and names no runtime (ADR-0039).
//! An async host runs it on a blocking thread.

use serde::{Deserialize, Serialize};

use super::EngineError;
use super::Workspace;
use super::types::change::{
    RenamePlanParams, RenamePlanResponse, SafeDeleteParams, SafeDeleteResponse, SignatureCheckParams,
    SignatureCheckResponse,
};
use super::types::cochange::{CochangeParams, CochangeResponse};
use super::types::code::{
    CodeOutlineParams, CodeReadParams, CodeReadResult, CodeSymbolsParams, OutlineResponse, SearchResponse,
};
use super::types::contracts::{ContractsParams, ContractsResponse};
use super::types::deadcode::{DeadcodeParams, DeadcodeResponse};
use super::types::explain::{ExplainParams, ExplainResponse};
use super::types::files::{FilesResponse, FindFilesToolParams};
use super::types::git::{
    FindCommitsByPathParams, FindCommitsByPathResponse, GitBlameParams, GitBlameResult, GitDiffParams, GitDiffResult,
    GitLogParams, GitLogResult, HotFilesParams, HotFilesResponse,
};
use super::types::graph::{CyclesParams, CyclesResponse, ImpactParams, ImpactResponse};
use super::types::grep::{CodeGrepParams, WorkspaceGrepResponse};
use super::types::hotspots::{HotspotsParams, HotspotsResponse};
use super::types::index::{IndexRescanParams, IndexStatusParams, RescanResponse, StatusResponse};
use super::types::migration::{MigrationCheckParams, MigrationCheckResponse};
use super::types::overview::{OverviewParams, OverviewResponse};
use super::types::path::{PathParams, PathResponse};
use super::types::refs::{CodeRefsParams, CodeRefsResult};
use super::types::search::{CodeSearchParams, DocsSearchParams, GetChunkParams};
use super::types::symbol_diff::{SymbolDiffParams, SymbolDiffResponse};
use super::types::task_context::{TaskContextParams, TaskContextResponse};
use super::types::tests_reach::{CodeTestsParams, TestsResponse, UntestedParams, UntestedResponse};

use super::types::memory::{
    MemoryClearParams, MemoryDeleteParams, MemoryExportParams, MemoryImportParams, MemorySaveParams,
    MemorySearchToolParams,
};
#[cfg(feature = "memory")]
use super::types::memory::{
    MemoryClearResponse, MemoryDeleteResponse, MemoryExportResponse, MemoryImportResponse, MemoryPutResponse,
    MemorySearchAnswer,
};
#[cfg(feature = "documents")]
use super::types::search::DocsSearchResponse;
#[cfg(feature = "code-search")]
use super::types::search::{CodeSearchPage, GetChunkResponse};

/// What a caller controls about one call, beyond the request: today a cancellation check, which a
/// call consults before it starts.
#[derive(Clone, Copy, Default)]
pub struct CallControl<'a> {
    cancelled: Option<&'a (dyn Fn() -> bool + Sync)>,
}

impl<'a> CallControl<'a> {
    /// A call nothing cancels.
    pub fn none() -> Self {
        Self::default()
    }

    /// A call that stops with [`EngineError::Cancelled`] once `cancelled` answers `true`.
    pub fn with_cancel(cancelled: &'a (dyn Fn() -> bool + Sync)) -> Self {
        Self {
            cancelled: Some(cancelled),
        }
    }

    /// Whether the caller has cancelled the call.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.is_some_and(|cancelled| cancelled())
    }
}

/// One operation of the [`Request`] table: its wire name, the request that carries its parameters
/// and the typed answer it returns.
///
/// Implemented once per parameter type by `operations!`, so [`Workspace::call`] and a caller that
/// holds the parameters reach the same body. A host that dispatches by name uses [`Request`]; a host
/// with the parameter type calls [`Operation::request`], [`Workspace::call`] and [`Operation::take`].
pub trait Operation: Sized + 'static {
    /// The wire name of the operation, the tool name it answers to.
    const NAME: &'static str;

    /// The operation's own result type.
    type Response: Serialize;

    /// The request that runs this operation with these parameters.
    fn request(self) -> Request;

    /// The typed answer inside `response`, when `response` answers this operation.
    fn take(response: Response) -> Option<Self::Response>;
}

/// Call one row's method, supplying the cancellation check when the row is marked `cancel`.
macro_rules! invoke {
    ($ws:expr, $ctl:ident, $method:ident, $params:expr) => {
        $ws.$method($params)
    };
    ($ws:expr, $ctl:ident, $method:ident, $params:expr, cancel) => {
        $ws.$method($params, &|| $ctl.is_cancelled())
    };
}

macro_rules! operations {
    ($($(#[$cfg:meta])* $variant:ident => $name:literal, $method:ident($params:ty) -> $response:ty $(, $cancel:ident)?;)+) => {
        /// One engine operation and its parameters. On the wire it is
        /// `{"op": "<name>", "params": {..}}`, the operation named as its tool is.
        #[derive(Debug, Deserialize, Serialize)]
        #[serde(tag = "op", content = "params", rename_all = "snake_case")]
        #[non_exhaustive]
        pub enum Request {
            $($(#[$cfg])* $variant($params),)+
        }

        /// The answer of one engine operation: the result type the operation's method returns.
        /// Serialized, it is that result's own JSON, as the tool answers it.
        #[derive(Debug, Deserialize, PartialEq, Serialize)]
        #[serde(untagged)]
        #[non_exhaustive]
        // A transient dispatch value: the largest answer is ~1 KiB, and boxing it would allocate
        // on every tool call, which is the worse trade at that size.
        #[allow(clippy::large_enum_variant)]
        pub enum Response {
            $($(#[$cfg])* $variant($response),)+
        }

        impl Request {
            /// The name of the requested operation.
            pub fn name(&self) -> &'static str {
                match self {
                    $($(#[$cfg])* Self::$variant(_) => $name,)+
                }
            }

            /// The name of every operation, in table order.
            pub const NAMES: &'static [&'static str] = &[$($(#[$cfg])* $name,)+];
        }

        impl Response {
            /// The name of the operation this answers.
            pub fn name(&self) -> &'static str {
                match self {
                    $($(#[$cfg])* Self::$variant(_) => $name,)+
                }
            }
        }

        $(
            $(#[$cfg])*
            impl Operation for $params {
                const NAME: &'static str = $name;
                type Response = $response;

                fn request(self) -> Request {
                    Request::$variant(self)
                }

                fn take(response: Response) -> Option<Self::Response> {
                    match response {
                        Response::$variant(value) => Some(value),
                        _ => None,
                    }
                }
            }
        )+

        impl Workspace {
            /// Run one engine operation: the method named by the request, with its parameters. A call
            /// the caller already cancelled fails with [`EngineError::Cancelled`] and runs nothing.
            pub fn call(&self, request: Request, ctl: &CallControl<'_>) -> Result<Response, EngineError> {
                if ctl.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                match request {
                    $($(#[$cfg])* Request::$variant(params) => {
                        invoke!(self, ctl, $method, params $(, $cancel)?).map(Response::$variant)
                    })+
                }
            }
        }
    };
}

operations! {
    CodeOutline => "code_outline", code_outline(CodeOutlineParams) -> OutlineResponse;
    CodeRead => "code_read", code_read(CodeReadParams) -> CodeReadResult;
    CodeSymbols => "code_symbols", code_symbols(CodeSymbolsParams) -> SearchResponse;
    CodeGrep => "code_grep", code_grep_until(CodeGrepParams) -> WorkspaceGrepResponse, cancel;
    #[cfg(feature = "code-search")]
    CodeSearch => "code_search", code_search(CodeSearchParams) -> CodeSearchPage, cancel;
    #[cfg(not(feature = "code-search"))]
    CodeSearch => "code_search", code_search(CodeSearchParams) -> (), cancel;
    CodeRefs => "code_refs", code_refs(CodeRefsParams) -> CodeRefsResult;
    FindFiles => "find_files", find_files(FindFilesToolParams) -> FilesResponse;
    #[cfg(feature = "documents")]
    DocsSearch => "docs_search", docs_search(DocsSearchParams) -> DocsSearchResponse, cancel;
    #[cfg(not(feature = "documents"))]
    DocsSearch => "docs_search", docs_search(DocsSearchParams) -> (), cancel;
    GitLog => "git_log", git_log(GitLogParams) -> GitLogResult;
    GitBlame => "git_blame", git_blame(GitBlameParams) -> GitBlameResult;
    GitDiff => "git_diff", git_diff(GitDiffParams) -> GitDiffResult;
    #[cfg(feature = "memory")]
    MemorySave => "memory_save", memory_save(MemorySaveParams) -> MemoryPutResponse;
    #[cfg(not(feature = "memory"))]
    MemorySave => "memory_save", memory_save(MemorySaveParams) -> ();
    #[cfg(feature = "memory")]
    MemorySearch => "memory_search", memory_search(MemorySearchToolParams) -> MemorySearchAnswer;
    #[cfg(not(feature = "memory"))]
    MemorySearch => "memory_search", memory_search(MemorySearchToolParams) -> ();
    IndexStatus => "index_status", index_status(IndexStatusParams) -> StatusResponse;
    IndexRescan => "index_rescan", rescan_own(IndexRescanParams) -> RescanResponse;
    GitChurn => "git_churn", git_churn(HotFilesParams) -> HotFilesResponse;
    GitHotspots => "git_hotspots", git_hotspots(HotspotsParams) -> HotspotsResponse;
    GitByPath => "git_by_path", git_by_path(FindCommitsByPathParams) -> FindCommitsByPathResponse;
    CodeCycles => "code_cycles", code_cycles(CyclesParams) -> CyclesResponse;
    CodeDeadcode => "code_deadcode", code_deadcode(DeadcodeParams) -> DeadcodeResponse;
    CodeExplain => "code_explain", code_explain(ExplainParams) -> ExplainResponse;
    CodeImpact => "code_impact", code_impact(ImpactParams) -> ImpactResponse;
    CodeMigrationCheck => "code_migration_check", code_migration_check(MigrationCheckParams) -> MigrationCheckResponse;
    CodePath => "code_path", code_path(PathParams) -> PathResponse;
    CodeContracts => "code_contracts", code_contracts(ContractsParams) -> ContractsResponse;
    CodeSafeDelete => "code_safe_delete", code_safe_delete(SafeDeleteParams) -> SafeDeleteResponse;
    CodeRenamePlan => "code_rename_plan", code_rename_plan(RenamePlanParams) -> RenamePlanResponse;
    CodeSignatureCheck => "code_signature_check", code_signature_check(SignatureCheckParams) -> SignatureCheckResponse;
    CodeContext => "code_context", task_context(TaskContextParams) -> TaskContextResponse;
    CodeTests => "code_tests", code_tests(CodeTestsParams) -> TestsResponse;
    CodeUntested => "code_untested", code_untested(UntestedParams) -> UntestedResponse;
    GitSymbolDiff => "git_symbol_diff", symbol_diff(SymbolDiffParams) -> SymbolDiffResponse;
    GitCochange => "git_cochange", git_cochange(CochangeParams) -> CochangeResponse;
    Overview => "overview", overview(OverviewParams) -> OverviewResponse;
    #[cfg(feature = "code-search")]
    CodeChunk => "code_chunk", code_chunk(GetChunkParams) -> GetChunkResponse;
    #[cfg(not(feature = "code-search"))]
    CodeChunk => "code_chunk", code_chunk(GetChunkParams) -> ();
    #[cfg(feature = "memory")]
    MemoryDelete => "memory_delete", memory_delete(MemoryDeleteParams) -> MemoryDeleteResponse;
    #[cfg(not(feature = "memory"))]
    MemoryDelete => "memory_delete", memory_delete(MemoryDeleteParams) -> ();
    #[cfg(feature = "memory")]
    MemoryClear => "memory_clear", memory_clear(MemoryClearParams) -> MemoryClearResponse;
    #[cfg(not(feature = "memory"))]
    MemoryClear => "memory_clear", memory_clear(MemoryClearParams) -> ();
    #[cfg(feature = "memory")]
    MemoryExport => "memory_export", memory_export(MemoryExportParams) -> MemoryExportResponse;
    #[cfg(not(feature = "memory"))]
    MemoryExport => "memory_export", memory_export(MemoryExportParams) -> ();
    #[cfg(feature = "memory")]
    MemoryImport => "memory_import", memory_import(MemoryImportParams) -> MemoryImportResponse;
    #[cfg(not(feature = "memory"))]
    MemoryImport => "memory_import", memory_import(MemoryImportParams) -> ();
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod api_tests;
