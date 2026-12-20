# Pre-release hardening

Scripts under `scripts/hardening/` prove a release build has no memory, CPU, descriptor,
thread or process leaks, and that every MCP tool and its CLI command works, document RAG included.
They need Python 3.10+ and nothing outside the standard library.

| Script | Proves | Typical duration |
|---|---|---|
| `soak.py` + `analyze.py` | no growth in memory / fds / threads under load, quiet idle, clean shutdown, bounded data dir | load + idle + ~1 min (15 min for a short run, 1 h+ for a release) |
| `functional_sweep.py` | every verb tool and its CLI command answers with the expected structure; RAG finds planted facts, with filters | 1-3 min (`comms` build); 5-15 min first time on a `full` build (model downloads) |
| `leak_check.py` | no leaks in one-shot `basemind scan` (macOS `leaks`); no definitely-lost blocks (Linux valgrind); on a `system-allocator` build | 1-2 min for the fixtures (`leaks`); about 20 min under valgrind on a 4-core runner; longer with `--repo` |
| `monorepo_soak.py` + `analyze_monorepo.py` | a pinned large public repository with 20 worktrees and 30 sessions stays inside the memory cap, answers fresh and cheap, adds little disk per worktree and retires deleted worktrees | 15 min load plus the scan and the worktree setup (30 min to 2 h) |
| `selftest_monorepo.py` | the corpus pins parse, a worktree is set up as the scenarios assume, and `analyze_monorepo.py` fails each rule on the one measurement that breaks it | seconds |
| `selftest_analyze.py` | `analyze.py`'s rules fire on known-bad input and pass known-good input | seconds |
| `selftest_leak_check.py` | `leak_check.py` names a definite leak's owning frame, judges clean and uninspected reports, and fails a run killed at its timeout | seconds |
| `selftest_sweep.py` | the sweep's matchers read the shipped answer shapes, and its verdict fails a skip in a `full` build | seconds |

Build first, outside the repository's `target/` if you like:

```bash
cargo build --release --features comms        # the daemon + serve relay, no RAG
cargo build --release --features full          # adds documents, code_search, memory (heavy)
```

## Isolation and safety

Every basemind process the scripts start gets a fresh `BASEMIND_DATA_HOME` and `BASEMIND_COMMS_DIR`
under a new temp directory, every inherited `BASEMIND_*` variable is dropped (so
`BASEMIND_NO_AUTOSPAWN` is never set), and the scripts refuse to start a process whose data home or
comms dir is outside that temp directory or is the real per-user data home.

A process belongs to a run when its working directory, or (for a `basemind` binary) one of its
open files, lies inside the run's temp directory, or when it descends from such a process. The
daemon that `serve` auto-spawns is detached (re-parented to init), so parentage cannot find it, but
its cwd is the run's comms dir and it holds the run's `daemon.lock`; `serve` and CLI one-shots run
with the repo copy as cwd. (macOS does not expose another process's environment, so an environment
marker cannot do this job.) On exit, Ctrl-C, SIGTERM or an exception the scripts SIGTERM, then
SIGKILL, every process of their own run, re-checking ownership right before each signal. Another
session's process has nothing inside a fresh `mkdtemp` directory, so other basemind daemons on the
machine are never touched.

Raw output goes to `<polyrepo root>/reports/hardening/<kind>-<timestamp>/` (untracked) unless `--out`
says otherwise; outside the polyrepo it falls back to the system temp dir.

## Soak

```bash
python3 scripts/hardening/soak.py --binary "$CARGO_TARGET_DIR/release/basemind" \
    --duration 600 --warmup 120 --idle 180
python3 scripts/hardening/analyze.py reports/hardening/soak-<ts>/soak.ndjson
```

`--repo PATH` soaks a copy of another repository (default: `git clone --local` of this checkout's
HEAD into the temp dir; the original is never written); `--fixture` soaks the functional sweep's
generated fixture instead. For a release, run at least
`--duration 3600 --idle 600`.

What it does:

1. A direct CLI `basemind scan` of the copy (no daemon yet).
2. Opens the long-lived `main` MCP session (`basemind serve`, which auto-spawns the daemon) and picks
   targets from the index: a code file with two functions, one of them, a trait/interface/class, an
   imported module.
3. Loops for `--duration` seconds. Each cycle: every verb tool with realistic arguments (28-30 calls,
   including `code_search`, `docs_search`, `memory_save` / `memory_search`; a build without their
   feature answers "not compiled" and the tool is recorded once as skipped); an edit cycle that
   rewrites one file, adds one and deletes another under `hardening_soak/`, then `index_rescan` of
   those paths and a check that the new symbol is found and the deleted file's is gone; every
   `--full-scan-every` cycles a whole-workspace `index_rescan` and a CLI `basemind rescan` (forwarded
   to the daemon; a CLI `scan` refuses with exit 3 while a daemon runs); `--sessions-per-cycle` short sessions opened and closed, alternately by stdin EOF
   and by SIGKILL; and CLI one-shots (`status`, `code symbols`, `git log`, `code grep`). Edit contents
   repeat every `--content-period` cycles, so the set of distinct contents is fixed and a correct
   store stops growing once it has seen them all.
   After the first `--warmup` seconds of the loop it waits for the daemon's first catch-up to settle
   (no active scan, rescan or embedding pass in `index_status` and the daemon under `--settle-cpu`,
   default 0.02 of a core, for `--settle-quiet` seconds, default 20; bounded by `--settle-timeout`,
   default 900 s; the wait is not counted in `--duration`) and records how long it took in a `settle`
   record. The daemon runs with `RUST_LOG=info` and its `daemon.log` is copied into the output dir
   (the report names the path). An `index_rescan` answered busy is retried up to three times (0.5, 1
   and 2 s apart): each retry is a `rescan_retry` record and a counter, and a slot whose add rescan
   never succeeded is never deleted. Then it pauses for `--quiesce` seconds (default 45,
   not counted in `--duration`) with the `main` session connected and no calls: the quiescent
   thread baseline R4 compares the idle phase against.
4. Idle for `--idle` seconds: the `main` session stays connected, no calls.
5. Shutdown: close `main` by stdin EOF; start a throwaway MCP host process that runs `serve`, then
   SIGKILL the host (serve must exit on EOF); start a session and SIGKILL `serve` itself (the
   daemon must release that connection's descriptors); `basemind comms stop` (the daemon must
   exit); then a sweep for any process of the run still alive.

Every `--sample-every` seconds (default 5) a sampler thread records, for each process of the run
(daemon, serve, CLI one-shots, any child): RSS, physical footprint (macOS), virtual size, thread
count, open fd count, cumulative CPU time and its delta, and idle wakeups (macOS); for the daemon
and every `serve`, live threads counted by name (Linux `/proc/<pid>/task/*/comm`, macOS
`PROC_PIDTHREADINFO`; a pool's numbered members fold into one `name-#`); plus the data dir and
comms dir sizes, each also split by subdirectory six levels deep (`data_parts` / `comms_parts`,
apparent bytes), the data dir's Fjall journals per database (`data_journals`) and telemetry log
(`data_telemetry_bytes`), the daemon's descriptors by kind (`fd_kinds`, Linux and macOS), and a
census of live processes. macOS reads `proc_pid_rusage` /
`proc_pidinfo` through `ctypes`; Linux reads `/proc`; Windows (`winproc.py`) reads kernel32 / ntdll
through `ctypes`: working set as RSS, private bytes as the footprint R2 gates on, handles as fds.

Windows exposes neither another process's cwd nor its open files, so there each script copies the
binary under test into the run's temp root and a process belongs to the run when its executable
lies inside that root (the daemon re-executes the same copy), or when it descends from one.
`--inject-orphan` therefore proves R7 on macOS and Linux only.

### Pass rules (`analyze.py`)

"Long-lived" means the daemon and the `main` serve. Slopes are least-squares fits over the `load`
phase only (the first `--warmup` seconds of load are excluded), in units per minute.

| Rule | Fails when | Default threshold | Why this number |
|---|---|---|---|
| R0 | fewer than 20 post-warm-up samples for every long-lived process, fewer than 10 idle samples, no tool calls | 20 / 10 | a run that measured nothing must not pass |
| R-settle | the daemon's first catch-up did not settle within `--settle-timeout` | `--settle-timeout 900` | a baseline taken during the catch-up measures the catch-up: when it fails, no other rule is judged. R4's baseline starts after the settle; R6 and R8 judge only samples after it |
| R1 | more than one daemon pid seen before shutdown | 1 | a replaced daemon is a crash or a takeover; it also resets every slope |
| R2 memory | slope > 1 MiB/min **and** slope − 2·SE > 0 **and not** (second-half slope + 2·SE < 1 MiB/min) | `--mem-tol 1.0` | 1 MiB/min is 1.4 GiB/day for an always-on daemon: the smallest growth that would matter in practice and still clears sampling noise over a 10-minute window. The significance and plateau clauses let a cache that fills after warm-up and then levels off pass, while a noisy but steady climb still fails. On macOS the gate is the physical footprint (what Activity Monitor and jetsam count); RSS is judged too. For the daemon a climb is waived until #164 while its slope stays within the lsm-tree block-cache bound (below) and fails above it; the report and the CI summary mark it `waived` |
| R2f memory floor (daemon) | on a load phase of at least `--floor-min-minutes` (30): the 10th-percentile footprint of the last of four equal windows exceeds the second's, the floors rise monotonically, and the rise is over `--floor-tol` per minute between the window centres | `--floor-tol 0.25` MiB/min | a leak under 1 MiB/min is a few MiB over ten minutes, inside the sampling noise, so R2 cannot see it; a percentile floor ignores memtable sawtooth and scan peaks, and leaving out the first window lets a cache that fills and stops pass. 0.25 MiB/min is 360 MiB/day. Measured: a 45-minute soak of the daemon at c121971a had floors 235 / 252 / 275 / 282 MiB (+1.5 MiB/min); a rise within the lsm-tree block-cache bound is waived until #164, as for R2 |
| R3 fds | same shape; for the daemon on Linux and macOS the count net of its live Fjall table descriptors (R3t reports those and names the descriptor kinds that moved over load); on Windows the handle count net of the thread count | `--fd-tol 0.2` fds/min | one descriptor lost per five minutes; a per-call or per-session leak under this workload is several per minute. Each Fjall database keeps a descriptor per table it opened and closes it when a compaction deletes the table, so the count follows the tables on disk (R8 judges their growth): a local macOS soak at 2e23216a held 51 -> 54 descriptors, every added one a table file still on disk, while CI soaks counted 56 -> 65 under twice the load. A descriptor on a deleted table is not live and stays judged. A Windows handle count includes one handle per live thread, so a pool step reads as handle growth (soak run 44175503432: handles 234 -> 253 -> 233 beside threads 40 -> 61 -> 39 at baseline, load and idle, handles net of threads 192-196 throughout); R4 judges the threads. Windows cannot name descriptor kinds, so a slope over tolerance passes while the idle-phase floor holds within `--handle-slack 16` of the pre-load floor (run 45063099727: 200 -> 210 handles over 167k calls, table descriptors that follow the store's growth); a leak survives idle and exceeds it |
| R4 threads | the minimum thread count over the idle phase (after the 30 s settle) exceeds the minimum over the quiescent baseline (after the same settle) | `--thread-slack 0` | a leaked thread never exits, while a pool thread (tokio's blocking pool, a reaped worker) exits after its keep-alive once nothing is asked of it; both windows have the same sessions connected and every pool already created, so any thread left over is one load started and never ended. The load slope is reported, not judged: a demand-sized pool steps up at a concurrency peak, and a line fitted through a step reads as growth however bounded the pool is (soak run 44164201786: the daemon stepped 56 -> 61 once at minute 2.3 of load and fell to 38 within 10 s of idle) |
| R5 | max live processes of the run in the second half of load > max in the first half | 0 extra | sessions and one-shots are sequential, so the census is flat unless something accumulates |
| R5b | a closed session's `serve` did not exit, or is still sampled more than 15 s after it was closed | `--exit-grace 15` | |
| R6 | mean CPU of all the run's processes over the idle window (after a 30 s settle) | `--idle-cpu 0.01` (1 % of one core) | an event-driven daemon with connected but silent clients should be ~0; a busy-wait or a tight poll loop is several percent to 100 % |
| R6c | per daemon, the largest rise from an earlier to a later memory sample (footprint on macOS, else RSS) over the idle window after the 30 s settle; a fall is not judged | `--idle-swing-mib 256` | an idle daemon settles at its live data; a rescan or read-stack rebuild whose freed buffers the allocator keeps, or a transient decode that runs on its own, makes memory jump by GBs within a minute with no call in flight. The daemon returns freed pages to the OS (`allocator::release_unused_memory`) after every rescan and every eviction (idle workspace, git-history handle, hosted read stack, over-cap or idle), so a one-off drop as that trim lands in the idle window passes, and the band covers sampling noise and the small caches on the way back up, not a high-water mark |
| R6b (macOS) | idle wakeups/s summed over the run's processes | `--idle-wakeups 100` | 100/s is a 10 ms timer: catches a poll loop too cheap to show as CPU |
| R7 | any shutdown step whose process did not exit within the grace; the daemon holding more than 2 fds above its pre-session count after its serve was SIGKILLed; any process of the run alive after the final step | 10 s grace, `--fd-slack 2` | a `comms stop` answered `daemon_busy` is recorded in the step's detail; the daemon is not forced to stop |
| R8 | data dir slope over load, same shape as R2, with the Fjall journals (`*.jnl`) and `telemetry.jsonl` / `.1` left out | `--dir-tol 1.0` MiB/min | contents repeat, so after one period everything is already stored; anything still climbing is unbounded growth (unreclaimed blobs, LSM tables, vector versions, untrimmed logs). The journals and the telemetry log grow with every write whatever the content and are capped by size, not content, so they are judged by R8b instead: soak run 44164201786 failed R8 at +1.6 MiB/min, and a default-feature macOS repro of it grew only those (index journal +1.9 MiB/min, telemetry +1.0 MiB/min, every other subtree flat) |
| R8b | the largest Fjall journal set of one database, in the data dir or the comms dir, exceeds `--journal-mib`, or the telemetry log with its rotated generation exceeds `--telemetry-mib`, in any sample | `--journal-mib 192`, `--telemetry-mib 16` | telemetry rotates at `TELEMETRY_ROTATE_BYTES` (8 MiB) keeping one generation. Fjall 3.1 rotates the active journal at a memtable flush once it passes 64 MB and preallocates the next to 64 MiB; sealed journals are deleted once their memtables are flushed, and the index and memory stores force that flush at a `max_journaling_size` of 64 MiB (`FJALL_MAX_JOURNAL_BYTES`), as the comms agents store does (`JOURNAL_BYTES`): one preallocated active journal, sealed ones up to that cap and the 64 MB overshoot before rotation |
| R8c | comms dir slope over load, same shape as R2, with its Fjall journals left out | `--dir-tol 1.0` MiB/min | the comms dir holds the daemon's `daemon.log`, trimmed to 8 MiB only every ten minutes, and the agents store. A log line per call is unbounded growth between trims and a copy of the whole log at each one: soak run 44541580154 grew the comms dir 74 -> 115 MiB in 18 minutes (+4.2 MiB/min on Linux), 93% of it dependency INFO lines (lance per dataset load, commit and query plan, rmcp per session handshake) |
| R9e | an `index_rescan` still busy after its three retries | 0 | the retries are counted in the report (`rescan_retry` records), so a busy daemon stays visible |
| R9 | any transport error (no answer, dead server), any `isError` on a call expected to succeed, an edit not visible after `index_rescan`, a CLI one-shot exiting non-zero | 0 | the workload must have done what it claims |

Every threshold is a flag on `analyze.py`; a rerun with a different value must say so.

#### The lsm-tree block-cache waiver (#164)

Until lsm-tree evicts the blocks of tables a compaction deleted (#164), each Fjall database's block
cache fills with dead blocks up to its capacity, and the daemon's memory climbs with it however
little live data it reads. The owner waived that climb until #164 lands, within a stated bound: the
daemon may grow by no more than the block caches it holds for the soaked workspace, 296 MiB
(`--lsm-cache-mib`): the group index's 256 MiB (`INDEX_CACHE_CEILING_BYTES`), the memory store's
8 MiB (`MEMORY_CACHE_BYTES`), the git history's 16 MiB and the comms store's 16 MiB (`CACHE_BYTES`
in `crates/basemind-engine/src/git_history/mod.rs` and `src/comms/v2/store/open.rs`). R2 and R2f turn that capacity into a
slope bound over the window they judge: 296 MiB divided by the load minutes (16.5 MiB/min over the
18 judged minutes of a 20-minute soak, 6.9 MiB/min over the 43 of a 45-minute one). A daemon climb
at or under it passes as `waived`; one above it is more than the caches can hold and fails. R2 also
requires the measured rise (the median of the last tenth of the load samples less the median of the
first tenth) to fit in the 296 MiB, since a slope fitted over the window can understate a late step.
The waiver covers the daemon only (a `serve` holds no database), and over a short soak the bound is
loose, since the caches can fill within minutes. `--lsm-cache-mib 0` lifts it, which is how the
selftest's leak cases are judged and how #164 is closed.

Measured on the soak fixture before the waiver (hardening run 44748515889, 18 judged minutes): the
daemon's RSS climbed +4.7 MiB/min on Linux (913 -> 992 MiB), its footprint +4.8 MiB/min on macOS
(levelled off in the second half) and +4.1 MiB/min on Windows (616 -> 793 MiB), each rise inside
the 296 MiB the caches can hold, while the whole data dir, journals aside, is 31-42 MiB on disk.

#### The other growth the soak reported (#200)

Read from hardening runs 44549696936 (`ec67738c`, 4 judged minutes) and 44748515889 (`2e23216a`, 18):

- **Data dir (R8):** a warm-up, not a leak. Journals and telemetry aside, it grows 2.5-6 MiB over the
  first 4 minutes of load (+0.6 to +1.7 MiB/min) and is flat after it (-0.2 to +0.3 MiB/min per
  4-minute window on every OS). The 4-minute load at `ec67738c` judged only that warm-up and failed
  at +1.7 MiB/min; the 18-minute one passed with a levelled second half (+0.01 MiB/min on Linux).
- **Descriptors (R3):** the daemon's count steps up rather than climbing per call: on Linux
  56-58 through the first 11.7 minutes of load, then 57 -> 72 in one sample while the index
  database grew 2.3 MiB, 68-77 for the rest of load and 67 at idle. It does not move with the short
  sessions and CLI one-shots every cycle runs, and a SIGKILLed `serve` returns it to its count
  before the session. R3 judges it net of live tables; R3t names the kinds that moved.
- **Threads (R4):** no basemind thread grew. R4 passed on every OS in both runs (Linux: floor
  42 before load, 41 after). The `bm-watch` thread climbing 0 -> 7 in #200 came from the
  selftest's synthetic `thread-leak` case, whose invented thread is named `selftest-leak`; no
  basemind thread is named `bm-watch`.
- **Windows processes (R5):** the census counted system processes (`csrss.exe`, `winlogon.exe`,
  `dwm.exe`, `fontdrvhost.exe`) whose parent pid a run's process had reused, and the ownership
  check drops them; without them the maximum is 5 in both halves of both runs. The run's own
  children are a `git.exe` and its `conhost.exe`, each seen in a single sample.
- **`server_busy` (#217):** the soak saw none (0 of 171,724 calls). The functional sweep did: a
  `docs_search` past its 180 s deadline kept the heavy-admission slot, and every later `docs_search`,
  `index_rescan` and CLI `code_search` was refused.

### Reading a failure

The report (`soak.report.md` beside the NDJSON) lists each rule with the measurement it judged,
then per-process start/max/end tables for warm-up, load and idle, and per-tool call counts and
latencies.

- **R4 fails:** the detail names the thread names whose count rose from the baseline floor to
  the idle floor.
- **R2/R3 fail:** the detail shows the slope, its 2·SE band and the second-half slope. Plot the
  series to see whether it is linear (leak) or a late step (a cache filling: rerun with a longer
  `--warmup`; if it still fails, the cache is unbounded). For fds on macOS, `lsof -p <pid>` on a
  kept run (`--keep-temp`) shows what accumulates. To name what holds the memory, soak a
  `system-allocator` build through a wrapper that execs it with `MallocStackLogging=lite` (setting
  it for `soak.py` itself crashes Python) and diff two `malloc_history <pid> -allBySize` snapshots
  by stack. On a fast macOS host the daemon's index memtables are the usual climb: rescans rewrite
  `refs_by_def` / `refs_by_path` rows at several MiB per minute, each keyspace's memtable rotates
  at its `KEYSPACE_MEMTABLE_BYTES` size (8 MiB accounted, about twice that on the heap) and a
  sealed memtable is freed one rotation later, so the footprint levels off only after the second
  rotation, 5-8 minutes into load (a local comms soak at bbe14d7a: about 100 MiB from minute 5 of load on).
- **R8 fails:** the R8b detail names the data-dir subtrees that grew most over load; `data_parts`
  in each `dir` record has the series.
- **R3 fails:** the R3t detail names the descriptor kinds whose count moved over load (`fd_kinds`
  in each daemon `proc` record: the Fjall or Lance store a file lies in, its live tables, a file
  Linux marks deleted, sockets and pipes by type), so a store that keeps deleted files open shows as
  `<store> (deleted)`.
- **R6c fails:** the detail gives the low and high sample. Match their times to the daemon log (`rescan`, `shed idle` lines): a jump after a rescan means a path that frees a large transient without `allocator::release_unused_memory`; a jump with no log line is a background task (embedder load, git-history sync) to attribute with `footprint -p <pid>` / `vmmap` at the high sample.
- **R6 fails:** the detail names the busiest process. `sample <pid> 5` (macOS) or
  `perf top -p <pid>` (Linux) during the idle phase shows the spinning stack.
- **R7 fails:** the detail lists survivor pids and argv. A `child:` role is a process basemind
  spawned and never reaped.
- **R9 fails:** the first failing call and its arguments are in the detail; all failures are `call`
  records with `ok: false` in the NDJSON.

`selftest_analyze.py` writes synthetic NDJSON for a healthy run, a cache that levels off after
warm-up, an hour-long run whose cache fills and holds, an hour-long 0.5 MiB/min climb (fails R2f only) and a 3 MiB/min climb (both judged with the #164 waiver lifted), a daemon climb inside the block-cache bound (passes, waived), one past it and a climbing `serve` (each fails R2), a thread pool that steps up mid-load and is reaped at idle (passes), a thread leaked per minute (fails R4), a journal and telemetry log filling under their bounds (passes), a journal past its bound, a comms journal past it, a store climbing outside them and a comms dir climbing (each fails R8), a busy idle, an idle memory swing (fails R6c), a single idle memory drop (passes), an fd leak, live table descriptors climbing (passes), a daemon pid reused by a process that counts no tables (passes) and an fd leak beside flat tables (fails R3), a leaked child and an empty run, and checks
that `analyze.py` passes the healthy and bounded ones and fails each of the others on exactly the rule it targets.
`soak.py --inject-orphan` leaks a detached `sleep` (cwd: the run's temp root) before the survivor sweep, so a
real run proves R7 fires.

## Functional sweep

```bash
python3 scripts/hardening/functional_sweep.py --binary "$CARGO_TARGET_DIR/release/basemind" --features full
```

Builds a fixture repository (Rust + Python, two commits, an uncommitted edit) with five documents,
each carrying one invented fact: Markdown, HTML, a hand-written text-layer PDF, an `.eml` and an
`.ipynb`. It scans, waits (up to `--docs-timeout`) for documents to become searchable, then makes
one call per case over MCP and runs the matching CLI command with `--json`, asserting structural
fields of the JSON answer (the CLI's `--json` and the MCP text block, which is encoded per tool, ADR-0053,
and read back by `wire_decode.py`): the outline lists `compute_total` with a 1-based line, `code_refs`
finds callers, implementations, importers and a definition, `git_log` / `git_blame` / `git_diff`
show the fixture's history and edit, `memory_*` round-trips a note. For each planted question `docs_search` must return
the planted document among the top five with the answer in its text; a `mime_type` filter must keep
the PDF fact and an excluding filter must drop it.

A case answering that its Cargo feature is not compiled in is a counted skip. The run fails when any
case fails, when nothing passed, when the server advertises a verb tool the sweep did not call, or
when `--features full` (every feature compiled in) skipped a case. `selftest_sweep.py` runs the
matchers on answers in the shipped shapes (`code_grep` hits grouped by file and symbol, `code_refs`
hits by file) and the verdict on synthetic outcomes.

## One-shot leak check (macOS, Linux)

```bash
cargo build --release --bin basemind --features "<features>,system-allocator"
python3 scripts/hardening/leak_check.py --binary "$CARGO_TARGET_DIR/release/basemind" [--repo .]
```

Runs `basemind scan` under the platform's checker (`--tool` overrides) with `RAYON_NUM_THREADS`
pinned (`--threads`, default 4) on the fixture (code and, on a `documents` build, the documents),
on two scale fixtures (Rust + Python, 60 and 600 files per language) and optionally a clone of
`--repo`. `--cmd status` adds more one-shots. The full checker output, with stacks, is kept per run,
beside `leaks.report.md` and `leaks.json`. A run fails on any leak, on a run the checker could not
inspect, and on a run killed at `--run-timeout` (default 3000 s): `leaks --atExit` (with
`MallocStackLogging=1`) on macOS counts every unreachable block, `valgrind --leak-check=full` on
Linux every "definitely lost" one. Windows has no checker wired up.

The targets go in parallel, `--jobs` at a time (default one per core), and each runs its `scan`
before its `--cmd` one-shots, which read what the scan indexed: valgrind serialises a process's
threads onto one core, so the wall time is the slowest target's, not the sum. Before them a native
`basemind lang install` fills one grammar cache that every run shares
(`TREE_SITTER_LANGUAGE_PACK_CACHE_DIR`, a temporary directory unless already set), so no checked run
downloads grammars. valgrind runs with `--undef-value-errors=no`, since only leaks are judged, and
`--fair-sched=try`.

The binary must use the system allocator (`--features system-allocator`, never shipped); the
script refuses a mimalloc build. Neither checker sees mimalloc's heap: it maps its own pages and
registers no malloc zone, so a Rust-heap leak is invisible, and `leaks`, which looks for pointers
only in malloc zones, stacks and globals, reports every C block a Rust value owns as unreferenced.
On the shipped allocator a `code-intel-stack` scan reported 1,750 "leaks" (300 KB), all
tree-sitter state reachable from process-lifetime owners: the per-thread parser pool, the
per-language query caches, and the stack-graph engines (`intel::stackgraph::ENGINES`; the Python
`.tsg` compiles 132 stanza queries plus one combined query). The same scans on the system
allocator report 0, and a build that forgets seven vectors at start-up reports exactly 7.

## Large-monorepo soak (`monorepo_soak.py`)

The soak above runs on a generated fixture; nothing in it reaches the scale the group index was built
for. `monorepo_soak.py` soaks real repositories, pinned to a commit in `scripts/hardening/large_repos.tsv`:

| Name | Files | Languages |
|---|---|---|
| `llvm-project` | ~150 k | C++, Python, shell |
| `kibana` | ~100 k | TypeScript, JavaScript, SCSS |
| `tensorflow` | large | Bazel, Python, C++ |
| `terraform-provider-aws` | large | Go, HCL |

The pins are fetched by `fetch_large_repo.sh`, which calls the `harden_fetch` function of
`scripts/harden_fetch.sh`: the fetch `scripts/harden.sh` pins its canary repositories with, not a second
one. The clone is shallow (depth 1), hooks are off and nothing in it is run. Move a pin deliberately, in its own
commit.

The main checkout is whole and scanned once. The run then adds 20 linked worktrees, each checking out only the
directories its row names (twenty whole copies of a 150 000-file tree do not fit a runner's disk) and carrying two
branches, `soak-<i>-a` and `soak-<i>-b`, so a worktree has a distinct file per branch and one file, `soak_shared.py`,
that all of them hold. Each worktree gets a session of its own, opened one after another so that the bytes it adds
are its own; ten more sessions share worktrees, for 30 in all. The run fails when a worktree holds fewer than 50
files, so a directory that moved upstream is noticed, not soaked empty.

Under 15 minutes of load (the sessions loop over cheap tools: `index_status`, `find_files`, `code_symbols`,
`code_grep`, `code_read`, `code_outline`, `code_refs`, `git_log`) three scenarios run:

1. **Save fan-out.** `soak_shared.py` is saved in one worktree ten times while the other 19 hold the same file.
   Each save is an explicit `index_rescan` (its latency is the per-save cost; the files the data home rewrote since
   are the bytes written, attributed to the store that wrote them — `index.fjall`, `lance`, `code-lance`, `blobs`,
   `workspaces`, `git`, `comms` — so the M2 verdict names the largest) and then a second edit nobody rescans, polled
   until `code_symbols` finds it (the staleness of the watcher path).
2. **Branch switch.** All 20 worktrees run `git switch soak-<i>-b` at the same instant; each session is polled until
   its answers name the new branch's symbol and no longer the old one.
3. **Retire.** Five worktrees are closed and removed, then `basemind cache gc` times how long the sweep takes and how
   many of their workspaces it reaps.

Beside them the sampler of `soak.py` records the daemon's RSS and the data directory, and a watcher counts every
rewrite of an `index.msgpack` under the data home (its bytes, from its mtime, polled every 0.5 s) and reads the
daemon's own storage-write counter.

`analyze_monorepo.py` judges the NDJSON. Every threshold is a flag; the defaults come from the 0.34.0 live-check
decision (#166): a save costs at most 200 ms, an added worktree adds at most 75% of the first scan
(`MAX_ADDED_WORKTREE_PERCENT` in `tests/harden/worktrees.rs`, the bound of #267), and the daemon's peak RSS is
1024 MiB plus 128 MiB for every live workspace. The per-workspace term is deliberate: the pool may not shed a read
stack a connection is serving, so a 20-worktree soak keeps 20 of them resident by design, and a flat ceiling would
fail the design rather than a regression. The share is the ratchet: the measured marginal cost is 88–118 MiB per
workspace on the four pinned repositories, so 128 MiB fails a build that grows it.

| Rule | Measures | Threshold |
|---|---|---|
| M1 daemon RSS | peak resident set of the daemon over the run | <= 1024 MiB + 128 MiB per live workspace (3584 MiB at 20) |
| M2 per-save cost | p95 of an `index_rescan` of the shared file, with 19 sibling views | <= 200 ms |
| M3 bytes per added worktree | the largest growth of the data home when a worktree first answers, as a share of the main checkout's first scan | <= 75% |
| M4 data dir slope | MiB/min the data directory grows under load, journals and telemetry excluded (same fit as R8) | <= 2 MiB/min unless levelled off |
| M5 lock waits | p99 of `index_status` under 30 sessions (a cheap call waits only on a lock or admission), and the share of calls answered busy | p99 <= 2000 ms, busy <= 1% |
| M6 call errors | calls that fail under load | <= 1% |
| M7 answer staleness | slowest time until a watched edit, and a concurrent branch switch, is answered | <= 30 s, <= 60 s; none unanswered |
| M8 view retire and sweep | `cache gc` after removing 5 worktrees | exit 0, <= 120 s, all 5 workspaces reaped |
| M9 `index.msgpack` written | per hour of load: the polled `index.msgpack` rewrites (a lower bound) and the daemon's total bytes written to storage (an upper bound, `/proc/<pid>/io` `write_bytes` on Linux, rusage disk I/O on macOS) | <= 4096 MiB/h; fails when the lower bound is over, passes when the upper bound is under, otherwise "not measured" |
| M10 no survivors | processes of the run after `comms stop` | none |

The daemon exposes no counter for lock waits, `read_index` calls or the bytes of one file map, so the soak reports
what it can observe from outside: call latency (M5), and the data home's files modified since a save (the "MiB
rewritten per save" in M2's detail). Polling can miss rewrites that land between two polls, so M9 never judges the lower bound as the volume: it fails
only when even the lower bound is over the ceiling, passes only when the daemon's whole write total is under it, and
otherwise (no counter on the host, or the daemon wrote more than the ceiling across all its stores) reports "not
measured", which neither passes nor fails the run. M9's 4096 MiB/h is a ceiling for a first run; once a run's number is recorded,
lower it toward that number plus its noise. Revisit M2 and M7 the same way.

Run one repository by hand (Linux or macOS; the first scan of llvm-project alone takes the better part of an hour):

```bash
python scripts/hardening/monorepo_soak.py --binary target/release/basemind --name llvm-project --duration 900
python scripts/hardening/analyze_monorepo.py reports/hardening/monorepo-llvm-project-*/monorepo.ndjson
```

The workflow's `monorepo` job runs the four repositories as a matrix on `ubuntu-latest`, nightly and on demand
(`-f monorepo_minutes=30` lengthens the load), never on a pull request or a push. It is in the same workflow run as
the `harden` legs, so the release gate (`.github/scripts/require-green-ci.sh`), which needs a scheduled or dispatched
`hardening` run to succeed, needs the monorepo soak to pass too. It uploads `hardening-monorepo-<name>` with
`monorepo.ndjson`, `monorepo.report.md` and `verdict.json`.

## Stack-graph ruleset sweep (`tests/tsg_sweep.rs`)

`tsg_sweep_<lang>` (`java`, `csharp`, `go`, `bash`, `starlark`, `hcl`, `terraform`, `proto`, `python`) walks a
checkout of real code, calls `resolve_stackgraph_detailed` on every file of the language and prints
a table of files per outcome (`ok`, `timeout`, `node_cap`, `non_utf8`, `error`, ...) with the first
failing paths, and the share of references resolved in-file. Hidden directories and files over 2 MiB are
skipped. A `failure causes` section follows the table: failing files grouped by reason and the engine's failure detail (build or stitch error, budget counters, first syntax error as `line:column`), digits folded so counters and sizes share a group, most frequent first with one example path. `resolve_stackgraph_diagnosed` supplies the detail; nothing is stored, so the cache is unchanged. The HCL and Terraform sweeps both match `.hcl`, `.tf` and `.tfvars`. Rust and C have no stack-graph ruleset, so they have no sweep. The tests are `#[ignore]`d; `BASEMIND_TSG_CORPUS_<LANG>` names the checkout, and a
test without it prints a skip message and passes.

```bash
BASEMIND_TSG_CORPUS_GO=/path/to/go cargo test --features code-intel-stack \
  --test tsg_sweep tsg_sweep_go -- --ignored --nocapture
```

Each test asserts a ceiling on the percentage of degraded files, read from a `CEILING_<LANG>`
constant at the top of the file. The ceilings start permissive (100) and are ratcheted down to the
measured rate plus a small margin after each language's first sweep. Pin each corpus by commit so
rates compare run to run: `scripts/hardening/tsg_corpora.tsv` pins one public repository per
language, and `scripts/hardening/fetch_tsg_corpus.sh LANG DEST` fetches it at that commit and prints
the sweep command. Corpus-run recipe: fetch the pinned checkout (`fetch_tsg_corpus.sh csharp /tmp/tsg-csharp`), run
`BASEMIND_TSG_CORPUS_CSHARP=/tmp/tsg-csharp cargo test --features code-intel-stack --test tsg_sweep tsg_sweep_csharp -- --ignored --nocapture`,
read the `failure causes` list to categorise the `error` files, then set the language's `CEILING_<LANG>`. `BASEMIND_TSG_CEILING_<LANG>` (a percent) overrides a language's ceiling for one run, and a malformed value fails the run.
`scripts/hardening/tsg_sweep_all.sh [DEST [LANG...]]` fetches every pinned corpus (or the named languages) into one
directory and prints one sweep command each. The ruleset robustness fixes (#862, #836) use this sweep to measure
their effect.

## Cross-file edge precision sample (#861, #863, #866)

`scripts/hardening/grade_cross_file_edges.py` grades the cross-file joins of Terraform (module directories), Go
(package selectors) and Starlark `load()` / Bash `source`. It scans a corpus into a throwaway data home (the
corpus is only read), asks `basemind code refs` for the callers of each declared symbol, keeps the rows in another
file than the definition that are not `name_only`, and prints a seeded sample (40 by default) as a markdown table
with an empty `grade` column. Read each row's use and definition lines, write `ok` or `wrong`; precision is the
share of `ok` rows. The tool needs a release binary and the pinned corpora of `tsg_corpora.tsv`:

```sh
cargo build --release --features code-intel-stack          # the binary the sampler drives
scripts/hardening/tsg_sweep_all.sh /tmp/tsg-corpora hcl go starlark bash
for lang in terraform go starlark bash; do
  corpus=$lang; [ "$lang" = terraform ] && corpus=hcl      # the Terraform sample reads the `hcl` corpus (terraform-aws-vpc: its examples call the root module by relative path)
  python3 scripts/hardening/grade_cross_file_edges.py --binary target/release/basemind \
    --corpus "/tmp/tsg-corpora/$corpus" --language "$lang" --samples 40 --seed 1 \
    --out "/tmp/edge-precision-$lang.md"
done
```

Paste each graded table (and the precision it gives) into the issue it answers: #861 Terraform, #863 Go, #866
Starlark and Bash. The corpora are pinned commits and the seed is fixed, so a rerun samples the same rows.

## CI (`.github/workflows/hardening.yaml`)

The workflow runs the whole pass on `ubuntu-latest`, `macos-26` and `windows-2022` (the image the
Windows release is built on): selftest, functional sweep, soak plus `analyze.py`, and the leak
check (`valgrind` on Linux, `leaks` on macOS; on Windows a visible notice says it was skipped).
It runs nightly, on a pull request or a push to main that touches `scripts/hardening/**` or the
workflow (10-minute soak), and on demand:

```bash
gh workflow run hardening.yaml --ref main -f soak_minutes=60 -f features=full
gh workflow run hardening.yaml --ref main -f inject_orphan=true   # R7 must turn every Unix leg red
gh workflow run hardening.yaml --ref main -f soak_self=true       # soak a clone of this repository
```

CI soaks the generated fixture (`--fixture`): a `full` scan of this repository did not finish in
30 minutes on the Linux and Windows runners.

The binary is `cargo build --release --features <features>`. When `full` (what ships) fails to
build, the leg fails; for any other requested set it retries with `comms` and says so in a warning
and in the summary title. A leg fails when any step
fails: a selftest case (`selftest_monorepo.py` included), a sweep case, a soak rule, or a leak. Each leg writes a table (rule,
value, threshold, verdict) to the run's summary page and uploads its report directory as the
`hardening-<os>` artifact, also on failure: `selftest/`, `sweep/sweep.report.md`,
`soak/soak.ndjson` with `soak.report.md` and `verdict.json`, and `leaks/` with the raw checker
output. Read a failure from the summary row first, then the matching report as described above.

## Not covered

- Windows: no one-shot leak check, no idle-wakeup counter (R6b), and `--inject-orphan` cannot
  anchor its sleeper to the run.
- The large-monorepo soak runs on Linux only in CI and not at all on Windows, and its added worktrees are sparse.
- The daemon's own idle reap (10 minutes after the last client) is not waited for; `comms stop` is
  the shutdown exercised.

## Harden harness baselines

`scripts/harden.sh` (the `tests/harden.rs` real-OSS canary harness) ends by comparing each repository's
scan time and git-history build time with `benchmarks/harden-baselines.json`. Baselines are keyed by a
machine label (`BASEMIND_HARDEN_MACHINE`, else `github-ubuntu-latest` on a GitHub-hosted Linux runner
or `apple-m4`) and by the cargo features they were measured with, because a CI runner and an Apple M4
time different things. With no baseline for the current machine and features the script prints the
measured numbers as a candidate entry and passes. With one, a time more than `threshold_pct` (20) and
`min_abs_ms` (500) over it prints `REGRESSION` and a GitHub `::warning::`; it fails the run only with
`BASEMIND_HARDEN_BASELINE_STRICT=1`, as shared runners vary by about that much run to run. To accept
new numbers, paste the candidate entry over the machine's `repos`. The comparison is
`scripts/harden_baseline.py`, tested by `scripts/tests/test_harden_baseline.py`.

Each repository's record in `results.ndjson` carries the data a slow scan is attributed from:

| field | meaning |
|---|---|
| `scan_elapsed_ms` | wall time of the cold scan |
| `phases` | `{phase, millis, peak_bytes}` per scan phase of the cold scan, in run order |
| `rescan_elapsed_ms`, `rescan_phases` | wall time and phases of a second scan with nothing changed (the warm no-change rescan) |
| `scan_cpu`, `rescan_cpu` | `{user, sys}` CPU seconds the process spent in each scan; absent off Unix |
| `peak_rss_bytes` | the process's peak resident set after both scans |

The baseline comparison reads `scan_ms`, `git_build_ms`, `rescan_ms`, one `phase.<name>.millis` per
phase, the CPU keys (`scan_user_ms`, `scan_sys_ms`, `rescan_user_ms`, `rescan_sys_ms`) and `peak_rss_mb`
from these. A baseline compares only the keys its entry lists, with the same `threshold_pct` and
`min_abs_ms` (`min_abs_mb`, 256, for memory), so an entry without the newer keys keeps working and a candidate entry lists every key
to paste. The nightly job summary tabulates each repository's phases (wall time, share of the scan,
peak bytes) and the warm rescan, and uploads `results.ndjson` as `hardening-scan-timing-<os>`
together with a Chrome trace when a build writes one to `BASEMIND_TRACE`.

## Verb budgets and precision

`scripts/harden.sh` also runs the verb pass (`tests/harden/verbs.rs`) when `BASEMIND_HARDEN_VERBS=1`,
once per full run, on this checkout. A table of golden queries per tool runs against the repository's
own index: exact paths and symbols, line numbers read from the files on disk, closed answers counted
for false positives and false negatives, the resolution class of every `code_refs` call site, and the
call sites an unpinned `code_refs` leaves at `name_only` where a pinned definition grades them. Each
case then runs 15 timed calls for its p50 and p95. The record is `verbs.ndjson` beside `results.ndjson`
in the harness root; the nightly job uploads both.

```bash
BASEMIND_HARDEN_VERBS=1 BASEMIND_HARDEN_SKIP_SUITE= ./scripts/harden.sh        # every repository, then the verbs
BASEMIND_HARDEN_REPO="$PWD" BASEMIND_DATA_HOME=/tmp/bm-verbs BASEMIND_COMMS_DIR=/tmp/bm-verbs-comms \
  BASEMIND_HARDEN_VERBS_RESULTS=/tmp/verbs.ndjson \
  cargo test --release --features full --test harden -- --ignored --nocapture --exact verbs::harden_verbs
python3 scripts/harden_baseline.py /tmp/basemind-harden/results.ndjson --verbs /tmp/verbs.ndjson
```

A wrong answer fails the run. `scripts/harden_baseline.py` compares the timings with the `verbs` object
of the machine's entry in `benchmarks/harden-baselines.json`; on a machine without one it prints the
measured cases as a candidate to paste in. The budgets the timings are held to are in
`basemind manual tool-call-budgets`.

`BASEMIND_HARDEN_VERBS_GATE=1` (the nightly `hardening harness` job sets it) turns the verb timings into
a gate: a p50 or p95 more than `verbs.gate_pct` (100) over its baseline, and more than `verbs.min_abs_us`,
fails the run, as does any wrong or robustness answer. The `verbs.threshold_pct` (50) bound stays the
warning; the gate is the looser tolerance a noisy shared runner does not cross by chance. A machine
entry without a `verbs` object gates nothing.

### Recording and comparing per-verb and sweep baselines

Each machine entry of `benchmarks/harden-baselines.json` has `repos` (scan timings), `verbs` and
`sweeps`. `verbs` and `sweeps` are empty until the owner records them on a quiet machine of that class;
no number in the file is estimated, and an empty or absent object compares nothing. To record:

1. Run the verb pass and the concurrency sweep on an otherwise idle machine, with the same cargo
   features as the entry:

   ```bash
   BASEMIND_HARDEN_VERBS=1 BASEMIND_HARDEN_SKIP_SUITE= ./scripts/harden.sh
   python3 scripts/hardening/concurrency_sweep.py --binary target/release/basemind --out /tmp/conc
   ```

2. Print the candidate entries. A machine label or feature set without an entry prints them and passes:

   ```bash
   python3 scripts/harden_baseline.py /tmp/basemind-harden/results.ndjson \
     --machine my-box --features full --verbs /tmp/basemind-harden/verbs.ndjson --sweep /tmp/conc/concurrency.json
   ```

3. Paste the printed `verbs` object (`{repo: {case: {p50_us, p95_us}}}`) and `sweeps` object
   (`{"concurrency": {"calls_per_s": N}}`) into the machine's entry. Repeat the run a few times and
   record the median.

To compare, run the same command against a machine that has an entry. A verb percentile past
`verbs.threshold_pct` and `verbs.min_abs_us` prints `REGRESSION`; with `--gate-verbs` one past
`verbs.gate_pct` fails. Sweep throughput (`calls_per_s`, calls answered divided by the sweep's
`--seconds`) more than `sweeps.threshold_pct` (30) below its baseline prints `REGRESSION`, and fails
only with `--strict`. Higher is better for the sweep, so a rise is never flagged.

### Robustness

The same invocation runs a robustness pass (`tests/harden/robustness.rs`, `verbs::robustness::harden_robustness`)
on throwaway fixture repositories, not on this checkout. Every tool of the verb table is called against an
empty root that was never scanned, a root scanned and then edited and deleted on disk (a stale index), and a
populated root holding a multi-megabyte file, a binary file, a file that is not UTF-8, an empty file, a
one-line megabyte, a non-UTF-8 file name, symlinks (valid, dangling, looping, and pointing outside the
root) and a file outside the root. Each tool also gets its bad arguments (a missing, empty, absolute,
traversing or replacement-character path, an unknown argument, a bad cursor, regex, relation, lane or
revision, an inverted or oversized span, a wrong type). Ten calls, including two rescans, then overlap a
rescan of the populated index, three times over.

A call passes when it answers (with or without a `notice`) or is refused with a typed error the case
allows (`invalid_argument`, `unavailable`, `index_unavailable`, `busy` or `cancelled`, read from
`structuredContent.error` or the JSON-RPC code). It fails on an `internal` error (a panic), an error with no
kind, a timeout, a transport failure, an answer where a refusal is required, and the content of the file
outside the root. A record per case, `<tool>:robust_<state>_<case>`, goes to `verbs.ndjson` without timings.

## Engine disagreement dump (Python resolution)

`basemind_engine::intel::edge_diff` grades the resolved edges two engines write for the same files:
`both`, `only_a`, `only_b`, `same_use_different_def` (the use binds to definitions starting at
different bytes) and `range_only` (same definition start, different end). It renders one TSV per
class (`class`, `path`, `use_start`, `use_end`, `a_def_*`, `b_def_*`), a summary of each engine's
wall time, peak RSS, file count, failed-file count and edge count plus the class counts, and a
seeded sample of rows for manual review (`Disagreements::sample`, same seed, same rows).

Measurement protocol:

1. Run each engine over the same corpus in its own process, so one RSS high-water mark is not shared.
2. Write each process's edges per file, then grade them with `classify` or `Disagreements::add_file`.
3. Draw 60 rows of `only_a` and 60 of `only_b` with a fixed seed and judge each by reading the source;
   record the number wrong per side.
4. Describe the corpus generically (language, file count, size class), record the summary under
   `benchmarks/`, and commit no private path or source text.

### Python resolver modes (`[code_intel] python_resolver`)

Compare `stackgraph` (stack graphs) with `ruff` (ruff's semantic model) in two steps; neither step has a
recorded result yet.

1. Cost: `scripts/bench_python_resolver.sh <corpus-dir> [runs]` scans a copy of the corpus under
   `precise_resolution = false` (`locals`), `stackgraph` and `ruff`, each run in its own process and data
   home, and prints wall seconds and peak RSS per run. A mode's resolve cost is its rows minus the
   `locals` rows. Use a binary built with `--features code-intel`; a build without
   `code-intel-python` runs `ruff` as `stackgraph`.
2. Edges: scan the corpus once per mode with the two configs, read each file's `intra` edges from
   its resolution blob (no command dumps them yet; it is a small harness over the store), and grade
   them with `edge_diff` as in the protocol above (`a` = `stackgraph`, `b` = `ruff`). A use on which only
   one engine has an edge, or the engines disagree on the definition, is judged by reading the
   source.

### Python resolver gate (`hybrid` and `ty`)

`stackgraph` stays the default Python engine. `hybrid` and `ty` are explicit opt-ins
(`[code_intel] python_resolver`), so this gate measures their cost and precision; it does not decide a
default switch. Measured on pallets/flask (83 files, one process per engine, seed 11): stackgraph 1028 ms /
326 MB peak RSS; hybrid 1191 ms / 379 MB (+16% RSS, 1.16x wall; pool size 1 and 2 give the same RSS, so the
overhead is ty's fixed resident state beside the stack graph); ty alone 219 ms / 77 MB. A rerun with ty 0.0.25
(stackgraph 1856 ms / 572 MB, hybrid 1554 ms / 586 MB, ty 199 ms / 63 MB, seed 11) gives ty 11% of
stackgraph's RSS and hybrid +2.5%. Its 60 + 60 sample, graded by reading the source: names ok / wrong /
missing 53 / 5 / 2 for stackgraph and 55 / 0 / 1 for hybrid and ty; attributes 24 / 11 / 25 for stackgraph and
52 / 0 / 2 for ty. ty keeps 18 of the 19 in-file attribute edges stackgraph gets right; stackgraph's wrong
attribute edges point at unrelated locals and parameters that share the identifier.

1. Golden edges (`ty_gate_tests.rs`): `cargo test -p basemind-engine --features code-intel-ty ty_`
   resolves one synthetic case per error class of the stack-graph rules (`self` and `cls`, an import's own
   name, same-named locals, keyword arguments, fixture parameters, loop-carried definitions, comprehension
   and class scopes, `global` and `nonlocal`, `with`/`except`/`for` targets, walrus, `match`, PEP 695,
   `try`/`except ImportError`, augmented assignment, several `import a.*`). ty must match every edge, and a
   wrong edge fails with its case and location. The attribute cases (`self.x`, instance, inherited and
   class methods, and the two cross-file chains `pkg.mod.f()` and `Widget().draw()`) run with the rest. The ty
   database holds one module, so the cross-file cases pin that no edge lands on the import; resolving the
   far side needs a database with sibling modules.
2. Engine disagreement and budgets on a large tree: build
   `cargo build --release --example python_resolver_dump --features code-intel-ty`, then
   `corpus="$(bash scripts/fetch_python_corpus.sh)"` (pallets/flask 3.1.0 into `target/python-corpus/flask`;
   `BASEMIND_PY_CORPUS_DIR` or an argument moves it), then
   `bash scripts/measure_python_resolver.sh "$corpus" /tmp/ty-gate --sample 60 --seed 11`. It runs `stackgraph`,
   `hybrid` and `ty` in separate processes, grades each pair with `edge_diff` (the attribute split of the
   single-engine classes is `attribute_only_a.tsv`/`attribute_only_b.tsv`) and checks: `ty` peak RSS at most
   25% of `stackgraph`'s with wall no worse; `hybrid` wall at most 1.35x, and `hybrid` keeps at least 95% of
   the attribute uses `stackgraph` resolves, not counting an edge from a use to itself such as the `util`
   of `import importlib.util` (`scripts/python_resolver_sample.py coverage`, a failing check of the harness). `hybrid`'s peak RSS over `stackgraph`'s is printed as an opt-in cost, not gated.
   The harness also writes `<out>/sample.md`: 60 plain-name and 60 attribute uses drawn with the seed
   (same corpus, runs and seed give the same file), each with the source line and what `stackgraph`,
   `hybrid` and `ty` resolved it to, flagged `DISAGREE` where they differ, with an empty `verdict`
   column to fill in. `python3 -I scripts/selftest_python_resolver_sample.py` checks the sampler.
3. Judge the rows of `sample.md` by reading the source. Required: at most 2 wrong
   ty-only edges in 60, and `hybrid` keeping at least 95% of `stackgraph`'s attribute edges
   (`only_a_attribute` against the attribute edges both have). For `ty` to become the default, its
   attribute edges must also be correct in at least as many sampled cases as `stackgraph`'s and cover at
   least 90% of `stackgraph`'s correct attribute edges.
4. Per-worker memory and determinism: with the corpus fetched above (or `BASEMIND_TY_BUDGET_CORPUS=<dir>`),
   `cargo test --release -p basemind-engine --features code-intel-ty -- --ignored ty_budget` checks that one worker's resident set
   grows by at most the 150 MB retention cap plus typeshed, that many resolve workers share at most
   `MAX_DATABASES` (2) ty databases so ty's resident state does not scale with the worker count beside the
   stack-graph pass, and that a reused database answers exactly as a fresh one. Calibrate `RETAINED_BYTES_PER_SOURCE_BYTE` in `ty_engine.rs` from this run.
5. Binary size: `scripts/check_ty_binary_size.sh` reports the `__text` growth of `full` with
   `code-intel-ty` and fails over 120 MiB (the 128 MiB branch-range cliff of `aarch64-apple-darwin`).
   Until it passes, `code-intel-ty` stays out of `code-intel` and `full`, so the opt-in modes need a build
   with the feature.

Describe the corpus generically, record the numbers under `benchmarks/`, and commit no private path or
source text.

Cross-file Python edges through barrel `__init__.py` files are counted from `code_refs` with
`relation: "definition"` on names imported from a package, before and after the change, on the same
corpus.
