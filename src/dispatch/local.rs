//! The in-process engine handle a `basemind` command runs its operation on.
//!
//! One one-shot workspace with every background facility disabled: no auto-scan, no watcher, no
//! background GC, so the process exits the instant the single call returns. The in-RAM map is built
//! lazily, on the first call that reads it. The store is opened read-only by the caller, so a command
//! never contends for the lock a running `basemind serve` may hold.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;
use serde::Serialize;
use tracing::Instrument;

#[cfg(test)]
use super::{Op, plain_call};
use super::{json_result, paged_request, request_call, task_failed, unpaged_call, unpaged_request};
use crate::config::Config;
use crate::engine::api::Operation;
use crate::engine::paging::{Paged, ToolArgs};
use crate::engine::telemetry::{self, Telemetry};
use crate::engine::types::index::{AdmissionStatus, IndexStatusParams, StatusResponse};
use crate::engine::types::telemetry::TelemetrySummaryParams;
use crate::engine::{EngineError, Workspace};
use crate::git::Repo;
use crate::git_cache::GitCache;
use crate::store::Store;

/// A one-shot workspace and the telemetry writer its calls record to.
pub(crate) struct LocalEngine {
    workspace: Arc<Workspace>,
    telemetry: Arc<Telemetry>,
    /// Set when a git-history index exists but this process could not open it: the git tools then
    /// walk the repository live, and their answers carry this as a `notice`.
    history_notice: Option<&'static str>,
}

/// What a git tool's answer says when it was walked live because another process holds the index.
const HISTORY_UNAVAILABLE: &str = "the git-history index is held by another basemind process, so this answer was \
walked live from the repository and can differ from the indexed one (fewer matches per page, \
`span_limit` truncation); retry once the other process finishes, or run a daemon (`basemind comms start`)";

/// `result` with `notice` as the top-level `notice` of a git tool's answer, and its text block
/// re-encoded to carry it. Other tools, answers that already carry a notice, and failures pass
/// through.
fn with_history_notice(
    tool: &str,
    notice: Option<&'static str>,
    mut result: CallToolResult,
    encode: impl FnOnce(&str, &serde_json::Value) -> String,
) -> CallToolResult {
    let Some(notice) = notice.filter(|_| tool.starts_with("git_")) else {
        return result;
    };
    let Some(serde_json::Value::Object(map)) = result.structured_content.as_mut() else {
        return result;
    };
    if map.contains_key("notice") {
        return result;
    }
    map.insert("notice".to_owned(), serde_json::Value::String(notice.to_owned()));
    if let Some(value) = &result.structured_content {
        result.content = vec![rmcp::model::ContentBlock::text(encode(tool, value))];
    }
    result
}

impl LocalEngine {
    /// Open the one-shot workspace over `store`. `read_only` is set when another process (the
    /// daemon) holds the index, so this one answers from it and writes nothing. `with_history` says
    /// the command reads the git-history index; a command that does not leaves its keyspace unopened
    /// (a second LSM recovery per process) and carries no history notice.
    pub(crate) fn open(
        store: Store,
        root: PathBuf,
        config: Arc<Config>,
        repo: Option<Arc<Repo>>,
        git_cache: Arc<GitCache>,
        read_only: bool,
        with_history: bool,
    ) -> Self {
        let history_dir = crate::git_history::shared_history_basemind_dir(&root);
        let has_history_repo = with_history && repo.is_some();
        let git_history = super::open_git_history(&history_dir, has_history_repo, false, read_only);
        let history_notice = (has_history_repo
            && git_history.is_none()
            && crate::git_history::index_enabled()
            && crate::git_history::GitHistoryIndex::exists(&history_dir))
        .then_some(HISTORY_UNAVAILABLE);
        let telemetry = Arc::new(Telemetry::new(&store.basemind_dir));
        let workspace = Arc::new(Workspace::new(
            store,
            root,
            config,
            repo,
            git_cache,
            git_history,
            super::open_options(false, read_only, true),
        ));
        Self {
            workspace,
            telemetry,
            history_notice,
        }
    }

    /// The repository root this engine serves.
    pub(crate) fn root(&self) -> &Path {
        &self.workspace.root
    }

    /// Run the engine operation `p` as a verb-tool call: cursor binding, the telemetry row and the
    /// tool's wire encoding, as the MCP server answers it. The operation is dispatched through
    /// [`Workspace::call`], so this and the MCP server reach the same body.
    pub(crate) async fn op<T>(&self, p: T) -> Result<CallToolResult, McpError>
    where
        T: Operation + Paged + Send + 'static,
    {
        let (ws, telemetry) = (Arc::clone(&self.workspace), Arc::clone(&self.telemetry));
        let span = self.op_span(T::NAME);
        let result = blocking(move || paged_request(&ws, &telemetry, p, None))
            .instrument(span)
            .await?;
        Ok(with_history_notice(
            T::NAME,
            self.history_notice,
            result,
            crate::wire::encode,
        ))
    }

    /// [`op`](Self::op) for a verb tool that pages nothing: no cursor to bind, the same telemetry row.
    pub(crate) async fn op_unpaged<T>(&self, p: T) -> Result<CallToolResult, McpError>
    where
        T: Operation + ToolArgs + Serialize + Send + 'static,
    {
        let (ws, telemetry) = (Arc::clone(&self.workspace), Arc::clone(&self.telemetry));
        let span = self.op_span(T::NAME);
        let result = blocking(move || unpaged_request(&ws, &telemetry, p))
            .instrument(span)
            .await?;
        Ok(with_history_notice(
            T::NAME,
            self.history_notice,
            result,
            crate::wire::encode,
        ))
    }

    /// [`op`](Self::op) for a body the engine's table does not describe (`index_status`, whose answer
    /// this adapter completes with its own admission lanes).
    pub(crate) async fn op_unpaged_custom<P, R>(
        &self,
        name: &'static str,
        p: P,
        op: impl FnOnce(&Workspace, P) -> Result<R, EngineError> + Send + 'static,
    ) -> Result<CallToolResult, McpError>
    where
        P: ToolArgs + Serialize + Send + 'static,
        R: Serialize + 'static,
    {
        let (ws, telemetry) = (Arc::clone(&self.workspace), Arc::clone(&self.telemetry));
        let span = self.op_span(name);
        blocking(move || unpaged_call(&ws, &telemetry, p, op))
            .instrument(span)
            .await
    }

    /// Run an operation the table names, for a CLI-only command (`git churn`, `code chunk`): no MCP
    /// tool, so no cursor binding and no telemetry row.
    pub(crate) async fn cli_request<T: Operation + Send + 'static>(&self, p: T) -> Result<CallToolResult, McpError> {
        let ws = Arc::clone(&self.workspace);
        let span = self.op_span(T::NAME);
        let result = blocking(move || request_call(&ws, p)).instrument(span).await?;
        Ok(with_history_notice(T::NAME, self.history_notice, result, |_, value| {
            value.to_string()
        }))
    }

    /// Test-only probe: run a body the table has no row for, under an `op` span named `name`. In
    /// production every CLI command is a table operation (through [`cli_request`](Self::cli_request))
    /// and a resource read goes through [`adapter::mirror`](crate::mcp::adapter::mirror).
    #[cfg(test)]
    pub(crate) async fn cli_op<P, R>(&self, name: &'static str, p: P, op: Op<P, R>) -> Result<CallToolResult, McpError>
    where
        P: Send + 'static,
        R: Serialize + 'static,
    {
        let ws = Arc::clone(&self.workspace);
        let span = self.op_span(name);
        blocking(move || plain_call(&ws, p, op)).instrument(span).await
    }

    /// The `op` span of one call on this workspace, a child of the span current at the call.
    fn op_span(&self, name: &str) -> tracing::Span {
        crate::spans::op(name, &self.workspace.root)
    }

    /// `index_status`, reporting the admission lanes of a process that serves nobody else: idle.
    pub(crate) async fn index_status(&self, p: IndexStatusParams) -> Result<CallToolResult, McpError> {
        let admission = AdmissionStatus::idle(crate::config::engine::with(|engine| engine.admission));
        self.op_unpaged_custom("index_status", p, move |ws: &Workspace, p| {
            ws.index_status(p).map(|status| StatusResponse {
                admission: Some(admission),
                components: Some(crate::components::status::summary()),
                ..status
            })
        })
        .await
    }

    /// The usage and token-savings summary of this workspace's telemetry log. It is not a tool call,
    /// so it records no row.
    pub(crate) async fn telemetry_summary(&self, p: TelemetrySummaryParams) -> Result<CallToolResult, McpError> {
        let telemetry = Arc::clone(&self.telemetry);
        let span = self.op_span("telemetry_summary");
        blocking(move || {
            let summary = telemetry::summarize(telemetry.path(), p).map_err(super::mcp_error)?;
            json_result(&summary)
        })
        .instrument(span)
        .await
    }
}

/// Run `body` on a blocking thread: an operation reads the store and the disk synchronously, which
/// must not park a runtime worker. A panic in it comes back as an internal error. The body runs in
/// the span current at the call, so the blocking thread stays under its `op` span.
async fn blocking(
    body: impl FnOnce() -> Result<CallToolResult, McpError> + Send + 'static,
) -> Result<CallToolResult, McpError> {
    tokio::task::spawn_blocking(crate::spans::carry(body))
        .await
        .unwrap_or_else(|join| Err(task_failed(&join)))
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
