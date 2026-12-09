# Public API panic audit

Static audit of the `pub fn` surface of `basemind-engine` (the `api` facade and every module the
`unstable-internals` feature opens, which the `basemind` crate enables) and of the `basemind` lib for
panics a caller can provoke through an argument. Method: a scripted scan of non-test code for
`unwrap`, `expect`, `panic!`, `unreachable!`, `todo!`, `unimplemented!` and `assert!` inside public
functions, then a read of every caller-driven `as` cast, slice, index and arithmetic expression on a
`limit`, `offset`, `line`, `end_line`, `depth`, `size`, cursor or `Duration` parameter. The dynamic
counterpart is `tests/api_stress_*.rs`.

Result: the engine has almost no explicit panics in its public functions; the one class a caller could
provoke was `Instant + Duration` overflow on a caller-supplied wait. Those are fixed.

## Fixed

Each `Instant::now() + wait` panics for a `wait` the clock cannot represent (`Duration::MAX`, or any
value past the platform's `Instant` range). They now use `checked_add`; a wait that does not fit waits
without a deadline, as the same function does for its untimed form. Each has a regression test next
to the code.

| Location | Public entry point | Test |
| --- | --- | --- |
| `crates/basemind-engine/src/permit_gate.rs:129` | `PermitGate::acquire_timeout(wait)` | `permit_gate_tests.rs` |
| `crates/basemind-engine/src/blob_gc_gate.rs:62` | `BlobGcGate::try_sweep(bound)`, `gc_scheduler::run_cycle(.., lock_timeout)` | `blob_gc_gate_tests.rs` |
| `crates/basemind-engine/src/daemon_lock.rs:733` | `DaemonLock::acquire_waiting(.., (wait, poll), ..)` | `daemon_lock_tests.rs` |
| `crates/basemind-engine/src/store_lock_backend.rs:95` | `WorkspaceLock::acquire(.., Some(wait))` of `FlockLock` | `store_lock_backend_tests.rs` |
| `crates/basemind-engine/src/git_history/open_wait.rs:16` | `GitHistoryIndex::open_within(dir, wait)` | `git_history/mod_tests.rs` |
| `crates/basemind-engine/src/lance/mod.rs:122` | `LanceStore::open_waiting(.., wait)` through `lock_open` | `lance/tests.rs` |

## Found, not fixed

Same defect class, left because the regression test needs a live child process or a running HTTP
transport, which this audit's constraints (no builds, no process spawning) cannot verify.

| Location | Public entry point | Defect | Suggested fix |
| --- | --- | --- | --- |
| `src/comms/singleton_probe.rs:134` | `force_terminate(pid, grace, ..)` (unix) | `Instant::now() + grace` overflows for `grace = Duration::MAX` | `checked_add`, loop while `deadline.is_none_or(\|d\| now < d)` |
| `src/comms/http_frontend.rs:701` | `await_http_ready(dir, timeout)` | `Instant::now() + timeout` overflows | `checked_add`; `None` waits without a deadline |
| `src/comms/singleton_endpoint.rs:208` | pipe `open(socket, wait)` (`pub(super)`, windows) | same | same |
| `src/comms/agents_hub.rs:525`, `:617` | `AgentsHub` inbox waits (`tokio::time::Instant + wait`) | `wait` reaches here from `waiting_read`, which clamps seconds to `u32::MAX` (about 136 years): overflow only on a 32-bit `Instant`; the daemon protocol also clamps | none needed unless the clamp is removed |

## Reviewed, no panic found

Read with extreme arguments in mind; each is covered by an `api_stress_*` case.

| Area | Locations | Why it holds |
| --- | --- | --- |
| `code_read` line spans | `engine/ops/code_read.rs` `read_span`, `cap_body` | `line == 0 \|\| end_line < line` refused first; `line > total_lines` refused; `line + count` is bounded by the file's length |
| Page cursors (`offset as usize`, `skip + n`) | `engine/ops/code_outline.rs:131`, `code_symbols.rs:203`, `code_refs.rs:684`, `refs/graph.rs:148`, `find_files.rs:337` | `skip` is added only to the length of a window taken after `skip`, which is empty for a forged huge offset |
| Ranked paging | `engine/ranked.rs:127`, `ranked_offset` | offset comes from `u32::try_from(..).unwrap_or(RANKED_DEPTH)`; `next = offset + items.len()` runs only with items |
| Grep context and cursor | `engine/ops/code_grep.rs:854`, `:369`, `:387` | `context` is `u32` widened to `usize`; the packed cursor is split with shifts; the byte-budget window always keeps one file |
| Range widening | `engine/ranges.rs` `widen`, `cut` | `saturating_sub` / `saturating_add`; `left == 0` returns early |
| UTF-16 column | `engine/positions.rs:13` | column clamped to the line length before slicing |
| Path helpers | `path.rs` `normalize_query_path`, `lexical_file`, `contained_file`; `path_filter.rs` | no indexing; refusals are `None` / `Err` |
| Line counting | `scanner_lines.rs` | `u32::try_from(..).unwrap_or(u32::MAX)` |
| Blame range | `git/mod.rs:697` | range validated by gix; `0` and inverted ranges are errors |
| Timeouts on `CallControl` | `call_control.rs:81` | `checked_add`; too large sets no deadline |
| `ScanCancel`, `CancelToken` | `scanner.rs`, `call_control.rs` | atomics only |

## Remaining explicit panics in public functions

All are internal invariants no argument reaches.

| Location | Construct | Invariant |
| --- | --- | --- |
| `crates/basemind-engine/src/lang.rs:268` `with_parser` | `expect("just inserted")` | the map entry was inserted on the previous line |
| `crates/basemind-engine/src/hashing.rs:25` `hex_buf` | `expect("32 bytes -> 64 hex chars")` | fixed-size input and output |
| `crates/basemind-engine/src/engine/cursor.rs:74` `Cursor::encode_in_memory` | `expect("encode in-memory cursor never fails")` | serialising a struct of integers and an optional segment into a `Vec` |
| `crates/basemind-engine/src/config/engine.rs:496` `with` | `unreachable!` | `read` ran exactly once |
| `crates/basemind-engine/src/embeddings.rs:273` `fake` | `expect("the fast preset exists")` | a test constructor |
| `crates/basemind-engine/src/store_layout.rs:646` `init_isolated_cache` | `expect` | test-support helper: temp dir creation |
| `crates/basemind-engine/src/engine/handle.rs:111` `Engine::equip` | `debug_assert!(workspace.set_events(..))` | debug builds only; a workspace equipped by two engines is a host bug, not an argument |
| `src/comms/agents_hub.rs:563`, `src/comms/accept_gate.rs:41` | `unreachable!` | internal state machines |

## Needs a breaking change to fix, or a decision

- `EngineBuilder::scan_threads` / `embed_threads` / `extract_threads` / `store_blocking_threads`
  take a bare `usize` and the pool is built lazily at first use. A width such as `usize::MAX` is passed
  straight to rayon's `num_threads`; whether that returns `ThreadPoolBuildError` (surfaced as a
  `ScanError`) or aborts on allocation is not verified here. `tests/api_stress_builder.rs` builds such an
  engine but does not run a scan on it. A clamp (for example to `4 * available_parallelism`) is
  behaviour-compatible; a typed width would be breaking.
- `Cursor` offsets are `u64` and are cast with `offset as usize` in the cursor consumers listed above.
  On a 32-bit target the cast truncates (no panic, a wrong page). Using `usize::try_from(..)
  .unwrap_or(usize::MAX)`, as `refs/graph.rs:63` does, is not breaking and would make them uniform.
- `SymbolDiffParams`, `CochangeParams` and others accept free-form revision strings; they are passed to
  gix, which returns errors, so they are not panic sources, but nothing bounds their length.
