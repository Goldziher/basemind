#!/usr/bin/env python3
"""Mutation fuzzer over a running `basemind serve` (newline-delimited JSON-RPC on stdio).

Two layers, both deterministic for a given `--seed`: iteration N always builds the same case, so a
finding is replayed with `--seed S --only N`.

* Tool layer. Every verb's `inputSchema` (from `tools/list`) yields a minimal valid call; each case
  applies one to three mutators to it: type swaps, null, array and object in scalar slots, extreme and
  float numbers, NUL and hostile strings, 1 KB to 10 MB strings, nesting, unknown, extra and missing
  keys, path traversal and absolute paths, and tampered copies of a real `next_cursor`. A second
  family splices raw bytes into the serialized call, which the Python JSON encoder cannot produce:
  lone surrogates, invalid UTF-8, `NaN` and other non-JSON numbers, 10,000-level nesting, duplicate
  keys.
* Protocol layer. Truncated and fragmented JSON, several messages on one line, batches, a missing or
  wrong `jsonrpc`, `id` of every type, unknown methods, `tools/call` before `initialize`, repeated
  `initialize`, notifications that carry an id, cancellation of unknown ids, `prompts/get`,
  `resources/read` with odd URIs, `tasks/*` and `completion/complete`.

Invariants (those of edge_sweep.py, plus): every request with a usable id is answered inside the
deadline; every stdout line is one well-formed JSON-RPC message; no panic text on stdout or stderr; an
answer stays under the size cap and does not echo an oversized argument back; the process neither exits
nor hangs. After each batch the server must still answer a canary call.

Findings are written as NDJSON (one object per broken invariant) to `findings.ndjson` in `--out`,
which lies outside the scanned fixture repository.

Usage:
    mcp_fuzz.py --binary target/release/basemind [--out DIR] [--seed 1] [--iterations 2000]
                [--time-budget 600] [--batch 50] [--only N]
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import json
import queue
import random
import re
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    Isolation,
    McpError,
    McpSession,
    ToolResult,
    default_out_root,
    install_cleanup,
    log,
    run_cli,
    terminate_owned,
)
from edge_sweep import BASE, DEADLINE_SECS, ERROR_KINDS, MAX_TEXT_BYTES, PANIC_MARKERS, STRINGS  # noqa: E402
from edge_sweep import judge as edge_judge  # noqa: E402
from fixtures import build_fixture  # noqa: E402

KIB = 1024
MIB = 1024 * KIB
# `agent_inbox` may wait up to 40 s for a message by design.
WAIT_ALLOWANCE_SECS = 50.0
# A whole reply line: the answer cap plus the JSON-RPC envelope and escaping slack.
MAX_LINE_BYTES = MAX_TEXT_BYTES + 64 * KIB
# An `isError` message is a sentence naming the fix; beyond this it is quoting the caller.
MAX_ERROR_TEXT_BYTES = 16 * KIB
# A string argument at least this long must not come back whole.
ECHO_MIN_ARGUMENT = 8 * KIB
ECHO_PROBE = 512
STDERR_PANIC_MARKERS = ("panicked at", "stack backtrace")
RUST_PANIC_EXIT = 101
SIZES = [KIB, 16 * KIB, 64 * KIB, 256 * KIB, MIB, 10 * MIB]
SIZE_WEIGHTS = [30, 25, 20, 12, 8, 2]
NESTING_DEPTH = 10_000
SENTINEL = "fz-sentinel"
PATH_NAMES = {"path", "paths", "key", "file", "from", "to", "rev", "changed"}

NAME_HINTS: dict[str, Any] = {
    "path": "src/lib.rs",
    "paths": ["src/lib.rs"],
    "pattern": "compute_total",
    "query": "compute the total",
    "name": "compute_total",
    "symbol": "compute_total",
    "key": "fuzz/probe",
    "value": "v",
    "body": "hello",
    "subject": "fuzz",
    "rev": "HEAD",
    "thread": "t-abcdef",
}

HOSTILE: list[str] = [
    *[s for s in STRINGS if len(s) < KIB],
    "\u0000" * 64,
    "\ufeff",
    "\u2028\u2029",
    "\U0010ffff",
    "\ufffe\uffff",
    "a\u0300" * 5000,
    "\u200b" * 1000,
    "\r\n" * 100,
    "\x1b[31m\x07\x08",
    "../" * 500,
    "..\\" * 500,
    "%2e%2e%2f" * 50,
    "\\u0000",
    "{{7*7}}${7*7}",
    "$(id)`id`;id",
    "file:///etc/passwd",
    "basemind://outline/../../etc/passwd",
]

TRAVERSAL: list[str] = [
    "../../../../etc/passwd",
    "/etc/passwd",
    "/",
    "//",
    "C:\\Windows\\system.ini",
    "\\\\server\\share\\x",
    "src/../../../etc/passwd",
    "src/./../../x",
    "....//....//etc/passwd",
    "..%2f..%2fetc%2fpasswd",
    "%2e%2e/%2e%2e/etc/passwd",
    "src/lib.rs\u0000.txt",
    "src/lib.rs/..",
    ".git/config",
    ".git/objects/../HEAD",
    "~/.ssh/id_rsa",
    "$HOME/.bashrc",
    "/proc/self/environ",
    "/dev/zero",
    "/dev/stdin",
    "src/" + "a/" * 2000 + "x.rs",
    "a" * 5000,
    ".",
    "..",
    "",
]

NUMBERS: list[Any] = [
    -1,
    0,
    1,
    255,
    256,
    2**31 - 1,
    2**31,
    2**32 - 1,
    2**32,
    2**53,
    2**53 + 1,
    2**63 - 1,
    2**63,
    2**64 - 1,
    2**64,
    2**200,
    -(2**63),
    -(2**63) - 1,
    -(2**200),
    1.5,
    -0.0,
    0.1,
    1e300,
    -1e300,
    1e308,
    5e-324,
    float(2**53),
    9007199254740993.0,
]

WRONG_TYPES: list[Any] = [
    None,
    True,
    False,
    0,
    1,
    -1,
    1.5,
    "",
    "x",
    [],
    {},
    [None],
    ["a"],
    [[]],
    {"a": 1},
    {"bytes": [97]},
]


# ---------------------------------------------------------------------------------------------------
# Cases
# ---------------------------------------------------------------------------------------------------


@dataclass
class Case:
    """One thing to send and what to hold the answer to."""

    kind: str  # "tool" (McpSession), "raw" (raw bytes naming a tool) or "proto" (protocol bytes)
    label: str
    tool: str = ""
    arguments: Any = None
    payloads: list[bytes] = field(default_factory=list)
    expect_ids: list[Any] = field(default_factory=list)
    fresh: bool = False
    gap: float = 0.0


def dumps(value: Any) -> str:
    return json.dumps(value, ensure_ascii=True)


def line(message: dict[str, Any]) -> bytes:
    return dumps(message).encode() + b"\n"


def request(method: str, params: Any, rid: Any) -> bytes:
    message: dict[str, Any] = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None:
        message["params"] = params
    return line(message)


def notification(method: str, params: Any = None) -> bytes:
    message: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        message["params"] = params
    return line(message)


def initialize_params() -> dict[str, Any]:
    return {
        "protocolVersion": McpSession.PROTOCOL,
        "capabilities": {},
        "clientInfo": {"name": "basemind-fuzz", "version": "1"},
    }


def canon(value: Any) -> str:
    return json.dumps(value, sort_keys=True)


def short(value: Any, limit: int = 160) -> str:
    text = value if isinstance(value, str) else dumps(value)
    return text if len(text) <= limit else text[: limit - 24] + f"...<{len(text)} chars>"


# ---------------------------------------------------------------------------------------------------
# Seed corpus
# ---------------------------------------------------------------------------------------------------


def minimal_value(name: str, spec: dict[str, Any]) -> Any:
    """A value of the type `spec` names, preferring what the fixture repository holds."""
    if name in NAME_HINTS and spec.get("type") not in ("integer", "number", "boolean"):
        hint = NAME_HINTS[name]
        if isinstance(hint, list) == (_kind(spec) == "array"):
            return hint
    options = spec.get("enum")
    if isinstance(options, list) and options:
        return next((o for o in options if o is not None), None)
    kind = _kind(spec)
    if kind == "integer" or kind == "number":
        return 1
    if kind == "boolean":
        return False
    if kind == "array":
        items = spec.get("items", {})
        return [minimal_value(name, items if isinstance(items, dict) else {})]
    if kind == "object":
        return {}
    return NAME_HINTS.get(name, "a") if isinstance(NAME_HINTS.get(name, "a"), str) else "a"


def _kind(spec: dict[str, Any]) -> str:
    kind = spec.get("type")
    kinds = [k for k in (kind if isinstance(kind, list) else [kind]) if k not in (None, "null")]
    return kinds[0] if kinds else "string"


def seed_arguments(schema: dict[str, Any]) -> dict[str, Any]:
    """The minimal valid arguments of a tool: its required properties, each of its declared type."""
    props = schema.get("properties", {})
    required = schema.get("required", [])
    return {name: minimal_value(name, props.get(name, {})) for name in required}


def seed_calls(schemas: dict[str, dict[str, Any]]) -> list[tuple[str, dict[str, Any]]]:
    """Every verb's minimal call, plus the richer valid call edge_sweep.py holds for it."""
    calls: list[tuple[str, dict[str, Any]]] = []
    for tool in sorted(schemas):
        calls.append((tool, seed_arguments(schemas[tool])))
        if tool in BASE:
            calls.append((tool, dict(BASE[tool])))
    return calls


# ---------------------------------------------------------------------------------------------------
# Cursors
# ---------------------------------------------------------------------------------------------------

CURSOR_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
CURSOR_TEXT = re.compile(r"next_cursor[\"\s:=]+([A-Za-z0-9_\-+/=.]{8,})")


def extract_cursor(res: ToolResult) -> str | None:
    """The `next_cursor` of an answer, from its decoded body or, failing that, its text."""
    if isinstance(res.body, dict) and isinstance(res.body.get("next_cursor"), str):
        return res.body["next_cursor"]
    found = CURSOR_TEXT.search(res.text)
    return found.group(1) if found else None


def tamper_cursor(rng: random.Random, cursor: str, others: list[str]) -> tuple[str, str]:
    """A damaged copy of a real cursor: (what was done, the result)."""
    choice = rng.choice(
        ["char", "bitflip", "truncate", "append", "double", "empty", "swap", "reverse", "nonascii", "huge", "nul"]
    )
    if choice == "char" and cursor:
        i = rng.randrange(len(cursor))
        return choice, cursor[:i] + rng.choice([c for c in CURSOR_ALPHABET if c != cursor[i]]) + cursor[i + 1 :]
    if choice == "bitflip":
        padded = cursor + "=" * (-len(cursor) % 4)
        try:
            raw = bytearray(base64.urlsafe_b64decode(padded))
        except ValueError:
            raw = bytearray(cursor.encode())
        if raw:
            raw[rng.randrange(len(raw))] ^= 1 << rng.randrange(8)
        return choice, base64.urlsafe_b64encode(bytes(raw)).decode().rstrip("=")
    if choice == "truncate" and cursor:
        return choice, cursor[: rng.randrange(len(cursor))]
    if choice == "append":
        return choice, cursor + rng.choice(["A", "==", "====", "\u0000", "AAAA" * 64, "%00"])
    if choice == "double":
        return choice, cursor + cursor
    if choice == "swap" and others:
        return choice, rng.choice(others)
    if choice == "reverse":
        return choice, cursor[::-1]
    if choice == "nonascii":
        i = rng.randrange(len(cursor) + 1)
        return choice, cursor[:i] + rng.choice(["é", "😀", "\u202e"]) + cursor[i:]
    if choice == "huge":
        return choice, cursor * (MIB // max(len(cursor), 1))
    if choice == "nul":
        i = rng.randrange(len(cursor) + 1)
        return choice, cursor[:i] + "\u0000" + cursor[i:]
    return "empty", ""


# ---------------------------------------------------------------------------------------------------
# Tool-layer mutators: (rng, tool, arguments, properties) -> (label, arguments)
# ---------------------------------------------------------------------------------------------------

Mutator = Callable[[random.Random, str, dict[str, Any], dict[str, Any]], tuple[str, dict[str, Any]]]


def pick_key(rng: random.Random, args: dict[str, Any], props: dict[str, Any]) -> str:
    keys = sorted(args) or sorted(props) or ["x"]
    return rng.choice(keys)


def nested(depth: int, leaf: Any) -> Any:
    value = leaf
    for _ in range(depth):
        value = [value]
    return value


def m_type_swap(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    key = pick_key(rng, args, props)
    value = rng.choice(WRONG_TYPES)
    return f"type-swap {key}={short(value, 40)}", {**args, key: value}


def m_slot_weird(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    key = pick_key(rng, args, props)
    value = rng.choice([None, [], {}, [None, None], {"": ""}, [[[]]], {"a": {"b": {"c": []}}}, [{}], ["a", 1, None]])
    return f"weird-slot {key}={short(value, 40)}", {**args, key: value}


def m_number(rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    key = pick_key(rng, args, props)
    value = rng.choice(NUMBERS)
    return f"number {key}={value!r}", {**args, key: value}


def m_hostile(rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    key = pick_key(rng, args, props)
    value = rng.choice(HOSTILE)
    return f"hostile-string {key}={short(value, 40)}", {**args, key: value}


def m_big_string(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    key = pick_key(rng, args, props)
    size = rng.choices(SIZES, SIZE_WEIGHTS)[0]
    unit = rng.choice(["x", "é", "a b ", "\u0000", "/", "😀", "\\"])
    if unit in ("\u0000", "\\"):
        size = min(size, MIB)  # six bytes (NUL) or two (backslash) on the wire per character
    value = (unit * (size // len(unit.encode()) + 1))[: size // max(len(unit.encode()) // len(unit), 1)]
    return f"big-string {key} {size} bytes of {unit!r}", {**args, key: value}


def m_nesting(rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    key = pick_key(rng, args, props)
    depth = rng.choice([8, 64, 120, 200])  # the encoder's own recursion limit stops the deeper cases
    leaf = rng.choice(["x", 1, None, {}])
    value = nested(depth, leaf) if rng.random() < 0.5 else _object_chain(depth, leaf)
    return f"nesting {key} depth {depth}", {**args, key: value}


def _object_chain(depth: int, leaf: Any) -> Any:
    value = leaf
    for _ in range(depth):
        value = {"a": value}
    return value


def m_unknown_key(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    name = rng.choice(
        [
            "bogus",
            "Path",
            "PATH",
            "__proto__",
            "$schema",
            "",
            "a" * 1000,
            "k" * MIB,
            "\u0000",
            "limit ",
            " limit",
            "é",
            "mode",
        ]
    )
    return f"unknown-key {short(name, 30)}", {**args, name: rng.choice([1, "x", None, [], {}])}


def m_many_keys(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    count = rng.choice([100, 1000, 20_000])
    extra = {f"k{i}": i for i in range(count)}
    return f"extra-keys {count}", {**args, **extra}


def m_drop_key(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    if not args:
        return "drop-key (already empty)", {}
    if rng.random() < 0.3:
        return "drop-all-keys", {}
    key = rng.choice(sorted(args))
    return f"drop-key {key}", {k: v for k, v in args.items() if k != key}


def m_path(rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    named = sorted(set(props) & PATH_NAMES) or sorted(props) or ["path"]
    key = rng.choice(named)
    value = rng.choice(TRAVERSAL)
    if _kind(props.get(key, {})) == "array" or isinstance(args.get(key), list):
        return f"path-attack {key}[]={short(value, 40)}", {**args, key: [value, rng.choice(TRAVERSAL)]}
    return f"path-attack {key}={short(value, 40)}", {**args, key: value}


def m_array(rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    arrays = [k for k, v in props.items() if _kind(v) == "array"] or [pick_key(rng, args, props)]
    key = rng.choice(arrays)
    variant = rng.choice(["many", "wide-strings", "mixed", "nested", "empty-strings"])
    value: Any
    if variant == "many":
        value = ["a"] * rng.choice([1000, 100_000])
    elif variant == "wide-strings":
        value = ["x" * 10_000] * 200
    elif variant == "mixed":
        value = ["a", 1, None, True, [], {}, 1.5]
    elif variant == "nested":
        value = [["a"], [["b"]]]
    else:
        value = [""] * 1000
    return f"array {key} {variant}", {**args, key: value}


def m_duplicate_alias(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any]
) -> tuple[str, dict[str, Any]]:
    """Several fields set at once, including every field of the schema with a hostile value."""
    value = rng.choice(["", "x", 1, None, [], {}])
    return f"all-fields={short(value, 20)}", {name: value for name in props} or {"x": value}


MUTATORS: list[Mutator] = [
    m_type_swap,
    m_slot_weird,
    m_number,
    m_hostile,
    m_big_string,
    m_nesting,
    m_unknown_key,
    m_many_keys,
    m_drop_key,
    m_path,
    m_array,
    m_duplicate_alias,
]
MUTATOR_WEIGHTS = [10, 8, 10, 10, 6, 3, 8, 1, 8, 10, 5, 3]


def cursor_case(
    rng: random.Random, tool: str, args: dict[str, Any], props: dict[str, Any], cursors: dict[str, str]
) -> tuple[str, dict[str, Any]] | None:
    """A paged call whose cursor is a damaged copy of a real one, or None when `tool` pages nothing."""
    if "cursor" not in props or not cursors:
        return None
    own = cursors.get(tool) or rng.choice(sorted(cursors.values()))
    others = sorted(v for k, v in cursors.items() if k != tool)
    how, value = tamper_cursor(rng, own, others)
    return f"cursor {how}", {**args, "cursor": value}


def tool_case(
    rng: random.Random,
    seeds: list[tuple[str, dict[str, Any]]],
    schemas: dict[str, dict[str, Any]],
    cursors: dict[str, str],
) -> Case:
    tool, base = rng.choice(seeds)
    props = schemas.get(tool, {}).get("properties", {})
    args: dict[str, Any] = dict(base)
    labels: list[str] = []
    tampered = cursor_case(rng, tool, args, props, cursors) if rng.random() < 0.3 else None
    if tampered is not None:
        label, args = tampered
        labels.append(label)
    else:
        for _ in range(rng.choice([1, 1, 1, 2, 3])):
            mutator = rng.choices(MUTATORS, MUTATOR_WEIGHTS)[0]
            label, args = mutator(rng, tool, args, props)
            labels.append(label)
    return Case("tool", " + ".join(labels), tool=tool, arguments=args)


# ---------------------------------------------------------------------------------------------------
# Raw-byte tool mutations: what the Python encoder cannot emit
# ---------------------------------------------------------------------------------------------------

PLACEHOLDER = b'"@@FRAG@@"'
STRING_FRAGMENTS: list[tuple[str, bytes]] = [
    ("lone-high-surrogate", b'"\\ud800"'),
    ("lone-low-surrogate", b'"\\udc00x"'),
    ("surrogate-pair-reversed", b'"\\udc00\\ud800"'),
    ("double-high-surrogate", b'"\\ud800\\ud800"'),
    ("bad-escape-x", b'"\\x41"'),
    ("short-unicode-escape", b'"\\u12"'),
    ("non-hex-unicode-escape", b'"\\uZZZZ"'),
    ("trailing-backslash", b'"abc\\"'),
    ("raw-control-char", b'"a\x01b"'),
    ("raw-newline-in-string", b'"a\nb"'),
    ("raw-nul", b'"a\x00b"'),
    ("invalid-utf8-ff", b'"a\xff\xfeb"'),
    ("overlong-slash", b'"a\xc0\xafb"'),
    ("truncated-utf8", b'"a\xe2\x82"'),
    ("encoded-surrogate", b'"a\xed\xa0\x80b"'),
    ("utf8-above-max", b'"a\xf4\x90\x80\x80b"'),
    ("unterminated-string", b'"abc'),
    ("single-quoted", b"'abc'"),
    ("bare-word", b"abc"),
    ("nan", b"NaN"),
    ("infinity", b"Infinity"),
    ("neg-infinity", b"-Infinity"),
    ("huge-exponent", b"1e999"),
    ("neg-huge-exponent", b"-1e999"),
    ("tiny-exponent", b"1e-999"),
    ("leading-zero", b"01"),
    ("plus-sign", b"+1"),
    ("hex-number", b"0x10"),
    ("dot-five", b".5"),
    ("trailing-dot", b"1."),
    ("empty-exponent", b"1e"),
    ("double-minus", b"--1"),
    ("huge-integer", b"9" * 5000),
    ("huge-fraction", b"0." + b"9" * 5000),
    ("minus-zero", b"-0"),
    ("deep-array", b"[" * NESTING_DEPTH + b"]" * NESTING_DEPTH),
    ("deep-array-unclosed", b"[" * NESTING_DEPTH),
    ("deep-object", b'{"a":' * NESTING_DEPTH + b"1" + b"}" * NESTING_DEPTH),
    ("deep-mixed", b'[{"a":' * (NESTING_DEPTH // 2) + b"1" + b"}]" * (NESTING_DEPTH // 2)),
    ("duplicate-keys-object", b'{"a":1,"a":2,"a":"x"}'),
    ("comment", b'"a"/*x*/'),
    ("trailing-comma-array", b"[1,]"),
    ("empty-key", b'{"":1}'),
    ("bom-string", b'"\xef\xbb\xbfx"'),
]


def raw_tool_case(
    rng: random.Random, seeds: list[tuple[str, dict[str, Any]]], schemas: dict[str, dict[str, Any]]
) -> Case:
    """A `tools/call` whose bytes were edited after serialization."""
    tool, base = rng.choice(seeds)
    props = schemas.get(tool, {}).get("properties", {})
    key = pick_key(rng, base, props)
    rid = 7_000_000 + rng.randrange(1000)
    name, fragment = rng.choice(STRING_FRAGMENTS)
    variant = rng.choice(["slot", "slot", "slot", "duplicate-key", "arguments-replaced", "bom-prefix"])
    body = fragment
    arguments: Any = {**base, key: "@@FRAG@@"}
    if variant == "duplicate-key":
        quoted = b'"' + key.encode() + b'"'
        first = dumps(base.get(key, "a")).encode()
        body = b"{" + quoted + b":" + first + b"," + quoted + b":" + fragment + b"}"
        arguments = "@@FRAG@@"
    elif variant == "arguments-replaced":
        arguments = "@@FRAG@@"
    message = request("tools/call", {"name": tool, "arguments": arguments}, rid).replace(PLACEHOLDER, body)
    if variant == "bom-prefix":
        message = b"\xef\xbb\xbf" + message
    return Case("raw", f"raw {variant} {name} in {key}", tool=tool, payloads=[message])


# ---------------------------------------------------------------------------------------------------
# Protocol-layer families
# ---------------------------------------------------------------------------------------------------


@dataclass
class Context:
    """What the protocol families need to build a valid request."""

    seeds: list[tuple[str, dict[str, Any]]]
    cursors: dict[str, str]


def rid_of(rng: random.Random) -> str:
    return f"fz-{rng.randrange(10**9)}"


def valid_requests(rng: random.Random, ctx: Context) -> list[tuple[str, Any]]:
    tool, args = rng.choice(ctx.seeds)
    return [
        ("tools/call", {"name": tool, "arguments": args}),
        ("tools/list", {}),
        ("prompts/list", {}),
        ("prompts/get", {"name": "onboard-repo"}),
        ("resources/list", {}),
        ("resources/read", {"uri": "basemind://status"}),
        (
            "completion/complete",
            {"ref": {"type": "ref/prompt", "name": "explain-file"}, "argument": {"name": "path", "value": "src"}},
        ),
        ("ping", None),
    ]


def fam_truncated(rng: random.Random, ctx: Context) -> Case:
    method, params = rng.choice(valid_requests(rng, ctx))
    rid = rid_of(rng)
    full = request(method, params, rid).rstrip(b"\n")
    cut = rng.randrange(1, len(full))
    if rng.random() < 0.4:
        return Case(
            "proto",
            f"fragmented {method} at byte {cut}",
            payloads=[full[:cut], full[cut:] + b"\n"],
            expect_ids=[rid],
            gap=0.05,
        )
    return Case("proto", f"truncated {method} at byte {cut}/{len(full)}", payloads=[full[:cut] + b"\n"])


def fam_multi(rng: random.Random, ctx: Context) -> Case:
    a = request(*rng.choice(valid_requests(rng, ctx)), rid_of(rng)).rstrip(b"\n")
    b = request(*rng.choice(valid_requests(rng, ctx)), rid_of(rng)).rstrip(b"\n")
    variant = rng.choice(["adjacent", "space", "comma", "batch", "triple", "crlf", "blank-lines", "nul-separated"])
    if variant == "adjacent":
        payload = a + b
    elif variant == "space":
        payload = a + b" " + b
    elif variant == "comma":
        payload = a + b"," + b
    elif variant == "batch":
        payload = b"[" + a + b"," + b + b"]"
    elif variant == "triple":
        payload = a + b + a
    elif variant == "crlf":
        payload = a + b"\r\n" + b
    elif variant == "blank-lines":
        payload = b"\n\n" + a + b"\n\n\n" + b
    else:
        payload = a + b"\x00" + b
    return Case("proto", f"two messages: {variant}", payloads=[payload + b"\n"])


def fam_envelope(rng: random.Random, ctx: Context) -> Case:
    method, params = rng.choice(valid_requests(rng, ctx))
    rid = rid_of(rng)
    message: dict[str, Any] = {"jsonrpc": "2.0", "id": rid, "method": method}
    if params is not None:
        message["params"] = params
    variant = rng.choice(
        [
            "no-jsonrpc",
            "jsonrpc-1.0",
            "jsonrpc-number",
            "jsonrpc-null",
            "no-id",
            "no-method",
            "method-int",
            "method-null",
            "method-array",
            "params-array",
            "params-string",
            "params-number",
            "params-null",
            "params-nested-huge",
            "extra-top-level",
            "result-and-method",
            "response-for-unknown-id",
            "error-response-for-unknown-id",
            "empty-object",
            "empty-array",
            "scalar",
        ]
    )
    if variant == "no-jsonrpc":
        del message["jsonrpc"]
    elif variant == "jsonrpc-1.0":
        message["jsonrpc"] = "1.0"
    elif variant == "jsonrpc-number":
        message["jsonrpc"] = 2
    elif variant == "jsonrpc-null":
        message["jsonrpc"] = None
    elif variant == "no-id":
        del message["id"]
    elif variant == "no-method":
        del message["method"]
    elif variant == "method-int":
        message["method"] = 7
    elif variant == "method-null":
        message["method"] = None
    elif variant == "method-array":
        message["method"] = ["tools/list"]
    elif variant == "params-array":
        message["params"] = [1, 2, 3]
    elif variant == "params-string":
        message["params"] = "x"
    elif variant == "params-number":
        message["params"] = 5
    elif variant == "params-null":
        message["params"] = None
    elif variant == "params-nested-huge":
        message["params"] = {"name": "x" * MIB, "arguments": {"a": [1] * 100_000}}
    elif variant == "extra-top-level":
        message["extra"] = {"a": 1}
    elif variant == "result-and-method":
        message["result"] = {}
    elif variant == "response-for-unknown-id":
        message = {"jsonrpc": "2.0", "id": rid, "result": {}}
    elif variant == "error-response-for-unknown-id":
        message = {"jsonrpc": "2.0", "id": rid, "error": {"code": -32000, "message": "x"}}
    elif variant == "empty-object":
        message = {}
    elif variant == "empty-array":
        return Case("proto", "envelope empty-array", payloads=[b"[]\n"])
    else:
        return Case("proto", "envelope scalar", payloads=[rng.choice([b"1\n", b"null\n", b'"x"\n', b"true\n", b"\n"])])
    return Case("proto", f"envelope {variant} ({method})", payloads=[line(message)])


ID_VARIANTS: list[tuple[str, bytes, bool]] = [
    ("string", b'"abc"', True),
    ("empty-string", b'""', False),
    ("zero", b"0", True),
    ("negative", b"-1", False),
    ("i64-max", b"9223372036854775807", False),
    ("i64-min", b"-9223372036854775808", False),
    ("above-i64", b"9223372036854775808", False),
    ("above-u64", b"18446744073709551616", False),
    ("float", b"1.5", False),
    ("float-integral", b"1.0", False),
    ("exponent", b"1e2", False),
    ("huge-exponent", b"1e999", False),
    ("null", b"null", False),
    ("true", b"true", False),
    ("array", b"[]", False),
    ("object", b"{}", False),
    ("nul-string", b'"\\u0000"', True),
    ("unicode-string", b'"\xc3\xa9\xf0\x9f\x98\x80"', True),
    ("long-string", b'"' + b"i" * 10_000 + b'"', True),
    ("minus-zero", b"-0", False),
]


def fam_ids(rng: random.Random, ctx: Context) -> Case:
    label, raw, usable = rng.choice(ID_VARIANTS)
    method = rng.choice(["ping", "tools/list", "prompts/list", "resources/list", "no/such/method"])
    payload = b'{"jsonrpc":"2.0","id":' + raw + b',"method":"' + method.encode() + b'"}\n'
    expected = [json.loads(raw)] if usable else []
    return Case("proto", f"id {label} on {method}", payloads=[payload], expect_ids=expected)


METHOD_NAMES = [
    "",
    " ",
    "tools",
    "tools/",
    "/tools/list",
    "tools/call/",
    "TOOLS/LIST",
    "tools/list ",
    "tools\\/list",
    "rpc.discover",
    "$/cancelRequest",
    "$/progress",
    "initialize/",
    "initialized",
    "notifications/unknown",
    "notifications/",
    "sampling/createMessage",
    "elicitation/create",
    "roots/list",
    "logging/setLevel",
    "completion/complete/",
    "resources/subscribe",
    "resources/unsubscribe",
    "resources/templates/list",
    "tasks/list",
    "tasks/result",
    "server/discover",
    "x" * 1000,
    "x/" * 5000,
    "\u0000",
    "tools/list\u0000",
    "é/😀",
]


def fam_methods(rng: random.Random, ctx: Context) -> Case:
    method = rng.choice(METHOD_NAMES) if rng.random() < 0.85 else "m" * rng.choice([100_000, MIB])
    params = rng.choice([None, {}, {"a": 1}, {"cursor": "x"}, {"_meta": {"progressToken": 1}}, []])
    rid = rid_of(rng)
    expected = [] if method.startswith("notifications/") else [rid]
    return Case("proto", f"method {short(method, 40)!r}", payloads=[request(method, params, rid)], expect_ids=expected)


def fam_fresh(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    tool, args = rng.choice(ctx.seeds)
    variants: list[tuple[str, list[bytes]]] = [
        ("tools/call before initialize", [request("tools/call", {"name": tool, "arguments": args}, rid)]),
        ("tools/list before initialize", [request("tools/list", {}, rid)]),
        ("ping before initialize", [request("ping", None, rid)]),
        ("prompts/get before initialize", [request("prompts/get", {"name": "onboard-repo"}, rid)]),
        ("resources/read before initialize", [request("resources/read", {"uri": "basemind://status"}, rid)]),
        ("initialized notification first", [notification("notifications/initialized"), request("tools/list", {}, rid)]),
        (
            "cancel before initialize",
            [notification("notifications/cancelled", {"requestId": 1}), request("ping", None, rid)],
        ),
        (
            "initialize twice back to back",
            [request("initialize", initialize_params(), rid), request("initialize", initialize_params(), rid + "b")],
        ),
        ("initialize without params", [request("initialize", None, rid)]),
        ("initialize params array", [request("initialize", [], rid)]),
        ("initialize protocolVersion int", [request("initialize", {**initialize_params(), "protocolVersion": 7}, rid)]),
        (
            "initialize protocolVersion huge",
            [request("initialize", {**initialize_params(), "protocolVersion": "9" * MIB}, rid)],
        ),
        (
            "initialize unknown protocolVersion",
            [request("initialize", {**initialize_params(), "protocolVersion": "1999-01-01"}, rid)],
        ),
        ("initialize capabilities array", [request("initialize", {**initialize_params(), "capabilities": []}, rid)]),
        (
            "initialize clientInfo missing",
            [request("initialize", {"protocolVersion": McpSession.PROTOCOL, "capabilities": {}}, rid)],
        ),
        (
            "initialize clientInfo huge",
            [request("initialize", {**initialize_params(), "clientInfo": {"name": "n" * MIB, "version": "1"}}, rid)],
        ),
        (
            "initialize capabilities tasks garbage",
            [
                request(
                    "initialize",
                    {**initialize_params(), "capabilities": {"tasks": 1, "experimental": {"a": [1] * 50_000}}},
                    rid,
                )
            ],
        ),
        ("initialize id null", [request("initialize", initialize_params(), None)]),
        ("initialize notification (no id)", [notification("initialize", initialize_params())]),
        ("garbage then initialize", [b"not json\n", request("initialize", initialize_params(), rid)]),
        ("empty line then tools/list", [b"\n", request("tools/list", {}, rid)]),
        ("binary garbage", [bytes(rng.randrange(256) for _ in range(rng.choice([16, 4096]))) + b"\n"]),
        ("stdin NUL flood", [b"\x00" * 65536 + b"\n"]),
        ("huge line without newline end", [b"{" + b'"a":1,' * 200_000 + b"}\n"]),
    ]
    label, payloads = rng.choice(variants)
    return Case("proto", label, payloads=payloads, fresh=True)


def fam_repeat_init(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    variant = rng.choice(
        ["again", "other-version", "no-params", "notification-twice", "initialized-with-id", "with-capabilities"]
    )
    if variant == "again":
        return Case(
            "proto", "repeated initialize", payloads=[request("initialize", initialize_params(), rid)], expect_ids=[rid]
        )
    if variant == "other-version":
        params = {**initialize_params(), "protocolVersion": "2024-11-05"}
        return Case(
            "proto",
            "repeated initialize other version",
            payloads=[request("initialize", params, rid)],
            expect_ids=[rid],
        )
    if variant == "no-params":
        return Case(
            "proto", "repeated initialize without params", payloads=[request("initialize", None, rid)], expect_ids=[rid]
        )
    if variant == "notification-twice":
        return Case("proto", "initialized notification twice", payloads=[notification("notifications/initialized")] * 2)
    if variant == "initialized-with-id":
        return Case(
            "proto", "initialized notification with an id", payloads=[request("notifications/initialized", None, rid)]
        )
    caps = {"tasks": {}, "roots": {"listChanged": True}, "sampling": {}, "elicitation": {}}
    params = {**initialize_params(), "capabilities": caps}
    return Case(
        "proto", "repeated initialize declaring tasks", payloads=[request("initialize", params, rid)], expect_ids=[rid]
    )


def fam_notification_with_id(rng: random.Random, ctx: Context) -> Case:
    method = rng.choice(
        [
            "notifications/initialized",
            "notifications/cancelled",
            "notifications/progress",
            "notifications/roots/list_changed",
            "notifications/tasks/status",
            "notifications/unknown",
        ]
    )
    rid = rng.choice([rid_of(rng), 5, None, 1.5])
    params = rng.choice([None, {}, {"requestId": 1}, {"progressToken": "t", "progress": 1}])
    return Case("proto", f"notification {method} carrying id {short(rid, 20)}", payloads=[request(method, params, rid)])


REQUEST_IDS: list[Any] = [999_999, -1, 0, "x", "", None, 2**63, 1.5, True, [], {}, "x" * 100_000, "\u0000", 2**200]


def fam_cancel(rng: random.Random, ctx: Context) -> Case:
    variant = rng.choice(
        ["unknown-id", "reason-huge", "no-params", "params-array", "request-id-missing", "race", "cancel-then-call"]
    )
    if variant == "unknown-id":
        value = rng.choice(REQUEST_IDS)
        return Case(
            "proto",
            f"cancel unknown id {short(value, 30)}",
            payloads=[notification("notifications/cancelled", {"requestId": value})],
        )
    if variant == "reason-huge":
        params = {"requestId": 12345, "reason": "r" * rng.choice([MIB, 10 * MIB])}
        return Case("proto", "cancel with a huge reason", payloads=[notification("notifications/cancelled", params)])
    if variant == "no-params":
        return Case("proto", "cancel without params", payloads=[notification("notifications/cancelled")])
    if variant == "params-array":
        return Case("proto", "cancel params array", payloads=[notification("notifications/cancelled", [1])])
    if variant == "request-id-missing":
        return Case(
            "proto", "cancel without requestId", payloads=[notification("notifications/cancelled", {"reason": "x"})]
        )
    rid = 8_000_000 + rng.randrange(100_000)
    slow = rng.choice(
        [("code_search", {"query": "compute the total"}), ("docs_search", {"query": "handbook"}), ("index_rescan", {})]
    )
    call = request("tools/call", {"name": slow[0], "arguments": slow[1]}, rid)
    cancel = notification("notifications/cancelled", {"requestId": rid})
    if variant == "race":
        return Case("proto", f"cancel racing {slow[0]}", payloads=[call, cancel])
    return Case("proto", f"cancel before {slow[0]}", payloads=[cancel, call])


def fam_prompts(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    name = rng.choice(
        [
            "onboard-repo",
            "trace-symbol",
            "explain-file",
            "review-working-tree",
            "nope",
            "",
            "x" * 10_000,
            "../etc",
            "\u0000",
        ]
    )
    big = rng.choice(["a", "a" * 10_000, "a" * MIB, "`" * 5000, "a" * (10 * MIB)])
    arguments = rng.choice(
        [
            None,
            {},
            {"symbol": big},
            {"path": big},
            {"symbol": 1},
            {"symbol": None},
            {"symbol": ["a"]},
            {"symbol": {"a": 1}},
            {"path": "../../etc/passwd"},
            {"extra": "x", "symbol": "a"},
            [],
            "x",
            {"symbol": "a`; rm -rf /; `"},
        ]
    )
    params: dict[str, Any] = {"name": name}
    if arguments is not None:
        params["arguments"] = arguments
    variant = rng.choice(["get", "get", "get", "list-cursor"])
    if variant == "list-cursor":
        cursor = rng.choice(["", "x", "x" * 100_000, 5, None, {}])
        return Case(
            "proto",
            f"prompts/list cursor {short(cursor, 20)}",
            payloads=[request("prompts/list", {"cursor": cursor}, rid)],
            expect_ids=[rid],
        )
    return Case(
        "proto",
        f"prompts/get {short(name, 30)} args {short(arguments, 40)}",
        payloads=[request("prompts/get", params, rid)],
        expect_ids=[rid],
    )


RESOURCE_URIS: list[str] = [
    "",
    "basemind://",
    "basemind://status",
    "basemind://status/",
    "basemind://status/x",
    "basemind://STATUS",
    "basemind://status?x=1",
    "basemind://status#frag",
    "basemind://outline/",
    "basemind://outline/src/lib.rs",
    "basemind://outline/src/lib.rs/",
    "basemind://outline/../../etc/passwd",
    "basemind://outline/%2e%2e/%2e%2e/etc/passwd",
    "basemind://outline/%2E%2E%2F",
    "basemind://outline/%00",
    "basemind://outline/%ff",
    "basemind://outline/%zz",
    "basemind://outline/%",
    "basemind://outline/%e2%82",
    "basemind://outline//etc/passwd",
    "basemind://outline/C:/x",
    "basemind://outline/a\\b",
    "basemind://outline/\u0000",
    "basemind://outline/" + "%2e" * 2000,
    "basemind://outline/" + "a/" * 3000 + "b.rs",
    "basemind://memory/",
    "basemind://memory/fuzz/probe",
    "basemind://memory/%00",
    "basemind://memory/" + "k" * 100_000,
    "basemind://nope",
    "basemind:/status",
    "basemind:status",
    "BASEMIND://status",
    "file:///etc/passwd",
    "http://localhost/",
    "https://example.invalid/" + "a" * 10_000,
    "javascript:alert(1)",
    "data:text/plain;base64,AAAA",
    "\u0000",
    "é/😀",
    " basemind://status",
    "basemind://status ",
]


def fam_resources(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    variant = rng.choice(["read", "read", "read", "read-big", "read-type", "subscribe", "list-cursor", "templates"])
    if variant == "read":
        uri = rng.choice(RESOURCE_URIS)
        return Case(
            "proto",
            f"resources/read {short(uri, 50)!r}",
            payloads=[request("resources/read", {"uri": uri}, rid)],
            expect_ids=[rid],
        )
    if variant == "read-big":
        size = rng.choice([100_000, MIB, 10 * MIB])
        uri = rng.choice(["basemind://outline/", "basemind://memory/", "basemind://", ""]) + "x" * size
        return Case(
            "proto",
            f"resources/read {size} byte URI",
            payloads=[request("resources/read", {"uri": uri}, rid)],
            expect_ids=[rid],
        )
    if variant == "read-type":
        params = rng.choice(
            [
                {"uri": 1},
                {"uri": None},
                {"uri": []},
                {"uri": {}},
                {},
                {"uris": ["basemind://status"]},
                [],
                "basemind://status",
            ]
        )
        return Case(
            "proto",
            f"resources/read params {short(params, 40)}",
            payloads=[request("resources/read", params, rid)],
            expect_ids=[rid],
        )
    if variant == "subscribe":
        method = rng.choice(["resources/subscribe", "resources/unsubscribe"])
        return Case(
            "proto", f"{method} status", payloads=[request(method, {"uri": "basemind://status"}, rid)], expect_ids=[rid]
        )
    method = rng.choice(["resources/list", "resources/templates/list"])
    cursor = rng.choice(["", "x", "x" * 100_000, 5, None, {}])
    return Case(
        "proto",
        f"{method} cursor {short(cursor, 20)}",
        payloads=[request(method, {"cursor": cursor}, rid)],
        expect_ids=[rid],
    )


TASK_IDS: list[Any] = [
    "",
    "x",
    "t-1",
    "x" * 100_000,
    "\u0000",
    "../x",
    1,
    None,
    [],
    {},
    "00000000-0000-0000-0000-000000000000",
]


def fam_tasks(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    method = rng.choice(["tasks/get", "tasks/cancel", "tasks/update", "tasks/result", "tasks/list"])
    task_id = rng.choice(TASK_IDS)
    params: dict[str, Any] = {"taskId": task_id}
    if method == "tasks/update":
        params["inputResponses"] = rng.choice([{}, {"a": {"x": 1}}, [], None, "x", {"a": "y" * MIB}])
    if rng.random() < 0.15:
        params = {}
    return Case("proto", f"{method} id {short(task_id, 30)}", payloads=[request(method, params, rid)], expect_ids=[rid])


def fam_completion(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    value = rng.choice(["", "src", "comp", "a" * 10_000, "a" * MIB, "\u0000", "é", "../", "%", "*"])
    ref = rng.choice(
        [
            {"type": "ref/prompt", "name": "explain-file"},
            {"type": "ref/prompt", "name": "trace-symbol"},
            {"type": "ref/prompt", "name": "nope"},
            {"type": "ref/resource", "uri": "basemind://outline/{path}"},
            {"type": "ref/resource", "uri": "x" * 100_000},
            {"type": "ref/other", "name": "x"},
            {"type": 1},
            {"name": "explain-file"},
            "ref/prompt",
            None,
            [],
        ]
    )
    argument = rng.choice(
        [
            {"name": "path", "value": value},
            {"name": "symbol", "value": value},
            {"name": "", "value": value},
            {"name": "path"},
            {"value": value},
            {"name": 1, "value": value},
            {"name": "path", "value": [value]},
            "path",
            None,
        ]
    )
    params: dict[str, Any] = {}
    if rng.random() < 0.95:
        params["ref"] = ref
    if rng.random() < 0.95:
        params["argument"] = argument
    if rng.random() < 0.2:
        params["context"] = rng.choice([{}, {"arguments": {"a": "b"}}, {"arguments": []}, 1])
    return Case(
        "proto",
        f"completion/complete ref {short(ref, 40)} arg {short(argument, 40)}",
        payloads=[request("completion/complete", params, rid)],
        expect_ids=[rid],
    )


def fam_tools_call_envelope(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    tool, args = rng.choice(ctx.seeds)
    name = rng.choice(
        [tool, tool, "", "nope", tool.upper(), tool + " ", "x" * MIB, "\u0000", "../" + tool, 1, None, ["a"], {}]
    )
    params: dict[str, Any] = {"name": name, "arguments": args}
    variant = rng.choice(["name", "arguments", "meta-token", "meta-trace", "task", "extra"])
    if variant == "arguments":
        params = {"name": tool, "arguments": rng.choice([[], "x", 5, None, True, [args], {"0": args}])}
    elif variant == "meta-token":
        token = rng.choice(["t", "", 1, 1.5, None, [], {}, "t" * MIB, -1, 2**63, True])
        params = {"name": tool, "arguments": args, "_meta": {"progressToken": token}}
    elif variant == "meta-trace":
        trace = rng.choice(
            [
                "",
                "x",
                "00-" + "0" * 32 + "-" + "0" * 16 + "-00",
                "00-" + "g" * 32 + "-" + "1" * 16 + "-01",
                "t" * MIB,
                1,
                None,
                "\u0000",
                "00-" + "f" * 32 + "-" + "f" * 16 + "-01",
            ]
        )
        params = {"name": tool, "arguments": args, "_meta": {"traceparent": trace, "tracestate": trace}}
    elif variant == "task":
        params = {
            "name": tool,
            "arguments": args,
            "task": rng.choice([{}, {"ttl": -1}, {"ttl": 2**63}, {"ttl": "x"}, 1, None, {"ttl": 1.5}]),
        }
    elif variant == "extra":
        params = {"name": tool, "arguments": args, "extra": {"a": [1] * 10_000}}
    return Case(
        "proto",
        f"tools/call envelope {variant} {short(name, 20)}",
        payloads=[request("tools/call", params, rid)],
        expect_ids=[rid],
    )


def fam_misc(rng: random.Random, ctx: Context) -> Case:
    rid = rid_of(rng)
    variant = rng.choice(
        ["logging", "discover", "tools-list-cursor", "ping-params", "client-method", "roots-response", "list-params"]
    )
    if variant == "logging":
        level = rng.choice(["debug", "nope", 1, None, "x" * MIB])
        return Case(
            "proto",
            f"logging/setLevel {short(level, 20)}",
            payloads=[request("logging/setLevel", {"level": level}, rid)],
            expect_ids=[rid],
        )
    if variant == "discover":
        params = rng.choice([None, {}, [], "x", {"_meta": 1}, {"_meta": {"a": "b" * MIB}}, {"a": 1}])
        return Case(
            "proto",
            f"server/discover params {short(params, 40)}",
            payloads=[request("server/discover", params, rid)],
            expect_ids=[rid],
        )
    if variant == "tools-list-cursor":
        cursor = rng.choice(["", "x", "x" * 100_000, 5, None, {}, "\u0000"])
        return Case(
            "proto",
            f"tools/list cursor {short(cursor, 20)}",
            payloads=[request("tools/list", {"cursor": cursor}, rid)],
            expect_ids=[rid],
        )
    if variant == "ping-params":
        return Case("proto", "ping with params", payloads=[request("ping", {"a": [1] * 10_000}, rid)], expect_ids=[rid])
    if variant == "client-method":
        method = rng.choice(["sampling/createMessage", "elicitation/create", "roots/list"])
        return Case(
            "proto", f"client method {method} sent to the server", payloads=[request(method, {}, rid)], expect_ids=[rid]
        )
    if variant == "roots-response":
        result = rng.choice([{}, {"roots": []}, {"roots": [{"uri": "file:///etc"}]}, {"roots": "x"}, None])
        return Case(
            "proto",
            "unsolicited roots/list response",
            payloads=[line({"jsonrpc": "2.0", "id": rng.choice([1, 2, 3, "x"]), "result": result})],
        )
    method = rng.choice(["tools/list", "prompts/list", "resources/list", "resources/templates/list"])
    params = rng.choice([[], "x", 5, {"cursor": []}, {"_meta": []}])
    return Case(
        "proto", f"{method} params {short(params, 30)}", payloads=[request(method, params, rid)], expect_ids=[rid]
    )


PROTO_FAMILIES: list[tuple[Callable[[random.Random, Context], Case], int]] = [
    (fam_truncated, 8),
    (fam_multi, 6),
    (fam_envelope, 10),
    (fam_ids, 8),
    (fam_methods, 6),
    (fam_fresh, 8),
    (fam_repeat_init, 4),
    (fam_notification_with_id, 4),
    (fam_cancel, 6),
    (fam_prompts, 8),
    (fam_resources, 10),
    (fam_tasks, 5),
    (fam_completion, 7),
    (fam_tools_call_envelope, 8),
    (fam_misc, 6),
]


def make_case(
    seed: int,
    iteration: int,
    seeds: list[tuple[str, dict[str, Any]]],
    schemas: dict[str, dict[str, Any]],
    cursors: dict[str, str],
) -> Case:
    """The case of `iteration`: a pure function of `seed`, `iteration` and the corpus."""
    rng = random.Random(f"{seed}:{iteration}")
    layer = rng.choices(["tool", "raw", "proto"], [55, 12, 33])[0]
    if layer == "tool":
        return tool_case(rng, seeds, schemas, cursors)
    if layer == "raw":
        return raw_tool_case(rng, seeds, schemas)
    families, weights = zip(*PROTO_FAMILIES, strict=True)
    return rng.choices(families, weights)[0](rng, Context(seeds, cursors))


# ---------------------------------------------------------------------------------------------------
# Judges
# ---------------------------------------------------------------------------------------------------


def arg_bytes(arguments: Any) -> int:
    try:
        return len(dumps(arguments))
    except (TypeError, ValueError, RecursionError):
        return 0


def long_strings(value: Any, depth: int = 0) -> Iterator[str]:
    """Strings of at least ECHO_MIN_ARGUMENT in `value`, looking two levels in."""
    if isinstance(value, str):
        if len(value) >= ECHO_MIN_ARGUMENT:
            yield value
    elif depth < 2 and isinstance(value, dict):
        for key, item in value.items():
            yield from long_strings(key, depth + 1)
            yield from long_strings(item, depth + 1)
    elif depth < 2 and isinstance(value, list):
        for item in value:
            yield from long_strings(item, depth + 1)


def echoes_argument(arguments: Any, text: str) -> bool:
    """Whether `text` carries a slice of an oversized string argument (raw or JSON-escaped)."""
    for value in long_strings(arguments):
        for probe in (value[:ECHO_PROBE], value[-ECHO_PROBE:]):
            if probe.strip() and (probe in text or json.dumps(probe)[1:-1] in text):
                return True
    return False


def deadline_for(tool: str, arguments: Any) -> float:
    waits = tool == "agent_inbox" and isinstance(arguments, dict) and "wait_secs" in arguments
    return WAIT_ALLOWANCE_SECS if waits else DEADLINE_SECS


def judge_tool(res: ToolResult, tool: str, arguments: Any) -> list[str]:
    """Hold one tool answer to the edge_sweep invariants and the echo bounds."""
    deadline = deadline_for(tool, arguments)
    problems = [p for p in edge_judge(res) if not (p.startswith("took ") and res.secs <= deadline)]
    if res.is_error:
        if len(res.text.encode()) > MAX_ERROR_TEXT_BYTES:
            problems.append(f"error message of {len(res.text.encode())} bytes")
        body = res.body if isinstance(res.body, dict) else {}
        if body.get("error") in ERROR_KINDS and not isinstance(body.get("retryable"), bool):
            problems.append("structured error without a boolean retryable")
    if echoes_argument(arguments, res.text):
        problems.append("an oversized argument is echoed back")
    return problems


def judge_lines(lines: list[bytes]) -> tuple[list[str], list[dict[str, Any]]]:
    """Hold raw stdout lines to the wire contract. Returns the problems and the parsed messages."""
    problems: list[str] = []
    messages: list[dict[str, Any]] = []
    for raw in lines:
        text = raw.decode("utf-8", "replace")
        if len(raw) > MAX_LINE_BYTES:
            problems.append(f"reply line of {len(raw)} bytes")
        if any(marker in text for marker in PANIC_MARKERS):
            problems.append("panic text on stdout")
        try:
            message = json.loads(raw)
        except ValueError:
            problems.append(f"non-JSON line on stdout: {short(text, 80)!r}")
            continue
        if not isinstance(message, dict):
            problems.append(f"stdout line is not a JSON object: {short(text, 80)!r}")
            continue
        messages.append(message)
        if message.get("jsonrpc") != "2.0":
            problems.append(f"message without jsonrpc 2.0: {short(text, 80)!r}")
        if "method" in message:
            continue
        has_result, has_error = "result" in message, "error" in message
        if has_result == has_error:
            problems.append(f"reply with {'both' if has_result else 'neither'} result and error: {short(text, 80)!r}")
        if has_error:
            err = message["error"]
            if (
                not isinstance(err, dict)
                or not isinstance(err.get("code"), int)
                or not isinstance(err.get("message"), str)
            ):
                problems.append(f"malformed error object: {short(err, 80)!r}")
    return problems, messages


# ---------------------------------------------------------------------------------------------------
# Raw wire: a `serve` process driven byte by byte
# ---------------------------------------------------------------------------------------------------


@dataclass
class Exchange:
    replies: list[bytes]
    stale: list[bytes]
    sentinel_ok: bool
    missing: list[str]
    eof: bool
    write_failed: bool
    secs: float


@contextlib.contextmanager
def guarded(proc: subprocess.Popen[bytes] | None, secs: float) -> Iterator[threading.Event]:
    """Kill `proc` if the block outlives `secs`: a blocked pipe write to a stuck server must end."""
    fired = threading.Event()

    def fire() -> None:
        fired.set()
        if proc is not None:
            with contextlib.suppress(ProcessLookupError, OSError):
                proc.kill()

    timer = threading.Timer(secs, fire)
    timer.daemon = True
    timer.start()
    try:
        yield fired
    finally:
        timer.cancel()


class RawWire:
    """`basemind serve` with raw stdin writes and every stdout line kept."""

    def __init__(
        self,
        binary: Path,
        repo: Path,
        env: dict[str, str],
        stderr_path: Path,
        name: str,
        argv: list[str] | None = None,
    ) -> None:
        self.name = name
        self.stderr_path = stderr_path
        self._stderr = stderr_path.open("ab")
        self.proc = subprocess.Popen(  # noqa: S603 - the binary under test
            argv or [str(binary), "serve"],
            cwd=repo,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
        )
        self.lines: queue.Queue[bytes | None] = queue.Queue()
        self._count = 0
        self._write_lock = threading.Lock()
        threading.Thread(target=self._read, name=f"raw-{name}", daemon=True).start()

    def _read(self) -> None:
        assert self.proc.stdout is not None
        for raw in self.proc.stdout:
            self.lines.put(raw)
            if b'"method"' in raw[:512]:
                # Answered off this thread: a write that blocks on a full pipe must not stop the reads.
                threading.Thread(target=self._answer_server_request, args=(raw,), daemon=True).start()
        self.lines.put(None)

    def _answer_server_request(self, raw: bytes) -> None:
        """Reply to a request the server makes of its client (`ping`, `roots/list`), as McpSession does."""
        try:
            message = json.loads(raw)
        except ValueError:
            return
        if not isinstance(message, dict) or "id" not in message or "method" not in message:
            return
        if message["method"] == "ping":
            reply: dict[str, Any] = {"jsonrpc": "2.0", "id": message["id"], "result": {}}
        elif message["method"] == "roots/list":
            reply = {"jsonrpc": "2.0", "id": message["id"], "result": {"roots": []}}
        else:
            reply = {"jsonrpc": "2.0", "id": message["id"], "error": {"code": -32601, "message": "not supported"}}
        self.write(line(reply))

    def alive(self) -> bool:
        return self.proc.poll() is None

    def write(self, data: bytes) -> bool:
        with self._write_lock:
            if self.proc.stdin is None or self.proc.stdin.closed:
                return False
            try:
                self.proc.stdin.write(data)
                self.proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError):
                return False
            return True

    def drain(self) -> list[bytes]:
        out: list[bytes] = []
        while True:
            try:
                raw = self.lines.get_nowait()
            except queue.Empty:
                return out
            if raw is None:
                self.lines.put(None)
                return out
            out.append(raw)

    def handshake(self, timeout: float = 300.0) -> None:
        self.write(request("initialize", initialize_params(), "fz-init"))
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                raw = self.lines.get(timeout=1.0)
            except queue.Empty:
                continue
            if raw is None:
                raise McpError(f"{self.name}: server closed stdout during initialize")
            try:
                if json.loads(raw).get("id") == "fz-init":
                    self.write(notification("notifications/initialized"))
                    return
            except (ValueError, AttributeError):
                continue
        raise McpError(f"{self.name}: initialize timed out")

    def exchange(
        self,
        payloads: list[bytes],
        expect_ids: list[Any],
        gap: float = 0.0,
        deadline: float = DEADLINE_SECS,
        sentinel: bool = True,
    ) -> Exchange:
        """Send `payloads`, then a `ping`; read until the ping and every expected id is answered."""
        stale = self.drain()
        started = time.monotonic()
        ok = True
        for index, payload in enumerate(payloads):
            if index and gap:
                time.sleep(gap)
            ok = self.write(payload)
            if not ok:
                break
        self._count += 1
        sid = f"{SENTINEL}-{self._count}"
        if ok and sentinel:
            ok = self.write(request("ping", None, sid))
        pending = {canon(i) for i in expect_ids}
        replies: list[bytes] = []
        got = not sentinel
        eof = False
        end = started + deadline
        while ok and not (got and not pending) and time.monotonic() < end:
            try:
                raw = self.lines.get(timeout=min(0.2, max(end - time.monotonic(), 0.01)))
            except queue.Empty:
                continue
            if raw is None:
                eof = True
                break
            try:
                message = json.loads(raw)
            except ValueError:
                replies.append(raw)
                continue
            if isinstance(message, dict) and message.get("id") == sid and "method" not in message:
                got = True
                continue
            replies.append(raw)
            if isinstance(message, dict) and "method" not in message and "id" in message:
                pending.discard(canon(message["id"]))
        return Exchange(
            replies, stale, got, sorted(pending), eof or not self.alive(), not ok, time.monotonic() - started
        )

    def settle(self, quiet: float = 1.0, cap: float = 8.0) -> tuple[list[bytes], bool]:
        """Everything the server says until it falls quiet or exits. Returns the lines and whether it exited."""
        out: list[bytes] = []
        end = time.monotonic() + cap
        quiet_until = time.monotonic() + quiet
        while time.monotonic() < min(end, quiet_until):
            try:
                raw = self.lines.get(timeout=0.1)
            except queue.Empty:
                continue
            if raw is None:
                return out, True
            out.append(raw)
            quiet_until = time.monotonic() + quiet
        return out, not self.alive()

    def close(self) -> int | None:
        with contextlib.suppress(OSError, ValueError):
            if self.proc.stdin and not self.proc.stdin.closed:
                self.proc.stdin.close()
        try:
            code = self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            code = None
            with contextlib.suppress(subprocess.TimeoutExpired):
                self.proc.wait(timeout=10)
        self._stderr.close()
        return code


def crashed(returncode: int | None) -> bool:
    """Whether an exit status is a crash: a Rust panic exit or death by signal."""
    return returncode is not None and (returncode == RUST_PANIC_EXIT or returncode < 0)


def new_panics(path: Path, offset: int) -> tuple[list[str], int]:
    """Panic lines a process wrote to its stderr file since `offset`, and the new offset."""
    try:
        size = path.stat().st_size
        if size <= offset:
            return [], offset
        with path.open("rb") as fh:
            fh.seek(offset)
            chunk = fh.read(256 * KIB).decode("utf-8", "replace")
    except OSError:
        return [], offset
    found = [ln.strip()[:300] for ln in chunk.splitlines() if any(m in ln for m in STDERR_PANIC_MARKERS)]
    return found, size


# ---------------------------------------------------------------------------------------------------
# The run
# ---------------------------------------------------------------------------------------------------


class Fuzzer:
    def __init__(self, args: argparse.Namespace, iso: Isolation, binary: Path, repo: Path, out: Path) -> None:
        self.args = args
        self.iso = iso
        self.binary = binary
        self.repo = repo
        self.out = out
        self.env = iso.env()
        self.findings = (out / "findings.ndjson").open("w", encoding="utf-8")
        (out / "repro").mkdir(exist_ok=True)
        self.count = 0
        self.stats: dict[str, int] = {}
        self.sessions: list[McpSession] = []
        self.wires: list[RawWire] = []
        self.sess = self.start_session()
        self.proto = self.start_wire("proto")
        self.sess_offset = self.stderr_size(self.sess_err)
        self.proto_offset = self.stderr_size(self.proto.stderr_path)

    # -- processes ----------------------------------------------------------------------------------

    def start_session(self) -> McpSession:
        self.count += 1
        self.sess_err = self.out / f"serve-stderr-{self.count}.log"
        sess = McpSession(self.binary, self.repo, self.env, self.sess_err, f"fuzz{self.count}")
        self.sessions.append(sess)
        sess.initialize(timeout=300)
        return sess

    def start_wire(self, name: str) -> RawWire:
        self.count += 1
        wire = RawWire(self.binary, self.repo, self.env, self.out / f"{name}-stderr-{self.count}.log", name)
        self.wires.append(wire)
        return wire

    @staticmethod
    def stderr_size(path: Path) -> int:
        try:
            return path.stat().st_size
        except OSError:
            return 0

    def shutdown(self) -> None:
        for sess in self.sessions:
            sess.kill()
        for wire in self.wires:
            wire.close()
        self.findings.close()

    # -- findings -----------------------------------------------------------------------------------

    def record(self, iteration: int, case: Case, invariants: list[str], detail: dict[str, Any] | None = None) -> None:
        for invariant in invariants:
            body = b"".join(case.payloads) if case.payloads else dumps(case.arguments).encode()
            record: dict[str, Any] = {
                "seed": self.args.seed,
                "iteration": iteration,
                "kind": case.kind,
                "call": {"tool": case.tool, "head": short(body.decode("utf-8", "replace"), 300), "bytes": len(body)},
                "mutation": case.label,
                "invariant": invariant,
                "sha1": hashlib.sha1(body, usedforsecurity=False).hexdigest(),
                **(detail or {}),
            }
            if len(body) <= 2 * MIB:
                repro = self.out / "repro" / f"{self.args.seed}-{iteration}.bin"
                repro.write_bytes(body)
                record["repro"] = str(repro)
            self.findings.write(json.dumps(record) + "\n")
            self.findings.flush()
            self.stats["findings"] = self.stats.get("findings", 0) + 1
            log(f"FINDING #{iteration} {case.kind} {short(case.label, 90)}: {invariant}")

    # -- one case -----------------------------------------------------------------------------------

    def run_case(self, iteration: int, case: Case) -> None:
        if case.kind == "tool":
            problems = self.run_tool(case)
        elif case.fresh:
            problems = self.run_fresh(case)
        else:
            problems = self.run_wire(case)
        problems += self.stderr_panics()
        self.stats[case.kind] = self.stats.get(case.kind, 0) + 1
        if problems:
            self.record(iteration, case, problems)

    def stderr_panics(self) -> list[str]:
        found, self.sess_offset = new_panics(self.sess_err, self.sess_offset)
        more, self.proto_offset = new_panics(self.proto.stderr_path, self.proto_offset)
        return [f"panic on stderr: {ln}" for ln in found + more]

    def run_tool(self, case: Case) -> list[str]:
        deadline = deadline_for(case.tool, case.arguments)
        try:
            with guarded(self.sess.proc, deadline * 3 + 60) as fired:
                res = self.sess.call(case.tool, case.arguments, timeout=deadline * 3)
        except McpError as exc:
            text = str(exc)
            if "timed out" in text or "stdin closed" in text or "write failed" in text or "server closed" in text:
                return [f"hang or dead server: {short(text, 120)}"]
            if self.sess.proc.poll() is None and isinstance(case.arguments, dict):
                return [f"JSON-RPC error instead of a tool result: {short(text, 200)}"]
            return [f"server exited: {short(text, 120)}"]
        finally:
            if self.sess.proc.poll() is not None:
                self.restart_session()
        if fired.is_set():
            return ["call outlived its watchdog"]
        return judge_tool(res, case.tool, case.arguments)

    def restart_session(self) -> None:
        log("server session exited; restarting")
        self.stats["restarts"] = self.stats.get("restarts", 0) + 1
        self.sess = self.start_session()
        self.sess_offset = self.stderr_size(self.sess_err)

    def restart_proto(self) -> None:
        self.stats["restarts"] = self.stats.get("restarts", 0) + 1
        self.proto.close()
        self.proto = self.start_wire("proto")
        self.proto.handshake()
        self.proto_offset = self.stderr_size(self.proto.stderr_path)

    def run_wire(self, case: Case) -> list[str]:
        deadline = DEADLINE_SECS
        with guarded(self.proto.proc, deadline * 3 + 60) as fired:
            ex = self.proto.exchange(case.payloads, case.expect_ids, case.gap, deadline)
        problems, messages = judge_lines(ex.replies + ex.stale)
        for message in messages:
            if case.tool and isinstance(message.get("result"), dict) and "content" in message["result"]:
                problems += judge_tool(ToolResult.from_wire(message["result"], ex.secs), case.tool, None)
        if fired.is_set():
            problems.append("exchange outlived its watchdog")
        if ex.eof or ex.write_failed or not self.proto.alive():
            code = self.proto.proc.poll()
            problems.append(f"server exited (status {code})")
            self.restart_proto()
        elif not ex.sentinel_ok:
            problems.append(f"no answer to a ping within {deadline:.0f}s after this input (hang)")
            self.restart_proto()
        elif ex.missing:
            problems.append(f"no reply within {deadline:.0f}s to request id {', '.join(ex.missing)[:80]}")
        return problems

    def run_fresh(self, case: Case) -> list[str]:
        wire = self.start_wire("fresh")
        try:
            with guarded(wire.proc, 90):
                ex = wire.exchange(case.payloads, [], case.gap, deadline=5.0, sentinel=False)
                tail, exited = wire.settle()
            problems, _ = judge_lines(ex.replies + ex.stale + tail)
            found, _ = new_panics(wire.stderr_path, 0)
            problems += [f"panic on stderr: {ln}" for ln in found]
            code = wire.proc.poll() if exited else None
            if crashed(code):
                problems.append(f"server crashed (status {code})")
        finally:
            wire.close()
        return problems

    # -- liveness -----------------------------------------------------------------------------------

    def canary(self, iteration: int) -> None:
        """After a batch, the server must still answer: one call on each channel."""
        probe = Case("tool", "canary after batch", tool="index_status", arguments={})
        if self.sess.proc.poll() is not None:
            self.record(iteration, probe, ["server exited during the batch"])
            self.restart_session()
        else:
            try:
                res = self.sess.call("index_status", {}, timeout=DEADLINE_SECS)
                problems = judge_tool(res, "index_status", {})
                if res.is_error:
                    problems.append("canary index_status answered an error")
            except McpError as exc:
                problems = [f"canary failed: {short(str(exc), 120)}"]
                self.sess.kill()
                self.restart_session()
            if problems:
                self.record(iteration, probe, problems)
        wire_probe = Case("proto", "canary ping after batch")
        ex = self.proto.exchange([], [], deadline=DEADLINE_SECS)
        if not ex.sentinel_ok or ex.eof:
            self.record(iteration, wire_probe, ["protocol channel does not answer a ping after the batch"])
            self.restart_proto()


def harvest_cursors(sess: McpSession, schemas: dict[str, dict[str, Any]]) -> dict[str, str]:
    """A real `next_cursor` from every paged tool that gives one for a one-row page."""
    cursors: dict[str, str] = {}
    for tool in sorted(schemas):
        props = schemas[tool].get("properties", {})
        if "cursor" not in props or "limit" not in props:
            continue
        args = {**seed_arguments(schemas[tool]), **BASE.get(tool, {}), "limit": 1}
        try:
            res = sess.call(tool, args, timeout=120)
        except McpError:
            continue
        cursor = extract_cursor(res)
        if cursor:
            cursors[tool] = cursor
    return cursors


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--iterations", type=int, default=2000)
    ap.add_argument("--time-budget", type=float, default=600.0, help="seconds; the run stops when it is spent")
    ap.add_argument("--batch", type=int, default=50, help="cases between liveness canaries")
    ap.add_argument("--only", type=int, help="replay this one iteration of --seed")
    args = ap.parse_args()
    out = args.out or default_out_root() / time.strftime("mcp-fuzz-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("mcpfuzz")
    holder: list[Fuzzer] = []

    def cleanup() -> None:
        for fuzzer in holder:
            fuzzer.shutdown()
        terminate_owned(iso.root)
        iso.cleanup()

    install_cleanup(cleanup)
    binary = iso.stage_binary(args.binary.resolve())
    repo = build_fixture(iso.root / "repo")
    scan = run_cli(binary, ["scan"], repo, iso.env(), timeout=1800)
    if scan.returncode != 0:
        log(f"scan failed: {scan.stderr[-400:]}")
        return 1
    fuzzer = Fuzzer(args, iso, binary, repo, out)
    holder.append(fuzzer)
    fuzzer.proto.handshake()
    schemas = {t["name"]: t.get("inputSchema", {}) for t in fuzzer.sess.request("tools/list", {}).get("tools", [])}
    seeds = seed_calls(schemas)
    cursors = harvest_cursors(fuzzer.sess, schemas)
    log(f"{len(schemas)} tools, {len(seeds)} seed calls, {len(cursors)} cursors; seed {args.seed}")
    start = time.monotonic()
    iterations = [args.only] if args.only is not None else range(args.iterations)
    done = 0
    for iteration in iterations:
        if time.monotonic() - start > args.time_budget:
            log("time budget spent")
            break
        fuzzer.run_case(iteration, make_case(args.seed, iteration, seeds, schemas, cursors))
        done += 1
        if done % args.batch == 0:
            fuzzer.canary(iteration)
    fuzzer.canary(done)
    summary = {"seed": args.seed, "cases": done, "secs": round(time.monotonic() - start, 1), **fuzzer.stats}
    (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    log(f"{done} cases, {fuzzer.stats.get('findings', 0)} findings; records in {out}")
    return 1 if fuzzer.stats.get("findings") else 0


if __name__ == "__main__":
    raise SystemExit(main())
