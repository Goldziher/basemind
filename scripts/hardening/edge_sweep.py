#!/usr/bin/env python3
"""Edge-case sweep over every MCP verb: each parameter of each tool is replaced, one at a time, by
values of the wrong type, boundary numbers, hostile strings and paths, and the server must answer
every call within a deadline with either a result or a structured error, never a panic, a hang or a
dead process. Every outcome is written to `edge.ndjson` for review; a violation of the invariants
fails the run.

Usage:
    edge_sweep.py --binary target/release/basemind [--out DIR]
"""

from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    Isolation,
    McpError,
    McpSession,
    default_out_root,
    install_cleanup,
    log,
    run_cli,
    terminate_owned,
)
from fixtures import build_fixture  # noqa: E402

DEADLINE_SECS = 20.0
# McpError messages that mean the transport is gone, as opposed to a structured JSON-RPC rejection.
TRANSPORT_LOSS = ("timed out", "server closed stdout", "stdin closed", "write failed")
MAX_TEXT_BYTES = 400_000
ERROR_KINDS = {"invalid_argument", "unavailable", "index_unavailable", "busy", "cancelled", "internal"}
PANIC_MARKERS = ("panicked", "RUST_BACKTRACE", "thread '", "stack backtrace")

# A valid call per tool; each parameter is then mutated in turn.
BASE: dict[str, dict[str, Any]] = {
    "code_grep": {"pattern": "compute_total", "path": "src/", "limit": 5},
    "code_outline": {"path": "src/lib.rs"},
    "code_read": {"path": "src/lib.rs", "symbol": "compute_total"},
    "code_refs": {"name": "compute_total", "limit": 5},
    "code_search": {"query": "compute the total", "limit": 5},
    "code_symbols": {"name": "compute", "limit": 5},
    "docs_search": {"query": "handbook", "limit": 5},
    "find_files": {"query": "lib", "limit": 5},
    "git_blame": {"path": "src/lib.rs", "line": 1, "end_line": 3},
    "git_diff": {"path": "src/lib.rs"},
    "git_log": {"path": "src/lib.rs", "limit": 5},
    "index_rescan": {"paths": ["src/lib.rs"]},
    "index_status": {},
    "memory_save": {"key": "edge/probe", "value": "v"},
    "memory_search": {"query": "probe", "limit": 5},
}

STRINGS: list[Any] = [
    "",
    " ",
    "\t\n",
    "\u0000",
    "a\u0000b",
    "x" * 1_000_000,
    "../../etc/passwd",
    "/etc/passwd",
    "src/../../etc/passwd",
    "C:\\Windows\\system.ini",
    "src\\lib.rs",
    "src//lib.rs",
    "./src/lib.rs",
    "src/",
    "src/lib.rs/",
    "nonexistent/file.rs",
    ".git/config",
    "\u202eRTL\u202c",
    "😀" * 50,
    "é" * 300,
    "%s%s%n",
    "' OR 1=1 --",
    "(?:a+)+$",
    "[",
    "(",
    "*",
    "HEAD~99999",
    "-1",
    "NaN",
]
NUMBERS: list[Any] = [-1, 0, 1, 2**31, 2**32, 2**53, 2**63 - 1, 2**63, 1.5, -0.0, 1e300]
WRONG: list[Any] = [None, True, [], {}, ["a"], {"a": 1}, [[]]]


def mutations(schema: dict[str, Any]) -> list[Any]:
    kind = schema.get("type")
    kinds = kind if isinstance(kind, list) else [kind]
    out: list[Any] = list(WRONG)
    if "string" in kinds or kind is None:
        out += STRINGS
    if "integer" in kinds or "number" in kinds:
        out += NUMBERS + ["1", "abc"]
    if "boolean" in kinds:
        out += ["true", 0, 1]
    if "array" in kinds:
        out += [[""], ["../x"], ["a"] * 10_000, [None], [1]]
    if "object" in kinds:
        out += [{"x": 1}]
    return out


def judge(res: Any) -> list[str]:
    problems: list[str] = []
    text = res.text or ""
    if any(marker in text for marker in PANIC_MARKERS):
        problems.append("panic text in the answer")
    if len(text.encode()) > MAX_TEXT_BYTES:
        problems.append(f"answer is {len(text.encode())} bytes")
    if res.secs > DEADLINE_SECS:
        problems.append(f"took {res.secs:.1f}s")
    if res.is_error:
        body = res.body if isinstance(res.body, dict) else None
        if body is None or body.get("error") not in ERROR_KINDS:
            problems.append("error without a structured kind")
    return problems


def short(value: Any) -> str:
    text = json.dumps(value, ensure_ascii=True)
    return text if len(text) <= 80 else text[:60] + f"...<{len(text)} chars>"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    out = args.out or default_out_root() / time.strftime("edge-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("edge")
    holder: list[McpSession] = []

    def cleanup() -> None:
        for s in holder:
            s.kill()
        terminate_owned(iso.root)
        iso.cleanup()

    install_cleanup(cleanup)
    binary = iso.stage_binary(args.binary.resolve())
    env = iso.env()
    repo = build_fixture(iso.root / "repo")
    scan = run_cli(binary, ["scan"], repo, env, timeout=1800)
    if scan.returncode != 0:
        log(f"scan failed: {scan.stderr[-400:]}")
        return 1
    sess = McpSession(binary, repo, env, out / "serve-stderr.log", "edge")
    holder.append(sess)
    sess.initialize(timeout=300)
    schemas = {t["name"]: t.get("inputSchema", {}) for t in sess.request("tools/list", {}).get("tools", [])}

    records: list[dict[str, Any]] = []
    violations: list[dict[str, Any]] = []

    def run(tool: str, label: str, args_: dict[str, Any]) -> None:
        record: dict[str, Any] = {"tool": tool, "case": label}
        try:
            res = sess.call(tool, args_, timeout=DEADLINE_SECS * 3)
            record.update(
                outcome="error" if res.is_error else "ok",
                secs=round(res.secs, 3),
                bytes=len(res.text.encode()),
                head=res.text[:160],
            )
            problems = judge(res)
        except McpError as exc:
            record.update(outcome="protocol", head=str(exc)[:200])
            lost = any(marker in str(exc) for marker in TRANSPORT_LOSS)
            problems = ["hang or dead server"] if lost or sess.proc.poll() is not None else []
        record["problems"] = problems
        records.append(record)
        if problems:
            violations.append(record)
            log(f"VIOLATION {tool} {label}: {problems}")

    for tool, base in BASE.items():
        props = schemas.get(tool, {}).get("properties", {})
        run(tool, "base", dict(base))
        run(tool, "no-arguments", {})
        run(tool, "unknown-argument", {**base, "bogus_argument": 1})
        for name, spec in props.items():
            for value in mutations(spec):
                run(tool, f"{name}={short(value)}", {**base, name: value})
        # the server must still be alive and answering after the tool's barrage
        run("index_status", f"alive-after-{tool}", {})
        if sess.proc.poll() is not None:
            log(f"server died during {tool}")
            break
    sess.close()
    (out / "edge.ndjson").write_text("".join(json.dumps(r) + "\n" for r in records))
    counts: dict[str, int] = {}
    for r in records:
        counts[r["outcome"]] = counts.get(r["outcome"], 0) + 1
    log(f"{len(records)} calls {counts}, {len(violations)} violations; records in {out}")
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
