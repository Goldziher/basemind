//! One entry point over the engine's operations: a [`Request`] names an operation and carries its
//! parameters, [`Workspace::call`] runs it and answers a [`Response`] holding the operation's own
//! result type.
//!
//! The `operations!` table below is the only place this module lists the operations. It generates
//! the two enums, their names and the dispatch, so a new operation is one row. Each row dispatches
//! to the same `Workspace` method the MCP adapter and the CLI call; nothing here re-implements one.
//!
//! The call is synchronous and plain: it blocks the calling thread and names no runtime (ADR-0039).
//! An async host runs it on a blocking thread.

use serde::{Deserialize, Serialize};

use super::EngineError;
use super::Workspace;
use super::types::code::{
    CodeOutlineParams, CodeReadParams, CodeReadResult, CodeSymbolsParams, OutlineResponse, SearchResponse,
};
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
use super::types::index::{IndexStatusParams, StatusResponse};
use super::types::migration::{MigrationCheckParams, MigrationCheckResponse};
use super::types::overview::{OverviewParams, OverviewResponse};
use super::types::refs::{CodeRefsParams, CodeRefsResult};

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

macro_rules! operations {
    ($($variant:ident => $name:literal, $method:ident($params:ty) -> $response:ty;)+) => {
        /// One engine operation and its parameters. On the wire it is
        /// `{"op": "<name>", "params": {..}}`, the operation named as its tool is.
        #[derive(Debug, Deserialize, Serialize)]
        #[serde(tag = "op", content = "params", rename_all = "snake_case")]
        #[non_exhaustive]
        pub enum Request {
            $($variant($params),)+
        }

        /// The answer of one engine operation: the result type the operation's method returns.
        /// Serialized, it is that result's own JSON, as the tool answers it.
        // A response may carry a wide answer (the status) beside small ones; boxing it would change
        // how a host destructures this public, serialization-only enum for no wire gain.
        #[allow(clippy::large_enum_variant)]
        #[derive(Debug, Serialize)]
        #[serde(untagged)]
        #[non_exhaustive]
        // A transient dispatch value: the largest answer is ~1 KiB, and boxing it would allocate
        // on every tool call, which is the worse trade at that size.
        #[allow(clippy::large_enum_variant)]
        pub enum Response {
            $($variant($response),)+
        }

        impl Request {
            /// The name of the requested operation.
            pub fn name(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)+
                }
            }

            /// The name of every operation, in table order.
            pub const NAMES: &'static [&'static str] = &[$($name,)+];
        }

        impl Response {
            /// The name of the operation this answers.
            pub fn name(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)+
                }
            }
        }

        impl Workspace {
            /// Run one engine operation: the method named by the request, with its parameters. A call
            /// the caller already cancelled fails with [`EngineError::Cancelled`] and runs nothing.
            pub fn call(&self, request: Request, ctl: &CallControl<'_>) -> Result<Response, EngineError> {
                if ctl.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                match request {
                    $(Request::$variant(params) => self.$method(params).map(Response::$variant),)+
                }
            }
        }
    };
}

operations! {
    CodeOutline => "code_outline", code_outline(CodeOutlineParams) -> OutlineResponse;
    CodeRead => "code_read", code_read(CodeReadParams) -> CodeReadResult;
    CodeSymbols => "code_symbols", code_symbols(CodeSymbolsParams) -> SearchResponse;
    CodeGrep => "code_grep", code_grep(CodeGrepParams) -> WorkspaceGrepResponse;
    CodeRefs => "code_refs", code_refs(CodeRefsParams) -> CodeRefsResult;
    CodeCycles => "code_cycles", code_cycles(CyclesParams) -> CyclesResponse;
    CodeDeadcode => "code_deadcode", code_deadcode(DeadcodeParams) -> DeadcodeResponse;
    CodeExplain => "code_explain", code_explain(ExplainParams) -> ExplainResponse;
    CodeImpact => "code_impact", code_impact(ImpactParams) -> ImpactResponse;
    CodeMigrationCheck => "code_migration_check", code_migration_check(MigrationCheckParams) -> MigrationCheckResponse;
    FindFiles => "find_files", find_files(FindFilesToolParams) -> FilesResponse;
    Overview => "overview", overview(OverviewParams) -> OverviewResponse;
    IndexStatus => "index_status", index_status(IndexStatusParams) -> StatusResponse;
    GitLog => "git_log", git_log(GitLogParams) -> GitLogResult;
    GitBlame => "git_blame", git_blame(GitBlameParams) -> GitBlameResult;
    GitDiff => "git_diff", git_diff(GitDiffParams) -> GitDiffResult;
    GitChurn => "git_churn", git_churn(HotFilesParams) -> HotFilesResponse;
    GitHotspots => "git_hotspots", git_hotspots(HotspotsParams) -> HotspotsResponse;
    GitByPath => "git_by_path", git_by_path(FindCommitsByPathParams) -> FindCommitsByPathResponse;
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod api_tests;
