# MCP surface: review findings

Static review of `src/mcp/` (server_handler, strict, adapter, daemon_forward, router_cache, resources,
prompts, tasks, notifications, completions, tool_contract, admission, the verb argument structs and the
agent tools) for panics on caller data, unbounded allocation from a caller size, caller text echoed whole,
missing length caps and error-kind misclassification. Nothing here was executed: the fixes below carry
unit tests that have not been run, and the unfixed items are suspicions to confirm with
`mcp_fuzz.py` (the invariant that would catch each is named).

Line numbers are those of the worktree at review time.

## Fixed

| Class | Where | Fix |
|---|---|---|
| Echo of the caller's text in a failure (#893) | every `isError` result is built by `tool_contract.rs:50` `tool_error` | the message is bounded by `echo::bounded_message` (`src/mcp/echo.rs`): any unbroken run over 256 bytes is cut on a char boundary with an ellipsis, and the whole message to 4 KiB. Covers engine errors that quote a path, revision, regex or cursor (`crates/basemind-engine`, which this change does not edit). Test: `tool_contract.rs` `a_failure_quoting_a_megabyte_argument_is_bounded`, `echo_tests.rs` |
| Unknown key echoed whole | `strict.rs:201` `unknown_field` | key quoted with `echo::bounded`; `Fields::message` (`strict.rs:421`) bounds the joined message, which also covers the CLI path that skips `tool_error`. Tests: `an_oversized_unknown_key_is_quoted_bounded_and_gets_no_suggestion`, `a_serde_error_that_quotes_the_value_is_bounded` |
| Edit distance over a caller-sized key | `strict.rs:450` `suggest` | `levenshtein` ran the key against every field (O(len x fields), 1 MB key = seconds on a reactor thread); keys over 64 chars get no near-miss suggestion |
| Method name and serde text echoed | `server_handler.rs:100` `custom_request_error` | `-32601` message and `-32602` detail are bounded. Test: `tools_call_with_malformed_params_is_invalid_params` extended |
| URI echoed several times, no length cap | `resources.rs:53` `parse_uri`, `percent_decode`, `validate_rel_path`, `read_resource_uri` error `data` | URIs over 4096 bytes are refused before decoding; every echo is bounded. Tests: `a_hostile_uri_is_refused_with_a_bounded_echo`, `a_uri_at_the_length_cap_parses_and_one_past_it_does_not` |
| Prompt arguments interpolated 5x unbounded | `prompts.rs` `trace-symbol` (symbol 5x), `explain-file` (path 3x) | argument quoted with `echo::bounded`; the text is built by `trace_symbol_text` / `explain_file_text` so it is testable. Test: `a_prompt_quotes_an_oversized_argument_bounded` |
| Panic payload leaked through a task join | `tasks.rs:139` `joined_response` | `format!("... {join_error}")` includes tokio's panic message (host paths, library text) while `dispatch::task_failed` exists for exactly this and keeps it in the log. Now delegates to it. Test: `a_panicked_tool_task_is_reported_without_its_payload` |

## Suspected, not fixed

1. **Completion scans the whole corpus on a reactor thread, with no admission or cancellation.**
   `completions.rs:51` `complete_symbol_names` runs `cache.for_each` (which re-reads blobs when the map
   exceeds `max_map_cache_mb`) synchronously inside the async `complete` handler (`server_handler.rs:319`),
   and for an empty prefix collects every distinct symbol name into a `BTreeSet` before `take(100)`.
   A client can issue completions back to back to stall a worker and grow memory by the symbol count.
   Fix: `spawn_blocking` under a `Control`/`Medium` admission, stop after 100 matches in name order
   (a bounded heap), refuse empty prefixes. Fuzz: `fam_completion` with an empty `value` and `ref/prompt trace-symbol`.
2. **`resources/read` errors skip the host-path redaction `answer` applies.** `resources.rs:194`
   `read_resource_uri` returns `mirror(...)` errors with `?`, while tool calls go through
   `tool_contract.rs:83` `scrub`. An engine message naming an absolute path reaches the client unredacted.
   Fuzz: `fam_resources` outline URIs for unindexed files with a diff of the response against the repo root.
3. **Error-kind misclassification in resources.** `resources.rs:147` `tool_text` maps every `isError`
   tool result to `-32602` invalid params, including `index_unavailable`, `busy` and `internal`, which
   `tool_contract::kind_of` would classify otherwise. `read_resource_uri` also returns
   `McpError::internal_error` (`resources.rs:252` `from_args`) for a path that fails the typed parse.
4. **Admission is taken before arguments are validated.** `server_handler.rs:48-56` classifies by tool
   name (`admission.rs:55` `WorkClass::of`), so a call with garbage arguments to `index_rescan`,
   `code_search` or `docs_search` waits for and holds a heavy permit, and a stream of them can starve real
   heavy work (`busy`). Validating through `strict::parse` before admission would turn them into instant
   `invalid_argument` results. Fuzz: tool cases with `type-swap` on heavy tools plus a concurrent valid call.
5. **`index_rescan` has no deadline as a task.** `tasks.rs:214`: the deadline arm is `if cancel_aware`,
   so a rescan that outlives 3 s detaches and holds its heavy permit until it finishes; `tasks/cancel`
   leaves it running by design (`settle_cancelled`). Repeated rescans are serialized by the lane but
   cannot be stopped. Fuzz: `fam_cancel` race variant on `index_rescan`.
6. **Tasks are created per slow call with no visible cap on retained finished tasks.** `tasks.rs:205`
   `manager.spawn`. Retention is rmcp's `TaskManager`; unknown `taskId` errors (`server_handler.rs:234`
   `get_task`, `255` `cancel_task`) echo the id through rmcp, not through this crate, so the bound above
   does not reach them. Fuzz: `fam_tasks` with a 100 KB `taskId` (reply line size invariant).
7. **`strict::shown` serializes the whole value before cutting it.** `strict.rs:212`
   `value.to_string()` allocates the full JSON of a 10 MB value to keep 48 bytes, once per mistyped field
   (`Kind::check` calls it for each offender, `strict.rs:294-345`). Cut while serializing, or bound by
   walking the value.
8. **`misplaced_objects` clones the whole argument map per candidate.** `strict.rs:165,185`: a
   megabyte-sized argument with object values in k string fields costs (k + 1) deep clones. Bounded by the
   number of declared fields, so low.
9. **Prompt text quotes the argument inside backticks.** `prompts.rs` `trace_symbol_text`: a symbol
   containing a backtick, newline or markdown ends the quoted span and injects instructions into a prompt
   the model will follow. The strings reach a model, not a shell, so this is prompt injection by whoever
   controls the prompt arguments; reject arguments with control characters or backticks.
10. **`cli_only.rs:59` echoes serde's error for the CLI-only commands** (`format!("`{name}`: {error}")`),
    which quotes the offending value whole. CLI sessions only, but the same bound applies; wrap with
    `echo::bounded_message`.
11. **`adapter::blocking` re-raises a body panic** (`adapter.rs:40` `resume_unwind`). Used for the
    non-answering paths; a panic there unwinds into the request handler. Every tool body goes through
    `blocking_answer` instead, so this is only a risk for a future caller. Fuzz: any `panic on stderr`
    finding.
12. **Engine echoes remain in `crates/basemind-engine`** (`git/file.rs:44,157,182,459`, `git/search.rs:245`,
    `git/show.rs:136,139`, `ops/code_search.rs:157-185`, `types/code.rs:209`, `by_path.rs:51` regex errors
    quoting the pattern): messages are now bounded on the way out by `tool_error`, but the engine still
    builds the large string and the CLI path does not pass through `tool_error`. Quote with a shared
    bounded helper at the source.
13. **Successful results that echo an argument** are not bounded by this change (only failures are).
    The fuzzer's `an oversized argument is echoed back` invariant checks both; run it to list the verbs
    that do so.
14. **`agent_inbox` `wait_secs` up to 40 s** (`agent_tools/types.rs`) legitimately exceeds the sweep
    deadline; the fuzzer allows 50 s for that call only. `cursor` on a marking read is refused before the
    store is asked, as intended.

## What the fuzzer checks, by class

| Class | Case family (`mcp_fuzz.py`) | Invariant |
|---|---|---|
| Panic / unwrap / index on caller data | every mutator and raw splice | no panic text in an answer, on stdout, or `panicked at` on stderr; server still alive |
| Unbounded allocation from a size | `big-string` (1 KB to 10 MB), `extra-keys`, `array`, `nesting`, 10k-deep raw nesting | answered within 20 s, answer under 400 KB, process alive after the batch canary |
| Echo of an argument (#893) | `big-string`, unknown 1 MB key, 1 MB method / URI / task id / id | no oversized argument in an answer, error text under 16 KiB, reply line under 464 KB |
| Missing length cap | URIs, prompt arguments, completion values, cursors | same as above |
| Error kind | every tool failure | `isError` carries `{error, retryable}` with a documented kind; a JSON-RPC error for a verb call is reported |
| Protocol robustness | `fam_*` | every stdout line one JSON-RPC message, requests with string ids answered, a ping answered after every input |
