#!/usr/bin/env python3
"""Soak a release basemind build: a scripted MCP + CLI workload, sampled into NDJSON.

Phases: `load` (the workload; its first `--warmup` seconds are tagged `warmup`, followed by a
`--quiesce`-second `baseline` with no calls), `idle` (sessions stay connected, no calls),
`shutdown` (clean close, host SIGKILL, serve SIGKILL, `comms stop`, then a sweep for any surviving
process of the run). `analyze.py` turns the NDJSON into a verdict.

Before the baseline the run waits for the daemon's first catch-up to settle (`--settle-timeout`);
the daemon log is copied to `daemon.log` in the output dir.

Usage:
    soak.py --binary target/release/basemind [--repo PATH | --fixture] [--duration 600] [--idle 180]
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import random
import shutil
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402 - path set up above
    Isolation,
    McpError,
    McpSession,
    Ndjson,
    ToolResult,
    binary_version,
    default_out_root,
    dir_usage,
    fd_kinds,
    host_info,
    install_cleanup,
    live_lsm_table_fds,
    log,
    owned_processes,
    pid_alive,
    repo_root,
    role_of,
    run_cli,
    sample_pid,
    terminate_owned,
    thread_census,
)
from fixtures import build_fixture  # noqa: E402

HOST_SCRIPT = r"""
import json, subprocess, sys, time
binary, repo = sys.argv[1], sys.argv[2]
p = subprocess.Popen([binary, "serve"], cwd=repo, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                     stderr=subprocess.DEVNULL)
def rpc(i, method, params):
    p.stdin.write((json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params}) + "\n").encode())
    p.stdin.flush()
    while True:
        msg = json.loads(p.stdout.readline())
        if msg.get("id") == i and "method" not in msg:
            return msg
rpc(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                      "clientInfo": {"name": "hardening-host", "version": "1"}})
p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n'); p.stdin.flush()
rpc(2, "tools/call", {"name": "index_status", "arguments": {}})
print(p.pid, flush=True)
time.sleep(3600)
"""

# Retries of an `index_rescan` answered busy, and the seconds waited before each.
RESCAN_BACKOFF_S = (0.5, 1.0, 2.0)
# The poll period while waiting for the daemon to settle. Each `index_status` call costs the daemon
# CPU, so a short period keeps it busy and the wait never sees it quiet: the poll must not be the
# load it waits out.
SETTLE_POLL_S = 2.0
SETTLE_STATUS_POLL_S = 10.0
# Lifecycle notice states of `index_status` that mean the index is still being built or refreshed.
ACTIVE_NOTICE_STATES = frozenset({"warming_up", "building_index", "rescanning"})
# `RUST_LOG` the daemon is started with, so its log says what it was doing.
# The dependencies' info events (salsa query execution, lance and fjall housekeeping) run to tens of
# thousands of lines a minute and bury the daemon's own progress lines, so they stay at warn.
DAEMON_LOG_FILTER = "info,salsa=warn,lance=warn,lance_index=warn,lance_table=warn,lance_core=warn,lance_file=warn,lance_io=warn,lance_encoding=warn,fjall=warn,lsm_tree=warn"

# cache/workspaces/<key>/views/<view>/<store>: deep enough to name the store that grows.
DIR_PARTS_DEPTH = 6

FEATURE_TOOLS = ("code_search", "docs_search", "memory_save", "memory_search")
# The CLI commands the workload itself runs as one-shots: a census that catches one mid-flight is
# sampling the harness, not a process basemind left behind.
WORKLOAD_COMMANDS = frozenset({"status", "code", "git", "rescan", "scan", "comms"})


def harness_launched(role: str) -> bool:
    """Whether a process of `role` is one the workload starts and ends itself: a session or a one-shot."""
    if role == "serve":
        return True
    command = role.removeprefix("cli:").split(" ", 1)[0]
    return role.startswith("cli:") and command in WORKLOAD_COMMANDS


def index_active(body: dict[str, Any] | None) -> bool:
    """Whether an `index_status` answer says a scan or an embedding pass is still running."""
    if not body:
        return True
    notice = body.get("notice")
    if isinstance(notice, dict) and notice.get("state") in ACTIVE_NOTICE_STATES:
        return True
    scan = body.get("scan")
    if isinstance(scan, dict) and (scan.get("running") or scan.get("active") or scan.get("in_progress")):
        return True
    emb = body.get("embeddings")
    if isinstance(emb, dict):
        done, total = emb.get("done"), emb.get("total")
        if isinstance(done, int) and isinstance(total, int) and done < total:
            return True
    return False


def is_busy(res: ToolResult | None) -> bool:
    """Whether a tool answered with a busy error (`rescan_busy`, `busy`)."""
    return bool(res and res.is_error and "busy" in res.text.lower())


def find_daemon_log(comms_dir: Path) -> Path | None:
    """The daemon's `daemon.log` under the comms dir (the generation dir holds it), newest first."""
    logs = sorted(comms_dir.rglob("daemon.log"), key=lambda p: p.stat().st_mtime, reverse=True)
    return logs[0] if logs else None


def copy_daemon_log(iso: Isolation, out: Path) -> Path | None:
    """Copy the daemon log into the output dir; None when the daemon wrote none."""
    src = find_daemon_log(iso.comms_dir)
    if src is None:
        return None
    dest = out / "daemon.log"
    shutil.copyfile(src, dest)
    return dest


class Sampler(threading.Thread):
    """Samples every process carrying the run's marker, plus the data dir, every `every` seconds."""

    def __init__(self, iso: Isolation, sink: Ndjson, every: float) -> None:
        super().__init__(name="sampler", daemon=True)
        self.iso, self.sink, self.every = iso, sink, every
        self.phase = "setup"
        self.stop_event = threading.Event()
        self._last_cpu: dict[int, float] = {}
        self._last_wake: dict[int, int] = {}
        self.daemon_pids: set[int] = set()

    def run(self) -> None:
        while not self.stop_event.is_set():
            self.sample_once()
            self.stop_event.wait(self.every)

    def sample_once(self) -> dict[int, str]:
        procs = owned_processes(self.iso.root)
        census: dict[str, int] = {}
        resident = 0
        roles: dict[int, str] = {}
        for pid, argv in procs.items():
            s = sample_pid(pid)
            if s is None:
                continue
            role = role_of(argv)
            roles[pid] = role
            key = role.split(":", 1)[0]
            census[key] = census.get(key, 0) + 1
            resident += not harness_launched(role)
            if role == "daemon":
                self.daemon_pids.add(pid)
            prev = self._last_cpu.get(pid)
            prev_wake = self._last_wake.get(pid)
            self._last_cpu[pid] = s.cpu_s
            if s.wakeups is not None:
                self._last_wake[pid] = s.wakeups
            self.sink.write(
                {
                    "kind": "proc",
                    "phase": self.phase,
                    "pid": pid,
                    "role": role,
                    "rss": s.rss,
                    "footprint": s.footprint,
                    "vsz": s.vsz,
                    "threads": s.threads,
                    "thread_names": thread_census(pid) if role in ("daemon", "serve") else None,
                    "fds": s.fds,
                    "fds_lsm_tables": live_lsm_table_fds(pid) if role == "daemon" else None,
                    "fd_kinds": fd_kinds(pid) if role == "daemon" else None,
                    "cpu_s": round(s.cpu_s, 4),
                    "cpu_delta_s": None if prev is None else round(s.cpu_s - prev, 4),
                    "wakeups_delta": None if prev_wake is None or s.wakeups is None else s.wakeups - prev_wake,
                    "interval_s": self.every,
                }
            )
        data = dir_usage(self.iso.data_home, DIR_PARTS_DEPTH)
        comms = dir_usage(self.iso.comms_dir, DIR_PARTS_DEPTH)
        self.sink.write(
            {
                "kind": "dir",
                "phase": self.phase,
                "data_bytes": data.apparent,
                "data_alloc_bytes": data.allocated,
                "data_journals": data.journals,
                "data_telemetry_bytes": data.telemetry,
                "comms_bytes": comms.apparent,
                "comms_journals": comms.journals,
                "data_parts": data.parts,
                "comms_parts": comms.parts,
            }
        )
        self.sink.write(
            {
                "kind": "census",
                "phase": self.phase,
                "counts": census,
                "total": sum(census.values()),
                "resident": resident,
            }
        )
        return roles


class Workload:
    """The scripted load: tool sweep, edits + rescans, session churn, CLI one-shots."""

    def __init__(self, args: argparse.Namespace, iso: Isolation, repo: Path, sink: Ndjson, out: Path) -> None:
        self.args, self.iso, self.repo, self.sink, self.out = args, iso, repo, sink, out
        self.binary: Path = args.binary
        self.env = iso.env({"RUST_LOG": DAEMON_LOG_FILTER})
        self.counters: dict[str, int] = {"rescan_busy_retries": 0, "rescan_busy_exhausted": 0}
        self.pending_deletes: set[Path] = set()
        self.indexed_slots: set[int] = set()
        self.rng = random.Random(args.seed)  # noqa: S311 - workload shuffling, not crypto
        self.main: McpSession | None = None
        self.skipped: set[str] = set()
        self.targets: dict[str, Any] = {}
        self.session_seq = 0
        self.soak_dir = repo / "hardening_soak"
        # True until the daemon's first catch-up settles: a whole-tree rescan then may be answered
        # `busy` at once (a second whole-tree pass is deliberately not queued behind the first).
        self.catching_up = True

    # ---- sessions ----

    def open_session(self, name: str) -> McpSession:
        self.session_seq += 1
        sess = McpSession(self.binary, self.repo, self.env, self.out / "serve-stderr.log", f"{name}-{self.session_seq}")
        sess.initialize(timeout=180)
        self.sink.write({"kind": "session", "event": "open", "name": sess.name, "pid": sess.pid})
        return sess

    def close_session(self, sess: McpSession, how: str) -> None:
        if how == "kill":
            sess.kill()
            code: int | None = sess.proc.returncode
        else:
            code = sess.close(timeout=15)
        self.sink.write(
            {
                "kind": "session",
                "event": "close",
                "how": how,
                "name": sess.name,
                "pid": sess.pid,
                "exit_code": code,
                "exited": code is not None,
            }
        )

    # ---- calls ----

    def call(self, sess: McpSession, tool: str, args: dict[str, Any], expect_ok: bool = True) -> ToolResult | None:
        if tool in self.skipped:
            return None
        try:
            res = sess.call(tool, args, timeout=self.args.call_timeout)
        except McpError as exc:
            self.sink.write(
                {"kind": "call", "session": sess.name, "tool": tool, "ok": False, "transport_error": str(exc)[:300]}
            )
            return None
        if res.feature_missing():
            if tool not in self.skipped:
                self.skipped.add(tool)
                self.sink.write({"kind": "skip", "tool": tool, "reason": res.text[:200]})
            return None
        ok = not res.is_error
        if is_busy(res) and self.catching_up and tool == "index_rescan" and not args.get("paths"):
            expect_ok = False
        rec: dict[str, Any] = {
            "kind": "call",
            "session": sess.name,
            "tool": tool,
            "ok": ok,
            "expect_ok": expect_ok,
            "ms": round(res.secs * 1000, 1),
        }
        if not ok:
            rec["error"] = res.text[:300]
            rec["args"] = args
        self.sink.write(rec)
        return res

    def discover_targets(self, sess: McpSession) -> None:
        """Pick a code file, a function in it, a trait and an imported module from the index."""
        res = self.call(sess, "find_files", {"limit": 400})
        listed = (res.body or {}).get("files", []) if res and res.body else []
        # find_files lists bare paths (ADR-0034); older builds listed objects.
        files = [f if isinstance(f, str) else f.get("path") for f in listed]
        code_exts = (".rs", ".py", ".ts", ".go", ".js")
        candidates = [f for f in files if f and f.endswith(code_exts) and "hardening_soak" not in f]
        self.rng.shuffle(candidates)
        for path in candidates[:60]:
            out = self.call(sess, "code_outline", {"path": path})
            body = out.body if out else None
            if not body:
                continue
            symbols = body.get("symbols", [])
            names = [s.get("name") for s in symbols]
            # A name two definitions share is refused by the symbol-pinned tools until `line` picks one.
            fns = [
                s
                for s in symbols
                if s.get("kind") in ("function", "method") and s.get("name") and names.count(s["name"]) == 1
            ]
            if len(fns) >= 2:  # noqa: PLR2004
                self.targets["path"] = path
                self.targets["symbol"] = fns[0]["name"]
                imports = body.get("imports") or []
                if imports:
                    first = imports[0]
                    module = first.get("module") if isinstance(first, dict) else str(first)
                    if module:
                        self.targets["module"] = module.split("::")[-1].split(".")[-1].strip("{} ")
                break
        for kind in ("trait", "interface", "class"):
            out = self.call(sess, "code_symbols", {"name": "e", "kind": kind, "limit": 5})
            hits = (out.body or {}).get("symbols") or (out.body or {}).get("hits") if out and out.body else None
            if hits:
                self.targets["trait"] = hits[0].get("name")
                break
        self.sink.write({"kind": "targets", **self.targets})
        if "path" not in self.targets:
            msg = "no code file with two functions found in the index: the workload would check nothing"
            raise SystemExit(msg)

    def sweep(self, sess: McpSession, cycle: int) -> None:
        t = self.targets
        path, sym = t["path"], t["symbol"]
        calls: list[tuple[str, dict[str, Any]]] = [
            ("index_status", {}),
            ("find_files", {"limit": 50}),
            ("find_files", {"query": Path(path).stem[:6], "limit": 20}),
            ("code_symbols", {"name": sym, "limit": 50}),
            ("code_symbols", {"name": sym[:4], "fuzzy": True, "limit": 20}),
            ("code_outline", {"path": path}),
            ("code_read", {"path": path, "symbol": sym}),
            ("code_read", {"path": path, "line": 1, "end_line": 40}),
            ("code_grep", {"pattern": sym, "limit": 50}),
            ("code_grep", {"pattern": r"^\s*(fn|def|func) ", "regex": True, "limit": 20, "context": 1}),
            ("code_refs", {"name": sym, "limit": 50}),
            ("code_refs", {"name": sym, "path": path, "limit": 20}),
            ("git_log", {"limit": 20}),
            ("git_log", {"path": path, "limit": 10}),
            ("git_log", {"query": "fix", "limit": 10}),
            ("git_log", {"path": path, "symbol": sym, "limit": 3}),
            ("git_log", {"rev": "HEAD", "max_tokens": 2000}),
            ("git_blame", {"path": path, "line": 1, "end_line": 30}),
            ("git_blame", {"path": path, "symbol": sym}),
            ("git_diff", {}),
            ("git_diff", {"path": path, "structural": True, "from": "HEAD"}),
            ("code_search", {"query": "parse a configuration file and report errors", "limit": 5}),
            ("docs_search", {"query": "how is the project installed", "limit": 5}),
            ("memory_save", {"key": f"soak/note-{cycle % 5}", "value": f"soak note {cycle % 5}", "tags": ["soak"]}),
            ("memory_search", {"query": "soak note", "limit": 5}),
            ("memory_search", {"key": f"soak/note-{cycle % 5}"}),
        ]
        if (self.soak_dir / "edited.py").exists():
            calls.append(("git_diff", {"path": "hardening_soak/edited.py"}))
        if "trait" in t:
            calls.append(("code_refs", {"name": t["trait"], "relation": "implementations", "limit": 20}))
        if "module" in t:
            calls.append(("code_refs", {"name": t["module"], "relation": "importers", "limit": 20}))
        for tool, args in calls:
            self.call(sess, tool, args)

    # ---- edits ----

    def edit_cycle(self, sess: McpSession, cycle: int) -> None:
        """Modify, add and delete files with content that repeats every `content_period` cycles."""
        v = cycle % self.args.content_period
        self.soak_dir.mkdir(exist_ok=True)
        edited = self.soak_dir / "edited.py"
        edited.write_text(_py_module(f"soak_edit_v{v}", v))
        slot_add = cycle % 3
        slot_del = (cycle + 1) % 3
        added = self.soak_dir / f"added_{slot_add}.py"
        added.write_text(_py_module(f"soak_added_{slot_add}_v{v}", v + 100))
        deleted = self.soak_dir / f"added_{slot_del}.py"
        # A rescan refuses a path that neither exists nor is indexed, so a slot not yet added is left out,
        # and a slot is only deleted once an add rescan of it succeeded (else the index never held it).
        touched = [edited, added]
        deleted_now = slot_del in self.indexed_slots and deleted.exists()
        if deleted_now:
            deleted.unlink()
            self.pending_deletes.add(deleted)
        touched.extend(p for p in sorted(self.pending_deletes) if p != added)
        rel = [str(p.relative_to(self.repo)) for p in touched]
        rescanned = self.rescan_with_retry(sess, rel, cycle)
        if rescanned:
            self.indexed_slots.add(slot_add)
            self.indexed_slots.discard(slot_del)
            self.pending_deletes.clear()
        res = self.call(sess, "code_symbols", {"name": f"soak_edit_v{v}", "limit": 5})
        found = bool(
            res and not res.is_error and f"soak_edit_v{v}" in res.text and "hardening_soak/edited.py" in res.text
        )
        gone = self.call(sess, "code_symbols", {"name": f"soak_added_{slot_del}_", "limit": 5})
        # Only a file this cycle deleted can be stale: a slot whose add rescan failed was never deleted.
        stale = deleted_now and bool(gone and f"added_{slot_del}.py" in gone.text)
        self.sink.write(
            {
                "kind": "edit_check",
                "cycle": cycle,
                "edit_visible": found,
                "deleted_gone": not stale,
                "rescan_ok": rescanned,
            }
        )

    def rescan_with_retry(self, sess: McpSession, paths: list[str], cycle: int) -> bool:
        """`index_rescan` of `paths`, retried on a busy answer; every retry is counted and recorded.

        Only the last attempt is held against the run (`expect_ok`), so the busy answers stay visible
        as counters without failing R9b while a retry still succeeds.
        """
        for attempt in range(len(RESCAN_BACKOFF_S) + 1):
            last = attempt == len(RESCAN_BACKOFF_S)
            res = self.call(sess, "index_rescan", {"paths": paths}, expect_ok=last)
            if res is not None and not res.is_error:
                return True
            if not is_busy(res):
                return False
            if last:
                self.counters["rescan_busy_exhausted"] += 1
                return False
            self.counters["rescan_busy_retries"] += 1
            self.sink.write({"kind": "rescan_retry", "cycle": cycle, "attempt": attempt + 1, "tool": "index_rescan"})
            time.sleep(RESCAN_BACKOFF_S[attempt])
        return False

    # ---- churn ----

    def churn_sessions(self, cycle: int) -> None:
        for i in range(self.args.sessions_per_cycle):
            try:
                sess = self.open_session("short")
            except McpError as exc:
                self.sink.write(
                    {
                        "kind": "call",
                        "session": "short",
                        "tool": "initialize",
                        "ok": False,
                        "transport_error": str(exc)[:300],
                    }
                )
                continue
            self.call(sess, "index_status", {})
            self.call(sess, "code_symbols", {"name": self.targets["symbol"], "limit": 5})
            self.close_session(sess, "kill" if (cycle + i) % 2 else "eof")

    def cli_oneshot(self, cycle: int) -> None:
        commands = [
            ["status"],
            ["code", "symbols", self.targets["symbol"]],
            ["git", "log", "--limit", "5"],
            ["code", "grep", self.targets["symbol"]],
        ]
        if cycle % self.args.full_scan_every == 0 and not self.catching_up:
            # `rescan`, not `scan`: on main a CLI `scan` refuses (exit 3) while the daemon runs.
            commands.append(["rescan"])
        for argv in commands:
            started = time.monotonic()
            try:
                out = run_cli(self.binary, argv, self.repo, self.env, timeout=self.args.call_timeout)
                code: int | None = out.returncode
                err = out.stderr[:300] + (" ... " + out.stderr[-200:] if len(out.stderr) > 500 else "")
            except subprocess.TimeoutExpired:
                code, err = None, "timeout"
            busy_in_catch_up = self.catching_up and argv == ["rescan"] and "rescan_busy" in err
            self.sink.write(
                {
                    "kind": "cli",
                    "argv": argv,
                    "exit_code": code,
                    "ok": code == 0 or busy_in_catch_up,
                    **({"busy_during_catch_up": True} if busy_in_catch_up else {}),
                    "ms": round((time.monotonic() - started) * 1000, 1),
                    **({"stderr": err} if code != 0 else {}),
                }
            )


def _py_module(name: str, value: int) -> str:
    body = "\n".join(f"    total += {value} * {i}" for i in range(20))
    return f'"""Generated by the hardening soak."""\n\n\ndef {name}(x):\n    total = x\n{body}\n    return total\n'


def clone_repo(src: Path, dest: Path) -> None:
    subprocess.run(["git", "clone", "--quiet", "--local", "--no-hardlinks", str(src), str(dest)], check=True)  # noqa: S607


def daemon_cpu_rate(
    pid: int | None, last: tuple[float, float] | None
) -> tuple[float | None, tuple[float, float] | None]:
    """Cores the daemon used since `last` (cpu seconds, monotonic time), and the new reading."""
    sample = sample_pid(pid) if pid else None
    if sample is None:
        return None, None
    now = (sample.cpu_s, time.monotonic())
    if last is None or now[1] <= last[1]:
        return None, now
    return (now[0] - last[0]) / (now[1] - last[1]), now


def wait_settled(wl: Workload, sampler: Sampler, sink: Ndjson, args: argparse.Namespace) -> bool:
    """Wait for the daemon's first catch-up to finish: no active scan or embedding pass in
    `index_status` and the daemon's CPU under `--settle-cpu` of a core for `--settle-quiet` seconds.

    Records `{"kind": "settle", settled, secs}` and returns whether it settled within `--settle-timeout`.
    """
    started = time.monotonic()
    sink.write({"kind": "phase", "name": "settle_start"})
    quiet_since: float | None = None
    last_cpu: tuple[float, float] | None = None
    status_idle = False
    status_at: float | None = None
    settled = False
    while time.monotonic() - started < args.settle_timeout:
        now = time.monotonic()
        # `index_status` is a daemon call, so it is asked every SETTLE_STATUS_POLL_S; the CPU rate
        # (no call) is read every SETTLE_POLL_S so a short burst is not averaged away.
        if status_at is None or now - status_at >= SETTLE_STATUS_POLL_S:
            res = wl.call(wl.main, "index_status", {}) if wl.main is not None else None
            status_idle = res is not None and not res.is_error and not index_active(res.body)
            status_at = now
        daemon = next(iter(sorted(sampler.daemon_pids)), None)
        rate, last_cpu = daemon_cpu_rate(daemon, last_cpu)
        quiet = status_idle and rate is not None and rate <= args.settle_cpu
        now = time.monotonic()
        quiet_since = (quiet_since or now) if quiet else None
        if quiet_since is not None and now - quiet_since >= args.settle_quiet:
            settled = True
            break
        time.sleep(SETTLE_POLL_S)
    secs = round(time.monotonic() - started, 2)
    sink.write({"kind": "settle", "settled": settled, "secs": secs, "timeout": args.settle_timeout})
    return settled


def shutdown_checks(wl: Workload, sampler: Sampler, sink: Ndjson, iso: Isolation, args: argparse.Namespace) -> None:
    """Every way a session ends must leave no process of it behind."""
    sampler.phase = "shutdown"
    if wl.main is not None:
        started = time.monotonic()
        wl.close_session(wl.main, "eof")
        sink.write(
            {
                "kind": "shutdown",
                "step": "main_stdin_eof",
                "exited": not pid_alive(wl.main.pid),
                "secs": round(time.monotonic() - started, 2),
            }
        )
        wl.main = None

    # The MCP host dies with SIGKILL: serve keeps no writer on its stdin and must exit on EOF.
    host = subprocess.Popen(  # noqa: S603
        [sys.executable, "-c", HOST_SCRIPT, str(args.binary), str(wl.repo)],
        env=wl.env,
        stdout=subprocess.PIPE,
        text=True,
    )
    serve_pid = None
    try:
        assert host.stdout is not None
        line = host.stdout.readline().strip()
        serve_pid = int(line) if line.isdigit() else None
    finally:
        host.kill()
        host.wait()
    exited = False
    started = time.monotonic()
    if serve_pid:
        while time.monotonic() - started < args.exit_grace:
            if not pid_alive(serve_pid):
                exited = True
                break
            time.sleep(0.2)
    sink.write(
        {
            "kind": "shutdown",
            "step": "host_sigkill",
            "serve_pid": serve_pid,
            "exited": exited,
            "secs": round(time.monotonic() - started, 2),
        }
    )

    # serve itself dies with SIGKILL: the daemon must drop the connection and its descriptors.
    daemon_pid = next(iter(p for p, a in owned_processes(iso.root).items() if role_of(a) == "daemon"), None)
    before = sample_pid(daemon_pid).fds if daemon_pid else None
    sess = wl.open_session("killed")
    wl.call(sess, "index_status", {})
    during = sample_pid(daemon_pid).fds if daemon_pid else None
    wl.close_session(sess, "kill")
    time.sleep(args.exit_grace)
    after_s = sample_pid(daemon_pid) if daemon_pid else None
    after = after_s.fds if after_s else None
    sink.write(
        {
            "kind": "shutdown",
            "step": "serve_sigkill",
            "exited": not pid_alive(sess.pid),
            "daemon_pid": daemon_pid,
            "daemon_fds_before": before,
            "daemon_fds_during": during,
            "daemon_fds_after": after,
        }
    )

    started = time.monotonic()
    out = run_cli(args.binary, ["comms", "stop"], wl.repo, wl.env, timeout=60)
    daemon_gone = False
    while time.monotonic() - started < args.exit_grace * 3:
        if not any(role_of(a) == "daemon" for a in owned_processes(iso.root).values()):
            daemon_gone = True
            break
        time.sleep(0.25)
    refused = "daemon_busy" in out.stdout + out.stderr
    if refused:
        wl.counters["comms_stop_daemon_busy"] = 1
        log("comms stop answered daemon_busy: the daemon was not stopped")
    sink.write(
        {
            "kind": "shutdown",
            "step": "comms_stop",
            "exit_code": out.returncode,
            "exited": daemon_gone,
            "daemon_busy": refused,
            "secs": round(time.monotonic() - started, 2),
            "stdout": out.stdout[-300:],
            "stderr": out.stderr[-300:],
        }
    )

    if args.inject_orphan:
        # Proof that the sweep fires: a detached process anchored in the run root, as a leaked child would be.
        subprocess.Popen(  # noqa: S603
            [sys.executable, "-c", "import time; time.sleep(600)"], cwd=iso.root, env=wl.env, start_new_session=True
        )
        sink.write(
            {"kind": "note", "text": "injected a detached 600 s sleeper whose cwd is the run root (--inject-orphan)"}
        )

    time.sleep(2)
    survivors = owned_processes(iso.root)
    sink.write(
        {
            "kind": "survivors",
            "pids": sorted(survivors),
            "argv": {str(p): a for p, a in survivors.items()},
        }
    )


def main() -> int:  # noqa: PLR0915
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True, help="basemind binary under test")
    ap.add_argument(
        "--repo", type=Path, help="repository to copy and soak (default: a local clone of this checkout's HEAD)"
    )
    ap.add_argument(
        "--fixture",
        action="store_true",
        help="soak the generated fixture repository (functional_sweep's) instead of a repository copy",
    )
    ap.add_argument("--scan-timeout", type=float, default=1800, help="seconds the initial CLI scan may take")
    ap.add_argument("--duration", type=float, default=600, help="load phase seconds, warm-up included (default 600)")
    ap.add_argument(
        "--warmup", type=float, default=120, help="seconds at the start of load excluded from slopes (default 120)"
    )
    ap.add_argument("--idle", type=float, default=180, help="idle phase seconds (default 180)")
    ap.add_argument(
        "--quiesce",
        type=float,
        default=45,
        help="seconds of no calls after warm-up, the thread baseline (default 45; not part of --duration)",
    )
    ap.add_argument(
        "--settle-timeout",
        type=float,
        default=900,
        help="seconds to wait for the daemon's first catch-up to settle before the baseline (default 900)",
    )
    ap.add_argument("--settle-quiet", type=float, default=20, help="seconds the daemon must stay quiet (default 20)")
    ap.add_argument(
        "--settle-cpu", type=float, default=0.02, help="cores the daemon may use and count as quiet (default 0.02)"
    )
    ap.add_argument("--sample-every", type=float, default=5, help="sampling period seconds (default 5)")
    ap.add_argument("--sessions-per-cycle", type=int, default=2, help="short sessions opened and closed per cycle")
    ap.add_argument("--content-period", type=int, default=6, help="edit contents repeat every N cycles (default 6)")
    ap.add_argument("--full-scan-every", type=int, default=5, help="whole-workspace rescan + CLI scan every N cycles")
    ap.add_argument("--call-timeout", type=float, default=300)
    ap.add_argument("--exit-grace", type=float, default=10, help="seconds a process gets to exit after its cue")
    ap.add_argument("--seed", type=int, default=7)
    ap.add_argument("--out", type=Path, help="output dir (default <polyrepo>/reports/hardening/soak-<ts>)")
    ap.add_argument(
        "--inject-orphan", action="store_true", help="leak a detached process of the run (proves the sweep fails)"
    )
    ap.add_argument("--keep-temp", action="store_true", help="keep the temp data home / repo copy")
    args = ap.parse_args()
    args.binary = args.binary.resolve()
    if not args.binary.is_file():
        ap.error(f"no binary at {args.binary}")

    out = args.out or default_out_root() / time.strftime("soak-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("soak")
    t0 = time.monotonic()
    sink = Ndjson(out / "soak.ndjson", t0)
    sampler = Sampler(iso, sink, args.sample_every)
    wl_holder: list[Workload] = []

    def cleanup() -> None:
        sampler.stop_event.set()
        for wl in wl_holder:
            if wl.main is not None:
                wl.main.kill()
        killed = terminate_owned(iso.root)
        if killed:
            log(f"cleanup signalled {len(killed)} leftover process(es): {killed}")
        with contextlib.suppress(ValueError):
            sink.write({"kind": "cleanup", "signalled": killed})
        with contextlib.suppress(OSError):
            copied = copy_daemon_log(iso, out)
            if copied:
                log(f"daemon log: {copied}")
        sink.close()
        if not args.keep_temp:
            iso.cleanup()

    install_cleanup(cleanup)
    args.binary = iso.stage_binary(args.binary)

    repo = iso.root / "repo"
    if args.fixture:
        src = Path("<generated fixture>")
        log(f"building the fixture repository at {repo}")
        build_fixture(repo)
    else:
        src = (args.repo or repo_root()).resolve()
        log(f"copying {src} -> {repo}")
        if (src / ".git").exists():
            clone_repo(src, repo)
        else:
            shutil.copytree(src, repo, symlinks=True)
    sink.write(
        {
            "kind": "meta",
            "binary": str(args.binary),
            "version": binary_version(args.binary, iso),
            "repo_source": str(src),
            "data_home": str(iso.data_home),
            "comms_dir": str(iso.comms_dir),
            "session": iso.session,
            "duration": args.duration,
            "warmup": args.warmup,
            "idle": args.idle,
            "quiesce": args.quiesce,
            "settle_timeout": args.settle_timeout,
            "rust_log": DAEMON_LOG_FILTER,
            "sample_every": args.sample_every,
            "content_period": args.content_period,
            "pid": os.getpid(),
            **host_info(),
        }
    )
    wl = Workload(args, iso, repo, sink, out)
    wl_holder.append(wl)

    log("initial CLI scan (no daemon yet: a direct scan)")
    started = time.monotonic()
    try:
        scan = run_cli(args.binary, ["scan"], repo, wl.env, timeout=args.scan_timeout)
        code: int | None = scan.returncode
        err = scan.stderr
    except subprocess.TimeoutExpired as exc:
        code = None
        tail = exc.stderr.decode("utf-8", "replace") if isinstance(exc.stderr, bytes) else exc.stderr or ""
        err = f"timed out after {args.scan_timeout:.0f}s; stderr tail: {tail}"
    sink.write(
        {
            "kind": "cli",
            "argv": ["scan"],
            "exit_code": code,
            "ok": code == 0,
            "ms": round((time.monotonic() - started) * 1000),
            "initial": True,
            **({"stderr": err[-500:]} if code != 0 else {}),
        }
    )
    if code is None:
        # Without an index there is nothing to soak; the record above is what analyze.py judges.
        log(f"initial scan {err[:200]}")
        return 1
    if code != 0:
        log(f"initial scan failed: {err[-500:]}")

    sampler.start()
    sampler.phase = "warmup"
    wl.main = wl.open_session("main")
    wl.discover_targets(wl.main)
    log(f"targets: {wl.targets}")

    load_start = time.monotonic()
    cycle = 0
    quiesced = False
    while time.monotonic() - load_start < args.duration:
        if not quiesced and time.monotonic() - load_start >= args.warmup:
            # Every pool the workload uses exists by now; with no calls their idle members expire,
            # and the thread count left is the floor R4 compares the post-load idle against.
            sampler.phase = "settle"
            log(f"waiting up to {args.settle_timeout:.0f}s for the daemon's first catch-up to settle")
            settle_started = time.monotonic()
            settled = wait_settled(wl, sampler, sink, args)
            load_start += time.monotonic() - settle_started
            wl.catching_up = False
            if not settled:
                log("the daemon never settled: skipping the rest of the load (R-settle fails)")
                break
            log(f"quiescent baseline: {args.quiesce}s with the main session connected and no calls")
            sampler.phase = "baseline"
            sink.write({"kind": "phase", "name": "baseline_start"})
            time.sleep(args.quiesce)
            sink.write({"kind": "phase", "name": "baseline_end"})
            load_start += args.quiesce
            quiesced = True
        sampler.phase = "warmup" if time.monotonic() - load_start < args.warmup else "load"
        sink.write({"kind": "cycle", "cycle": cycle, "phase": sampler.phase})
        wl.sweep(wl.main, cycle)
        wl.edit_cycle(wl.main, cycle)
        if cycle % args.full_scan_every == 0 and not wl.catching_up:
            # A whole-tree rescan is a verifying pass that runs to the end, so one issued while the
            # first catch-up is still embedding holds its caller for the whole window.
            wl.call(wl.main, "index_rescan", {})
        wl.churn_sessions(cycle)
        wl.cli_oneshot(cycle)
        cycle += 1
        if cycle % 5 == 0:
            log(f"cycle {cycle}, {int(time.monotonic() - load_start)}s of {int(args.duration)}s")
    sink.write({"kind": "phase", "name": "load_end", "cycles": cycle})

    log(f"idle phase: {args.idle}s with the main session connected and no calls")
    sampler.phase = "idle"
    sink.write({"kind": "phase", "name": "idle_start"})
    time.sleep(args.idle)
    sink.write({"kind": "phase", "name": "idle_end"})

    log("shutdown checks")
    shutdown_checks(wl, sampler, sink, iso, args)
    sampler.stop_event.set()
    sampler.join(timeout=args.sample_every * 2)
    daemon_log = copy_daemon_log(iso, out)
    sink.write(
        {
            "kind": "end",
            "skipped_tools": sorted(wl.skipped),
            "counters": wl.counters,
            "daemon_log": str(daemon_log) if daemon_log else None,
        }
    )
    log(f"daemon log: {daemon_log or 'none written'}")
    log(f"done: {out / 'soak.ndjson'}")
    print(json.dumps({"ndjson": str(out / "soak.ndjson")}))
    return 0


if __name__ == "__main__":
    if hasattr(signal, "SIGPIPE"):
        signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    sys.exit(main())
