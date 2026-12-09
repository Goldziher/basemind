#!/usr/bin/env python3
"""Prove mcp_fuzz.py's generators, judges and wire plumbing before a run is trusted: each case feeds a
known-positive and a known-negative input, so a judge that never fires, or always does, is caught.
The wire cases drive RawWire against small stub servers instead of `basemind serve`.

Usage:
    selftest_mcp_fuzz.py
"""

from __future__ import annotations

import hashlib
import json
import os
import random
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import ToolResult  # noqa: E402
from mcp_fuzz import (  # noqa: E402
    ECHO_MIN_ARGUMENT,
    ID_VARIANTS,
    MAX_ERROR_TEXT_BYTES,
    MAX_LINE_BYTES,
    NESTING_DEPTH,
    PLACEHOLDER,
    STRING_FRAGMENTS,
    WAIT_ALLOWANCE_SECS,
    RawWire,
    crashed,
    echoes_argument,
    extract_cursor,
    guarded,
    judge_lines,
    judge_tool,
    make_case,
    new_panics,
    raw_tool_case,
    request,
    seed_arguments,
    seed_calls,
    tamper_cursor,
)

SCHEMAS: dict[str, dict[str, Any]] = {
    "code_grep": {
        "type": "object",
        "required": ["pattern"],
        "properties": {
            "pattern": {"type": "string"},
            "path": {"type": ["string", "null"]},
            "limit": {"type": ["integer", "null"]},
            "regex": {"type": ["boolean", "null"]},
            "cursor": {"type": ["string", "null"]},
        },
    },
    "index_rescan": {
        "type": "object",
        "properties": {"paths": {"type": ["array", "null"], "items": {"type": "string"}}},
    },
    "memory_save": {
        "type": "object",
        "required": ["key", "value"],
        "properties": {
            "key": {"type": "string"},
            "value": {"type": "string"},
            "tags": {"type": "array", "items": {"type": "string"}},
        },
    },
    "code_refs": {
        "type": "object",
        "required": ["name"],
        "properties": {
            "name": {"type": "string"},
            "relation": {"type": "string", "enum": ["callers", "importers"]},
            "cursor": {"type": "string"},
        },
    },
}
CURSORS = {"code_grep": "eyJ0IjoiY2dyZXAiLCJvIjoxfQ"}
SEEDS = seed_calls(SCHEMAS)
PROBLEM_FREE = ToolResult(False, "ok", {}, 0.1)

# A stand-in server: answers every request with an empty result, per its mode.
STUB = r"""
import json, sys
mode = sys.argv[1]
for raw in sys.stdin.buffer:
    try:
        msg = json.loads(raw)
    except ValueError:
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}}) + "\n")
        sys.stdout.flush()
        continue
    if not isinstance(msg, dict) or "id" not in msg or "method" not in msg:
        continue
    if mode == "die":
        sys.exit(3)
    if mode == "hang" and msg["method"] == "ping":
        continue
    if mode == "drop" and msg["method"] == "x/y":
        continue
    if mode == "noise":
        sys.stdout.write("not json at all\n")
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": {}}) + "\n")
    sys.stdout.flush()
"""


def stub_exchange(mode: str, payloads: list[bytes], expect: list[Any], deadline: float = 3.0) -> Any:
    with tempfile.TemporaryDirectory(prefix="mcpfuzz-st-") as tmp:
        root = Path(tmp)
        script = root / "stub.py"
        script.write_text(STUB)
        wire = RawWire(
            Path("unused"), root, dict(os.environ), root / "stderr.log", "stub", [sys.executable, str(script), mode]
        )
        try:
            return wire.exchange(payloads, expect, deadline=deadline)
        finally:
            wire.close()


def corpus(seed: int, count: int) -> list[tuple[str, str, bytes]]:
    """(kind, label, digest of what would be sent) for each of the first `count` iterations."""
    out = []
    for i in range(count):
        case = make_case(seed, i, SEEDS, SCHEMAS, CURSORS)
        body = b"".join(case.payloads) if case.payloads else json.dumps(case.arguments, sort_keys=True).encode()
        out.append((case.kind, case.label, hashlib.sha1(body, usedforsecurity=False).digest()))
    return out


def label_seen(fragment: str) -> bool:
    return any(fragment in label for _, label, _ in COVERAGE)


COVERAGE = corpus(1, 1500)


def killed_by_guard() -> bool:
    proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])  # noqa: S603
    with guarded(proc, 0.3):
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            return False
    return proc.returncode is not None


def a_tool_error(text: str, body: Any = None) -> ToolResult:
    kind = {"error": "invalid_argument", "retryable": False} if body is None else body
    return ToolResult(True, text, kind, 0.1)


def new_panics_roundtrip() -> tuple[list[str], list[str]]:
    with tempfile.TemporaryDirectory(prefix="mcpfuzz-st-") as tmp:
        path = Path(tmp) / "stderr.log"
        path.write_text("INFO started\n")
        quiet, offset = new_panics(path, 0)
        with path.open("a") as fh:
            fh.write("thread 'main' panicked at src/x.rs:1:1:\nINFO after\n")
        loud, _ = new_panics(path, offset)
        return quiet, loud


def a_nested_depth(label: str) -> int:
    fragment = dict(STRING_FRAGMENTS)[label]
    return max(fragment.count(b"["), fragment.count(b"{"))


CASES: list[tuple[str, Callable[[], object], object]] = [
    ("a case is a pure function of seed and iteration", lambda: corpus(7, 200) == corpus(7, 200), True),
    ("another seed builds other cases", lambda: corpus(7, 200) == corpus(8, 200), False),
    (
        "a single iteration replays alone",
        lambda: make_case(3, 41, SEEDS, SCHEMAS, CURSORS) == make_case(3, 41, SEEDS, SCHEMAS, CURSORS),
        True,
    ),
    (
        "every mutation family appears in 1500 cases",
        lambda: [
            fragment
            for fragment in (
                "type-swap",
                "number ",
                "hostile-string",
                "big-string",
                "unknown-key",
                "drop-key",
                "path-attack",
                "cursor ",
                "raw ",
                "truncated",
                "two messages",
                "envelope",
                "id ",
                "method ",
                "before initialize",
                "repeated initialize",
                "notification",
                "cancel",
                "prompts/get",
                "resources/read",
                "tasks/",
                "completion/complete",
                "tools/call envelope",
            )
            if not label_seen(fragment)
        ],
        [],
    ),
    (
        "a minimal call holds the required fields only",
        lambda: seed_arguments(SCHEMAS["code_grep"]),
        {"pattern": "compute_total"},
    ),
    (
        "a required array gets one string",
        lambda: seed_arguments(SCHEMAS["memory_save"]),
        {"key": "fuzz/probe", "value": "v"},
    ),
    ("a required enum takes its first value", lambda: seed_arguments(SCHEMAS["code_refs"]), {"name": "compute_total"}),
    (
        "every tool gets a seed",
        lambda: sorted({tool for tool, _ in SEEDS}),
        ["code_grep", "code_refs", "index_rescan", "memory_save"],
    ),
    (
        "a tampered cursor always differs from the real one",
        lambda: all(
            tamper_cursor(random.Random(i), CURSORS["code_grep"], ["OTHER0000000"])[1] != CURSORS["code_grep"]
            for i in range(300)
        ),
        True,
    ),
    (
        "a tampered cursor takes every form over many draws",
        lambda: len({tamper_cursor(random.Random(i), CURSORS["code_grep"], ["OTHER0000000"])[0] for i in range(300)}),
        11,
    ),
    (
        "a cursor is read from a decoded body",
        lambda: extract_cursor(ToolResult(False, "", {"next_cursor": "abc12345"}, 0)),
        "abc12345",
    ),
    (
        "a cursor is read from TOON text",
        lambda: extract_cursor(ToolResult(False, "total: 1\nnext_cursor: AbCd-_12345", None, 0)),
        "AbCd-_12345",
    ),
    (
        "no cursor in an answer without one",
        lambda: extract_cursor(ToolResult(False, "total: 1", {"total": 1}, 0)),
        None,
    ),
    (
        "an oversized argument echoed whole is seen",
        lambda: echoes_argument({"q": "z" * 20_000}, "no file `" + "z" * 20_000 + "`"),
        True,
    ),
    ("an echoed slice is seen", lambda: echoes_argument({"q": "z" * 20_000}, "bad: " + "z" * 600), True),
    (
        "a JSON-escaped echo is seen",
        lambda: echoes_argument({"q": '"' * ECHO_MIN_ARGUMENT}, "bad: " + '\\"' * 600),
        True,
    ),
    ("a bounded echo is not an echo", lambda: echoes_argument({"q": "z" * 20_000}, "bad `" + "z" * 100 + "…`"), False),
    ("a short argument may be quoted", lambda: echoes_argument({"q": "z" * 100}, "bad `" + "z" * 100 + "`"), False),
    ("a clean answer passes", lambda: judge_tool(PROBLEM_FREE, "index_status", {}), []),
    (
        "panic text in an answer is flagged",
        lambda: judge_tool(ToolResult(False, "thread 'x' panicked at src/a.rs", {}, 0.1), "code_grep", {}),
        ["panic text in the answer"],
    ),
    (
        "an oversized answer is flagged",
        lambda: any("bytes" in p for p in judge_tool(ToolResult(False, "a" * 450_000, {}, 0.1), "code_grep", {})),
        True,
    ),
    (
        "an error without a kind is flagged",
        lambda: judge_tool(ToolResult(True, "bad", None, 0.1), "code_grep", {}),
        ["error without a structured kind"],
    ),
    ("an error with a kind passes", lambda: judge_tool(a_tool_error("bad"), "code_grep", {}), []),
    (
        "an error that is not a sentence is flagged",
        lambda: any(
            "error message of" in p for p in judge_tool(a_tool_error("e" * (MAX_ERROR_TEXT_BYTES + 1)), "code_grep", {})
        ),
        True,
    ),
    (
        "an error quoting the argument is flagged",
        lambda: judge_tool(a_tool_error("no file `" + "z" * 20_000 + "`"), "code_read", {"path": "z" * 20_000}).count(
            "an oversized argument is echoed back"
        ),
        1,
    ),
    (
        "a slow answer is flagged",
        lambda: any(p.startswith("took") for p in judge_tool(ToolResult(False, "ok", {}, 30.0), "index_status", {})),
        True,
    ),
    (
        "a waiting inbox may take longer",
        lambda: judge_tool(ToolResult(False, "ok", {}, 30.0), "agent_inbox", {"wait_secs": 40}),
        [],
    ),
    (
        "a waiting inbox has its own deadline",
        lambda: any(
            p.startswith("took")
            for p in judge_tool(ToolResult(False, "ok", {}, WAIT_ALLOWANCE_SECS + 5), "agent_inbox", {"wait_secs": 40})
        ),
        True,
    ),
    (
        "well-formed replies pass the wire judge",
        lambda: judge_lines(
            [
                b'{"jsonrpc":"2.0","id":1,"result":{}}\n',
                b'{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse"}}\n',
                b'{"jsonrpc":"2.0","id":2,"method":"ping"}\n',
            ]
        )[0],
        [],
    ),
    ("a non-JSON stdout line is flagged", lambda: len(judge_lines([b"hello\n"])[0]), 1),
    ("a wrong version is flagged", lambda: len(judge_lines([b'{"jsonrpc":"1.0","id":1,"result":{}}\n'])[0]), 1),
    (
        "a reply with result and error is flagged",
        lambda: len(judge_lines([b'{"jsonrpc":"2.0","id":1,"result":{},"error":{"code":1,"message":"x"}}\n'])[0]),
        1,
    ),
    ("a reply with neither is flagged", lambda: len(judge_lines([b'{"jsonrpc":"2.0","id":1}\n'])[0]), 1),
    (
        "an error without an integer code is flagged",
        lambda: len(judge_lines([b'{"jsonrpc":"2.0","id":1,"error":{"code":"x","message":"m"}}\n'])[0]),
        1,
    ),
    (
        "a panic on stdout is flagged",
        lambda: len(
            judge_lines([b'{"jsonrpc":"2.0","id":1,"error":{"code":1,"message":"thread \'a\' panicked"}}\n'])[0]
        ),
        1,
    ),
    (
        "an oversized line is flagged",
        lambda: any(
            "reply line" in p
            for p in judge_lines([b'{"jsonrpc":"2.0","id":1,"result":"' + b"a" * MAX_LINE_BYTES + b'"}\n'])[0]
        ),
        True,
    ),
    ("a deep array fragment reaches the depth", lambda: a_nested_depth("deep-array") >= NESTING_DEPTH, True),
    ("a deep object fragment reaches the depth", lambda: a_nested_depth("deep-object") >= NESTING_DEPTH, True),
    ("an invalid UTF-8 fragment is not UTF-8", lambda: _decodes(dict(STRING_FRAGMENTS)["invalid-utf8-ff"]), False),
    (
        "a lone surrogate fragment is an escape, not UTF-8 bytes",
        lambda: dict(STRING_FRAGMENTS)["lone-high-surrogate"],
        b'"\\ud800"',
    ),
    (
        "raw cases leave no placeholder behind",
        lambda: [
            i
            for i in range(300)
            if any(
                PLACEHOLDER in p or b"@@FRAG@@" in p for p in raw_tool_case(random.Random(i), SEEDS, SCHEMAS).payloads
            )
        ],
        [],
    ),
    (
        "raw cases carry their fragment",
        lambda: all(raw_tool_case(random.Random(i), SEEDS, SCHEMAS).payloads[0].endswith(b"\n") for i in range(100)),
        True,
    ),
    (
        "a request is one JSON line",
        lambda: json.loads(request("tools/list", {}, "a")),
        {"jsonrpc": "2.0", "id": "a", "method": "tools/list", "params": {}},
    ),
    (
        "every usable id variant is valid JSON",
        lambda: all(json.loads(raw) is not None for _, raw, usable in ID_VARIANTS if usable),
        True,
    ),
    ("exit 101 is a crash", lambda: crashed(101), True),
    ("death by signal is a crash", lambda: crashed(-11), True),
    ("exit 0 is not a crash", lambda: crashed(0), False),
    ("exit 1 is not a crash", lambda: crashed(1), False),
    ("a running process is not a crash", lambda: crashed(None), False),
    ("a panic written to stderr is seen once", new_panics_roundtrip, ([], ["thread 'main' panicked at src/x.rs:1:1:"])),
    ("the watchdog kills a stuck process", killed_by_guard, True),
    (
        "a reply and the ping are collected",
        lambda: (lambda ex: (ex.sentinel_ok, ex.missing, len(ex.replies), ex.eof))(
            stub_exchange("echo", [request("tools/list", {}, "a")], ["a"])
        ),
        (True, [], 1, False),
    ),
    (
        "a parse error reply is collected and valid",
        lambda: (lambda ex: (ex.sentinel_ok, judge_lines(ex.replies)[0]))(stub_exchange("echo", [b"{not json\n"], [])),
        (True, []),
    ),
    (
        "a server that ignores the ping is a hang",
        lambda: (lambda ex: (ex.sentinel_ok, ex.eof))(
            stub_exchange("hang", [request("tools/list", {}, "a")], [], deadline=1.0)
        ),
        (False, False),
    ),
    (
        "a server that exits is seen",
        lambda: (lambda ex: ex.eof or ex.write_failed)(stub_exchange("die", [request("tools/list", {}, "a")], [])),
        True,
    ),
    (
        "an unanswered request id is reported",
        lambda: (lambda ex: (ex.sentinel_ok, ex.missing))(
            stub_exchange("drop", [request("x/y", {}, "gone")], ["gone"], deadline=1.0)
        ),
        (True, ['"gone"']),
    ),
    (
        "noise on stdout reaches the wire judge",
        lambda: len(judge_lines(stub_exchange("noise", [request("tools/list", {}, "a")], ["a"]).replies)[0]) > 0,
        True,
    ),
]


def _decodes(data: bytes) -> bool:
    try:
        data.decode("utf-8")
    except UnicodeDecodeError:
        return False
    return True


def main() -> int:
    started = time.monotonic()
    failures = 0
    for name, run, want in CASES:
        got = run()
        good = got == want
        failures += 0 if good else 1
        detail = "" if good else f": got {got!r}, want {want!r}"
        sys.stdout.write(f"{'ok  ' if good else 'BAD '} {name}{detail}\n")
    sys.stdout.write(
        f"\n{len(CASES) - failures}/{len(CASES)} cases behaved as expected ({time.monotonic() - started:.1f}s)\n"
    )
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
