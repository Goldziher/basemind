//! `ServerHandler` trait implementation for [`BasemindServer`], split out of `mod.rs` to keep both
//! files under the 1000-line module cap. This is the same `#[tool_handler]` impl the macro would
//! generate around the hand-written `list_tools` / `call_tool` / `get_tool` / prompt / completion
//! overrides, plus `on_custom_request`, which turns a malformed standard request into invalid
//! params instead of the default method-not-found.

use rmcp::ServerHandler;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CancelTaskParams, CompleteRequestParams, CompleteResult, CustomRequest,
    DiscoverRequestParams, ErrorCode, GetPromptRequestParams, GetPromptResponse, GetTaskParams,
    InitializeRequestParams, ListPromptsResult, PaginatedRequestParams, ReadResourceRequestParams, ServerCapabilities,
    ServerConfig, UpdateTaskParams,
};
use rmcp::tool_handler;
use tracing::Instrument;

use super::cli_only::CLI_ONLY;
use super::{BasemindServer, tasks};

/// SEP-2549 cache TTL advertised on `tools/list` and `prompts/list`. The advertised tool and prompt
/// sets are fixed for the lifetime of a server process (they change only with the binary/schema, not
/// with the index), so a compliant client can safely cache the schemas for this window instead of
/// re-listing every session. Scoped `Public` because the surface is not client- or user-specific.
pub(super) const LIST_CACHE_TTL_MS: u64 = 300_000;

impl BasemindServer {
    /// Dispatch `tcc` through the static router. A session that is not a CLI relay answers as an MCP
    /// client receives it: the payload once, in the text block ([`super::tool_contract::single_payload`]).
    pub(super) async fn route(
        &self,
        tcc: rmcp::handler::server::tool::ToolCallContext<'_, Self>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let response = self.tool_router.call(tcc).await?;
        Ok(match response {
            rmcp::model::CallToolResponse::Complete(result) if !self.cli => {
                rmcp::model::CallToolResponse::Complete(super::tool_contract::single_payload(result))
            }
            other => other,
        })
    }

    /// The body of `tools/call`, run inside the span [`ServerHandler::call_tool`] opens for the call.
    async fn call_tool_in(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        if let Some(message) = super::admission::invalid_arguments(&request.name, request.arguments.as_ref()) {
            return if self.cli {
                Err(rmcp::ErrorData::invalid_params(message, None))
            } else {
                Ok(rmcp::model::CallToolResponse::Complete(
                    super::tool_contract::tool_error(crate::engine::error_kind::ErrorKind::InvalidArgument, message),
                ))
            };
        }
        let work_class = super::admission::WorkClass::of(&request.name, request.arguments.as_ref());
        let admission_started = std::time::Instant::now();
        let admitted = self.heavy_admission.admit(work_class).await;
        crate::metrics::record_admission_wait(admission_started.elapsed());
        let admission = match admitted {
            Ok(admission) => admission,
            Err(busy) if self.cli => return Err(busy.into_cli_error()),
            Err(busy) => return Ok(rmcp::model::CallToolResponse::Complete(busy.into_tool_result())),
        };
        if self.cli && CLI_ONLY.contains(&request.name.as_ref()) {
            return super::admission::holding(
                std::sync::Arc::new(admission),
                self.cli_only_call(&request.name, request.arguments),
            )
            .await
            .map(rmcp::model::CallToolResponse::Complete);
        }
        let client_supports_tasks = context.client_capabilities().is_some_and(|caps| caps.supports_tasks());
        if client_supports_tasks && tasks::is_slow_tool(&request.name) {
            return tasks::run_slow_tool(self, request, context, admission, self.task_threshold()).await;
        }
        let cancel_aware = tasks::is_cancel_aware_read(&request.name);
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        // Pure read-only calls race the client's cancellation and the admission deadline: the handler
        // future is dropped the moment either fires, and the call's admission is abandoned so blocking
        // work it left running no longer holds the heavy lane.
        // Mutating calls never take this branch — see `tasks::CANCEL_AWARE_READS`.
        if cancel_aware {
            let ct = tcc.request_context.ct.clone();
            let deadline = self.heavy_admission.deadline();
            return match tasks::run_bounded_read(admission, ct, deadline, self.route(tcc)).await {
                // ~keep Like `server_busy`: the agent reads a stop it can act on; a CLI keeps the error.
                Err(stopped) if !self.cli && tasks::is_deadline_exceeded(&stopped) => {
                    Ok(rmcp::model::CallToolResponse::Complete(
                        super::tool_contract::tool_error(super::tool_contract::kind_of(&stopped), stopped.message),
                    ))
                }
                answered => answered,
            };
        }
        super::admission::holding(std::sync::Arc::new(admission), self.route(tcc)).await
    }
}

/// `id` when it can name a task. The manager quotes an unknown id whole in its error, and ids it
/// issues are short, so a long one is refused here without being echoed.
fn task_id(id: &str) -> Result<&str, rmcp::ErrorData> {
    if id.len() > super::echo::ECHO_MAX_BYTES {
        return Err(rmcp::ErrorData::invalid_params("unknown task id", None));
    }
    Ok(id)
}

/// The error a request that fell through to rmcp's catch-all gets.
///
/// rmcp's `ClientRequest` is an untagged union whose last variant is [`CustomRequest`], so a
/// standard method whose params do not deserialize (a `tools/call` with no `name`, or
/// `arguments` that is not an object) arrives here instead of at its typed handler. The method
/// exists and only its params are invalid: answer `-32602` naming the shape the method takes, not
/// `-32601`, which a client reads as "this server does not support tools". A genuinely unknown
/// method keeps `-32601`.
pub(super) fn custom_request_error(request: &CustomRequest) -> rmcp::ErrorData {
    // The method name and serde's error text both quote what the caller sent, so both are bounded.
    let method = super::echo::bounded(&request.method);
    let Some(detail) = invalid_params_detail(&request.method, request.params.as_ref()) else {
        return rmcp::ErrorData::new(ErrorCode::METHOD_NOT_FOUND, method.into_owned(), None);
    };
    rmcp::ErrorData::invalid_params(super::echo::bounded_message(format!("`{method}`: {detail}")), None)
}

/// Why a standard method's params did not deserialize, or `None` for a method this server does not
/// know (or params that do parse, which never reach the catch-all in practice).
fn invalid_params_detail(method: &str, params: Option<&serde_json::Value>) -> Option<String> {
    let params = params.cloned().unwrap_or(serde_json::Value::Null);
    let (parsed, shape): (Result<(), serde_json::Error>, &str) = match method {
        "tools/call" => (
            serde_json::from_value::<CallToolRequestParams>(params).map(|_| ()),
            "an object with `name` and an optional `arguments` object",
        ),
        "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list" => (
            serde_json::from_value::<Option<PaginatedRequestParams>>(params).map(|_| ()),
            "an optional cursor object",
        ),
        "resources/read" => (
            serde_json::from_value::<ReadResourceRequestParams>(params).map(|_| ()),
            "an object with a `uri` string",
        ),
        "prompts/get" => (
            serde_json::from_value::<GetPromptRequestParams>(params).map(|_| ()),
            "an object with a `name` string and optional `arguments`",
        ),
        "completion/complete" => (
            serde_json::from_value::<CompleteRequestParams>(params).map(|_| ()),
            "an object with `ref` and `argument`",
        ),
        "initialize" => (
            serde_json::from_value::<InitializeRequestParams>(params).map(|_| ()),
            "an object with `protocolVersion`, `capabilities` and `clientInfo`",
        ),
        "tasks/get" => (
            serde_json::from_value::<GetTaskParams>(params).map(|_| ()),
            "an object with a `taskId` string",
        ),
        "tasks/update" => (
            serde_json::from_value::<UpdateTaskParams>(params).map(|_| ()),
            "an object with a `taskId` string and `inputResponses`",
        ),
        "tasks/cancel" => (
            serde_json::from_value::<CancelTaskParams>(params).map(|_| ()),
            "an object with a `taskId` string",
        ),
        "server/discover" => {
            let serde_json::Value::Object(mut map) = params else {
                return Some(
                    "params are required; `server/discover` takes an object with no fields (an optional `_meta`)"
                        .to_owned(),
                );
            };
            // `DiscoverRequestParams` is a zero-field struct, so its own deserializer accepts an
            // array or null; validate the wire shape the transport requires instead.
            let meta = map.remove("_meta");
            let parsed = serde_json::from_value::<DiscoverRequestParams>(serde_json::Value::Object(map))
                .map(|_| ())
                .and_then(|()| match meta {
                    None => Ok(()),
                    Some(meta) => serde_json::from_value::<Option<rmcp::model::RequestMetaObject>>(meta).map(|_| ()),
                });
            (parsed, "an object with no fields (an optional `_meta`)")
        }
        _ => return None,
    };
    parsed
        .err()
        .map(|error| format!("invalid params ({error}); it takes {shape}"))
}

/// The W3C `traceparent` a request carries in its `_meta`: the params' own map first, then the one
/// the transport lifted into the request context. `None` when neither holds one.
fn traceparent_of<'a>(
    params: Option<&'a rmcp::model::RequestMetaObject>,
    context: &'a rmcp::model::RequestMetaObject,
) -> Option<&'a str> {
    params
        .and_then(|meta| meta.get_traceparent())
        .or_else(|| context.get_traceparent())
}

#[tool_handler(router = self.tool_router.clone())]
impl ServerHandler for BasemindServer {
    /// `tools/list`: every tool of the static router, with the SEP-2549 cache hints the generated
    /// body lacks. The macro detects this hand-written method and skips generating its own.
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        Ok(
            rmcp::model::ListToolsResult::with_all_items(self.tool_router.list_all())
                .with_ttl_ms(LIST_CACHE_TTL_MS)
                .with_cache_scope(CacheScope::Public),
        )
    }

    /// `tools/call`: dispatch through the static router as the macro would, under the call's
    /// admission (see `super::admission::holding`).
    ///
    /// SEP-2663 Tasks: a call that can run long (`tasks::SLOW_CALLS`), made by a client that
    /// declared the tasks extension, is answered inline when it finishes within
    /// `tasks::TASK_THRESHOLD` and with a pollable task handle only when it is still running
    /// after it. Every other case takes the normal path.
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let span = crate::spans::op_unscoped(&request.name);
        if let Some(traceparent) = traceparent_of(request.meta.as_ref(), &context.meta) {
            crate::trace_context::set_parent(&span, traceparent);
        }
        self.call_tool_in(request, context).instrument(span).await
    }

    /// The catch-all rmcp's untagged request union sends a standard method to when its params do
    /// not deserialize. Answer invalid params, not the catch-all's method-not-found (see
    /// `custom_request_error`); a method this server does not know keeps that default.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CustomResult, rmcp::ErrorData> {
        Err(custom_request_error(&request))
    }

    /// SEP-2663 `tasks/get`: report the current state of a spawned task. Thin delegation to the
    /// `TaskManager`; an unknown `task_id` surfaces as `-32602 Invalid params`.
    async fn get_task(
        &self,
        request: rmcp::model::GetTaskParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::GetTaskResult, rmcp::ErrorData> {
        Ok(rmcp::model::GetTaskResult::new(
            self.tasks.get_task(task_id(&request.task_id)?)?,
        ))
    }

    /// SEP-2663 `tasks/update`: deliver responses to a task's outstanding input requests. basemind's
    /// slow tools do not currently request mid-task input, so this is a compliant no-op ack for tasks
    /// with no pending inputs; the delegation keeps the door open for future `request_input` callers.
    async fn update_task(
        &self,
        request: rmcp::model::UpdateTaskParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<(), rmcp::ErrorData> {
        self.tasks
            .update_task(task_id(&request.task_id)?, request.input_responses)
    }

    /// SEP-2663 `tasks/cancel`: cooperative cancellation. Acks immediately; the running tool observes
    /// the request at its next await point (see `tasks::run_slow_tool`) and settles the task.
    async fn cancel_task(
        &self,
        request: rmcp::model::CancelTaskParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<(), rmcp::ErrorData> {
        self.tasks.cancel_task(task_id(&request.task_id)?)
    }

    /// `get_tool` introspection: the router lookup the macro would generate.
    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.tool_router.get(name).cloned()
    }

    /// `prompts/list`: advertise the reusable prompt templates. Delegates to the
    /// `#[prompt_router]`-built router (basemind can't use `#[prompt_handler]` — it would
    /// regenerate `get_info`).
    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<ListPromptsResult, rmcp::ErrorData> {
        Ok(ListPromptsResult::with_all_items(self.prompt_router.list_all())
            .with_ttl_ms(LIST_CACHE_TTL_MS)
            .with_cache_scope(CacheScope::Public))
    }

    /// `prompts/get`: render one prompt template with its arguments, via the prompt router.
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<GetPromptResponse, rmcp::ErrorData> {
        let prompt_context =
            rmcp::handler::server::prompt::PromptContext::new(self, request.name, request.arguments, context);
        self.prompt_router.get_prompt(prompt_context).await
    }

    /// `resources/list`: the static resources (see `super::resources`).
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        Ok(self.list_resources_result())
    }

    /// `resources/templates/list`: the parameterised resources.
    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourceTemplatesResult, rmcp::ErrorData> {
        Ok(self.list_resource_templates_result())
    }

    /// `resources/read`: delegates to the same dispatchers the matching tools use.
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        Ok(self.read_resource_uri(&request.uri).await?.into())
    }

    /// `completion/complete`: autocomplete a prompt argument from the indexed code map (symbol
    /// names for `trace-symbol`, file paths for `explain-file`). A scan of the code map, which can
    /// re-read blobs, so it runs on a blocking thread under a medium-lane permit like any other
    /// whole-corpus read.
    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CompleteResult, rmcp::ErrorData> {
        self.state.await_cache_ready().await;
        let admission = self
            .heavy_admission
            .admit(super::admission::WorkClass::Medium)
            .await
            .map_err(rmcp::ErrorData::from)?;
        let server = self.clone();
        super::admission::holding(std::sync::Arc::new(admission), async move {
            let held = super::admission::held();
            tokio::task::spawn_blocking(move || {
                let _held = held;
                server.complete_argument(&request)
            })
            .await
            .map_err(|join| crate::dispatch::task_failed(&join))
        })
        .await
    }

    fn get_info(&self) -> ServerConfig {
        server_config()
    }
}

/// What the server says about itself in answer to `initialize`. It depends on nothing a workspace
/// holds, so the relay can give the same answer while no daemon is reachable
/// (see [`super::offline`]).
pub(super) fn server_config() -> ServerConfig {
    ServerConfig::new(
        ServerCapabilities::builder()
            .enable_tools()
            .enable_prompts()
            .enable_resources()
            .enable_completions()
            .enable_tasks()
            .build(),
    )
    // Hosts cap this text (Claude Code at 4,096 chars) and truncate from the END without
    // telling the agent, so it is ordered by what must survive: what basemind is, the tools for
    // navigating code, then history, documents, memory and, last, optional coordination.
    // `instructions_stay_under_the_client_ceiling` enforces the cap.
    .with_instructions(
        "basemind is this repository's indexed context layer: a tree-sitter code map, git history at symbol \
         resolution, document search and shared memory. Its tools are always loaded; call them \
         directly, before shell `rg`/`grep`/`find`/`git` and before reading whole files. They \
         return paths, 1-based line numbers and signatures, so they cost a fraction of the tokens of \
         reading source.\n\
         Code:\n\
         - what is in a file: code_outline {\"path\":\"src/store.rs\"}, then code_read \
         {\"path\":\"src/store.rs\",\"symbol\":\"open\"} for only the body you need\n\
         - where is X defined: code_symbols {\"name\":\"open_store\"}\n\
         - what calls / implements / imports X: code_refs {\"name\":\"open_store\"}\n\
         - find a string or comment in code, markdown, config and data files: code_grep \
         {\"pattern\":\"cache_root(\"} (literal unless \"regex\":true)\n\
         - find code by what it does: code_search {\"query\":\"retry a failed upload\"}\n\
         - find a file by name: find_files {\"query\":\"readme\"}\n\
         History: git_log {} (recent commits; add path, query, author, symbol or rev), \
         git_blame {\"path\":\"src/store.rs\",\"symbol\":\"open\"}, git_diff {} (working-tree status; \
         add path, from, to).\n\
         Documents by meaning (PDFs, Office, markdown, notebooks): docs_search \
         {\"query\":\"how releases are versioned\"}.\n\
         Memory shared across sessions: memory_save {\"key\":\"decision/x\",\"value\":\"…\"}, \
         memory_search {\"query\":\"…\"}.\n\
         Index: it follows your edits. index_status {} when a result is unexpectedly empty; when a \
         result says stale or a new file is missing, index_rescan {\"paths\":[\"src/store.rs\"]} \
         for the files you touched; index_rescan {} only when index_status reports an empty \
         index, degraded or rescan_needed.\n\
         Conventions: paths are repository-relative with forward slashes; line and end_line are \
         1-based and inclusive; lists take limit and cursor, and next_cursor alone says a list \
         goes on (a limit cut is paging, not truncation); a list trimmed to its token budget also \
         sets budgeted; a cut the caller did not ask for sets truncated and truncated_reason, with \
         omitted counting the items left out where known (follow next_cursor if there is one, else \
         narrow the call); a failure is a tool result with isError naming the fix and \
         structuredContent {error, retryable}, error being invalid_argument, unavailable, \
         index_unavailable, busy, cancelled or internal; a notice field means the result is \
         incomplete and says why. An unknown argument is rejected, never ignored.\n\
         The agent tools agent_post, agent_inbox and agent_threads are listed separately; they are \
         needed only when collaborating with other agents in this repository. They carry threads of \
         messages; reading marks read, and a subagent passes `as` to keep its own inbox.",
    )
}

#[cfg(test)]
mod trace_tests {
    use super::*;

    fn meta(traceparent: Option<&str>) -> rmcp::model::RequestMetaObject {
        let mut meta = rmcp::model::RequestMetaObject::new();
        if let Some(traceparent) = traceparent {
            meta.set_traceparent(traceparent);
        }
        meta
    }

    #[test]
    fn the_traceparent_comes_from_the_params_then_the_context() {
        let params = meta(Some("params-value"));
        let context = meta(Some("context-value"));
        assert_eq!(traceparent_of(Some(&params), &context), Some("params-value"));
        assert_eq!(traceparent_of(None, &context), Some("context-value"));
        assert_eq!(traceparent_of(Some(&meta(None)), &context), Some("context-value"));
    }

    #[test]
    fn no_traceparent_is_none() {
        assert_eq!(traceparent_of(None, &meta(None)), None);
        assert_eq!(traceparent_of(Some(&meta(None)), &meta(None)), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oversized_task_id_is_refused_without_being_echoed() {
        let long = "t".repeat(100_000);
        let error = task_id(&long).expect_err("longer than any issued id");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(!error.message.contains("ttt"), "{}", error.message);
        assert_eq!(task_id("task-1").ok(), Some("task-1"));
    }
}
