#!/usr/bin/env python3
"""Black-box fuzzer for the comms daemon's socket protocol and the `basemind agent` commands.

Starts a daemon through `Isolation` (own data home, own comms dir), then talks to its Unix socket
the way a client does: a `u32` big-endian length and a msgpack body. It sends valid frames and then
damages them (truncated, oversized length prefix, garbage, mutated bytes, a trickle one byte at a
time, half-closed, many connections at once, a client that never reads, bodies at and past the
post limit) and asserts after every scenario that the daemon is still the same process, answers a
canary on a fresh connection within the deadline, and has not grown its resident set past the
budget. The last scenario races 16 `basemind agent post|inbox|threads` processes, with and without
`--as` identities, and checks that no command panics, every exit code is one the CLI documents, and
the threads and messages that were acknowledged are the ones the store lists afterwards.

Standard library only (a small msgpack codec is included). Unix sockets only.

Usage:
    daemon_wire_fuzz.py --binary target/release/basemind [--out DIR] [--seed N] [--quick]
"""

from __future__ import annotations

import argparse
import concurrent.futures
import glob
import json
import os
import random
import socket
import struct
import subprocess
import sys
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    MIB,
    Isolation,
    default_out_root,
    install_cleanup,
    log,
    owned_processes,
    role_of,
    run_cli,
    sample_pid,
    terminate_owned,
)
from fixtures import build_fixture  # noqa: E402

PROTO_VER = 7
MAX_FRAME = 16 * MIB
MAX_CONNECTIONS = 256  # src/comms/accept_gate.rs
FIRST_BYTE_TIMEOUT = 30.0  # src/comms/accept_gate.rs
LINK_WRITE_TIMEOUT = 30.0  # src/comms/transport.rs
POST_LIMIT = 16 * 1024  # MAX_POST_BODY_BYTES
CANARY_DEADLINE = 10.0
DOCUMENTED_EXIT_CODES = {0, 1, 2, 3, 4}
PANIC_MARKERS = ("panicked at", "stack backtrace", "RUST_BACKTRACE")


# ---------------------------------------------------------------------------------------------------
# msgpack (the subset the protocol uses)
# ---------------------------------------------------------------------------------------------------


def _pack_int(value: int, out: bytearray) -> None:
    if 0 <= value < 0x80:
        out.append(value)
    elif -32 <= value < 0:
        out.append(value & 0xFF)
    elif 0 <= value <= 0xFF:
        out += b"\xcc" + bytes([value])
    elif 0 <= value <= 0xFFFF:
        out += b"\xcd" + struct.pack(">H", value)
    elif 0 <= value <= 0xFFFFFFFF:
        out += b"\xce" + struct.pack(">I", value)
    elif 0 <= value < 1 << 64:
        out += b"\xcf" + struct.pack(">Q", value)
    else:
        out += b"\xd3" + struct.pack(">q", value)


def _pack_sized(size: int, fixed: int, fixed_max: int, forms: tuple[tuple[int, int], ...], out: bytearray) -> None:
    """Write a length header: the fixed form while `size <= fixed_max`, else the first `(marker, width)` that fits."""
    if size <= fixed_max:
        out.append(fixed | size)
        return
    for marker, width in forms:
        if size < 1 << (8 * width):
            out += bytes([marker]) + size.to_bytes(width, "big")
            return
    raise ValueError("too large for msgpack")


def mp_pack(value: Any) -> bytes:
    """Encode `value` as msgpack: dict, list, str, bytes, int, bool and None."""
    out = bytearray()
    _pack(value, out)
    return bytes(out)


def _pack(value: Any, out: bytearray) -> None:
    if value is None:
        out.append(0xC0)
    elif isinstance(value, bool):
        out.append(0xC3 if value else 0xC2)
    elif isinstance(value, int):
        _pack_int(value, out)
    elif isinstance(value, str):
        raw = value.encode("utf-8", "surrogatepass")
        if len(raw) < 32:
            out.append(0xA0 | len(raw))
        else:
            _pack_sized(len(raw), 0, -1, ((0xD9, 1), (0xDA, 2), (0xDB, 4)), out)
        out += raw
    elif isinstance(value, bytes):
        _pack_sized(len(value), 0, -1, ((0xC4, 1), (0xC5, 2), (0xC6, 4)), out)
        out += value
    elif isinstance(value, (list, tuple)):
        _pack_sized(len(value), 0x90, 15, ((0xDC, 2), (0xDD, 4)), out)
        for item in value:
            _pack(item, out)
    elif isinstance(value, dict):
        _pack_sized(len(value), 0x80, 15, ((0xDE, 2), (0xDF, 4)), out)
        for key, item in value.items():
            _pack(key, out)
            _pack(item, out)
    else:
        raise TypeError(f"cannot pack {type(value)}")


def mp_unpack(data: bytes) -> Any:
    """Decode the first msgpack value of `data`; raises ValueError when it is truncated."""
    try:
        return _unpack(memoryview(data), 0)[0]
    except (IndexError, struct.error, TypeError) as exc:
        raise ValueError(f"truncated msgpack: {exc}") from exc


def _take(buf: memoryview, i: int, n: int) -> tuple[bytes, int]:
    if i + n > len(buf):
        raise IndexError("short")
    return bytes(buf[i : i + n]), i + n


def _unpack_seq(buf: memoryview, i: int, n: int, pairs: bool) -> tuple[Any, int]:
    if pairs:
        mapping: dict[Any, Any] = {}
        for _ in range(n):
            key, i = _unpack(buf, i)
            mapping[key if not isinstance(key, list) else tuple(key)], i = _unpack(buf, i)
        return mapping, i
    items = []
    for _ in range(n):
        item, i = _unpack(buf, i)
        items.append(item)
    return items, i


_FIXED_WIDTH = {0xCC: ">B", 0xCD: ">H", 0xCE: ">I", 0xCF: ">Q", 0xD0: ">b", 0xD1: ">h", 0xD2: ">i", 0xD3: ">q"}
_FLOATS = {0xCA: ">f", 0xCB: ">d"}
_LEN_PREFIXED = {  # marker -> (width, kind)
    0xC4: (1, "bin"), 0xC5: (2, "bin"), 0xC6: (4, "bin"),
    0xD9: (1, "str"), 0xDA: (2, "str"), 0xDB: (4, "str"),
    0xDC: (2, "arr"), 0xDD: (4, "arr"), 0xDE: (2, "map"), 0xDF: (4, "map"),
}  # fmt: skip


def _unpack(buf: memoryview, i: int) -> tuple[Any, int]:
    marker = buf[i]
    i += 1
    if marker < 0x80:
        return marker, i
    if marker >= 0xE0:
        return marker - 0x100, i
    if 0xA0 <= marker < 0xC0:
        raw, i = _take(buf, i, marker & 0x1F)
        return raw.decode("utf-8", "replace"), i
    if 0x90 <= marker < 0xA0:
        return _unpack_seq(buf, i, marker & 0x0F, pairs=False)
    if 0x80 <= marker < 0x90:
        return _unpack_seq(buf, i, marker & 0x0F, pairs=True)
    if marker in (0xC0, 0xC2, 0xC3):
        return {0xC0: None, 0xC2: False, 0xC3: True}[marker], i
    if marker in _FIXED_WIDTH or marker in _FLOATS:
        fmt = _FIXED_WIDTH.get(marker) or _FLOATS[marker]
        raw, i = _take(buf, i, struct.calcsize(fmt))
        return struct.unpack(fmt, raw)[0], i
    if marker in _LEN_PREFIXED:
        width, kind = _LEN_PREFIXED[marker]
        raw, i = _take(buf, i, width)
        size = int.from_bytes(raw, "big")
        if kind == "bin":
            return _take(buf, i, size)
        if kind == "str":
            body, i = _take(buf, i, size)
            return body.decode("utf-8", "replace"), i
        return _unpack_seq(buf, i, size, pairs=kind == "map")
    raise ValueError(f"unsupported msgpack marker {marker:#x}")


# ---------------------------------------------------------------------------------------------------
# the protocol
# ---------------------------------------------------------------------------------------------------


def frame(body: bytes) -> bytes:
    return struct.pack(">I", len(body)) + body


def hello(principal: str, root: Path, proto_ver: int = PROTO_VER) -> dict[str, Any]:
    params = {"proto_ver": proto_ver, "principal": principal, "root": str(root), "host": "fuzz"}
    return {"method": "hello", "params": params}


def new_thread_post(subject: str, body: str, to: list[str] | None = None) -> dict[str, Any]:
    target = {"new_thread": {"subject": subject, "to": to or [], "paths": []}}
    return {"method": "agent_post", "params": {"sub": None, "body": {"target": target, "body": body}}}


def inbox(peek: bool = True, limit: int | None = None, wait_secs: int = 0) -> dict[str, Any]:
    body = {"select": "all", "unread": True, "mark": "peek" if peek else "read", "limit": limit, "cursor": None}
    return {"method": "agent_inbox", "params": {"sub": None, "body": body, "wait_secs": wait_secs}}


def threads(limit: int | None = None) -> dict[str, Any]:
    query = {"list": {"query": None, "path": None, "archived": False, "limit": limit, "cursor": None}}
    return {"method": "agent_threads", "params": {"sub": None, "query": query}}


def result_of(out: Any) -> tuple[str | None, Any]:
    """`(result, data)` of a decoded `CommsOut`, bare or correlated."""
    if not isinstance(out, dict):
        return None, out
    response = out.get("response") or (out.get("reply") or {}).get("response") or {}
    return response.get("result"), response.get("data")


class Link:
    """One connection to the daemon's socket."""

    def __init__(self, path: str, timeout: float = CANARY_DEADLINE) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(timeout)
        self.sock.connect(path)

    def send(self, request: dict[str, Any]) -> None:
        self.sock.sendall(frame(mp_pack(request)))

    def read_exact(self, count: int, timeout: float | None = None) -> bytes | None:
        """`count` bytes, or None on end of stream (or on a reset, which ends it as well)."""
        if timeout is not None:
            self.sock.settimeout(timeout)
        buf = bytearray()
        while len(buf) < count:
            try:
                chunk = self.sock.recv(min(count - len(buf), 1 << 20))
            except (ConnectionResetError, BrokenPipeError):
                return None
            if not chunk:
                return None
            buf += chunk
        return bytes(buf)

    def read_frame(self, timeout: float | None = None) -> bytes | None:
        prefix = self.read_exact(4, timeout)
        if prefix is None:
            return None
        (size,) = struct.unpack(">I", prefix)
        if size > MAX_FRAME:
            raise ValueError(f"the daemon sent a frame of {size} bytes")
        return self.read_exact(size, timeout)

    def call(self, request: dict[str, Any], timeout: float | None = None) -> tuple[str | None, Any]:
        self.send(request)
        body = self.read_frame(timeout)
        if body is None:
            return None, None
        return result_of(mp_unpack(body))

    def drain(self, seconds: float) -> int:
        """Read until the daemon closes the link or `seconds` pass; the bytes received."""
        deadline = time.monotonic() + seconds
        total = 0
        while time.monotonic() < deadline:
            self.sock.settimeout(max(deadline - time.monotonic(), 0.01))
            try:
                chunk = self.sock.recv(1 << 16)
            except TimeoutError:
                break
            except OSError:
                break
            if not chunk:
                break
            total += len(chunk)
        return total

    def ended(self, seconds: float) -> bool:
        """Whether the daemon closes the link within `seconds`; anything it sends meanwhile is discarded."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.sock.settimeout(max(deadline - time.monotonic(), 0.01))
            try:
                if not self.sock.recv(1 << 16):
                    return True
            except TimeoutError:
                return False
            except OSError:
                return True
        return False

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


# ---------------------------------------------------------------------------------------------------
# harness
# ---------------------------------------------------------------------------------------------------


@dataclass
class Fuzz:
    binary: Path
    iso: Isolation
    repo: Path
    out: Path
    rng: random.Random
    seed: int
    quick: bool
    rss_budget: int
    socket_path: str = ""
    daemon_pid: int = 0
    findings: list[dict[str, Any]] = field(default_factory=list)
    observations: list[dict[str, Any]] = field(default_factory=list)
    lock: threading.Lock = field(default_factory=threading.Lock)

    def finding(self, scenario: str, why: str, detail: str = "") -> None:
        with self.lock:
            self.findings.append({"scenario": scenario, "why": why, "detail": detail[:400]})
        log(f"FINDING {scenario}: {why}: {detail[:160]}")

    def observe(self, scenario: str, what: str) -> None:
        """A measurement worth reading that does not fail the run."""
        with self.lock:
            self.observations.append({"scenario": scenario, "what": what})
        log(f"  observed {scenario}: {what}")

    def start_daemon(self) -> None:
        env = self.iso.env()
        started = run_cli(self.binary, ["comms", "start"], self.repo, env, timeout=120)
        if started.returncode != 0:
            raise SystemExit(f"comms start failed: {started.stderr[:400]}")
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            sockets = glob.glob(str(self.iso.comms_dir / "**" / "comms.sock"), recursive=True)
            pids = [pid for pid, argv in owned_processes(self.iso.root).items() if role_of(argv) == "daemon"]
            if sockets and pids:
                self.socket_path, self.daemon_pid = sockets[0], pids[0]
                return
            time.sleep(0.2)
        raise SystemExit("the daemon did not come up")

    def rss(self) -> int:
        sample = sample_pid(self.daemon_pid)
        return sample.rss if sample else 0

    def link(self, timeout: float = CANARY_DEADLINE) -> Link:
        return Link(self.socket_path, timeout)

    def session(self, principal: str = "fuzz-a") -> Link:
        link = self.link()
        result, _ = link.call(hello(principal, self.repo))
        if result != "welcome":
            raise AssertionError(f"hello answered {result!r}")
        return link

    def canary(self, scenario: str) -> bool:
        """A fresh connection must be served: ping, status of the same process, one agent read."""
        started = time.monotonic()
        try:
            link = self.session("fuzz-canary")
            pong, _ = link.call({"method": "ping"})
            kind, data = link.call({"method": "status"})
            read, _ = link.call(inbox())
            link.close()
        except (OSError, ValueError, AssertionError) as exc:
            self.finding(scenario, "canary failed", repr(exc))
            return False
        took = time.monotonic() - started
        pid = (data or {}).get("pid") if isinstance(data, dict) else None
        if pong != "pong" or kind != "status" or read not in ("agent_read", "agent_refused"):
            self.finding(scenario, "canary answered wrongly", f"{pong} {kind} {read}")
            return False
        if pid != self.daemon_pid:
            self.finding(scenario, "the daemon is a different process", f"{pid} != {self.daemon_pid}")
            return False
        if took > CANARY_DEADLINE / 2:
            self.finding(scenario, "canary was slow", f"{took:.1f}s")
        return True

    def run(self, name: str, scenario: Callable[[], None]) -> None:
        before = self.rss()
        started = time.monotonic()
        log(f"scenario {name}")
        try:
            scenario()
        except (OSError, ValueError, AssertionError) as exc:
            self.finding(name, "scenario raised", repr(exc))
        alive = self.canary(name)
        time.sleep(1.0)
        grown = self.rss() - before
        log(f"  {name}: {time.monotonic() - started:.1f}s, rss {before / MIB:.0f} -> {(before + grown) / MIB:.0f} MiB")
        if alive and grown > self.rss_budget:
            self.finding(
                name, "resident set grew", f"{grown / MIB:.0f} MiB past the {self.rss_budget / MIB:.0f} MiB budget"
            )


# ---------------------------------------------------------------------------------------------------
# wire scenarios
# ---------------------------------------------------------------------------------------------------


def valid_frames(fz: Fuzz) -> list[bytes]:
    """Whole frames of a plausible session, to be damaged."""
    requests = [
        hello("fuzz-a", fz.repo),
        {"method": "ping"},
        {"method": "call", "params": {"id": 7, "traceparent": None, "request": {"method": "ping"}}},
        new_thread_post("fuzz subject", "fuzz body"),
        inbox(),
        threads(),
        {"method": "agent_status"},
        {"method": "status"},
    ]
    return [frame(mp_pack(request)) for request in requests]


def scenario_valid(fz: Fuzz) -> None:
    link = fz.session()
    for request, expected in [
        ({"method": "ping"}, "pong"),
        ({"method": "call", "params": {"id": 3, "traceparent": None, "request": {"method": "ping"}}}, "pong"),
        (new_thread_post("valid subject", "valid body"), "agent_posted"),
        (inbox(), "agent_read"),
        (threads(), "agent_threads"),
        ({"method": "agent_status"}, "agent_status"),
    ]:
        result, _ = link.call(request)
        if result != expected:
            fz.finding("valid", "wrong answer", f"{request['method']}: {result!r}, wanted {expected}")
    again, _ = link.call(hello("fuzz-a", fz.repo))
    if again != "error":
        fz.finding("valid", "a second hello was not refused", repr(again))
    link.close()
    raw = fz.link()
    result, data = raw.call(new_thread_post("no hello", "x"))
    if result not in ("agent_refused", "error"):
        fz.finding("valid", "an agent request before hello was served", f"{result} {data}")
    raw.close()


def scenario_truncated(fz: Fuzz) -> None:
    for blob in valid_frames(fz):
        for cut in sorted({0, 1, 2, 3, 4, 5, len(blob) // 2, len(blob) - 1}):
            link = fz.link(3)
            link.sock.sendall(blob[:cut])
            link.close()


def scenario_oversize_prefix(fz: Fuzz) -> None:
    before = fz.rss()
    for size in (MAX_FRAME + 1, 0x7FFFFFFF, 0xFFFFFFFF, 0x42454C41):
        link = fz.link(5)
        link.sock.sendall(struct.pack(">I", size) + b"x" * 64)
        if link.read_frame(5) is not None:
            fz.finding("oversize_prefix", "a frame past the cap was answered", hex(size))
        link.close()
    holders = []
    for _ in range(64):  # a prefix at the cap, then silence: the body must not be allocated up front
        link = fz.link(5)
        link.sock.sendall(struct.pack(">I", MAX_FRAME))
        holders.append(link)
    time.sleep(1.0)
    held = fz.rss() - before
    if held > 256 * MIB:
        fz.finding("oversize_prefix", "64 announced 16 MiB frames cost memory", f"{held / MIB:.0f} MiB")
    for link in holders:
        link.close()


def random_body(rng: random.Random) -> bytes:
    kind = rng.randrange(5)
    if kind == 0:
        return rng.randbytes(rng.randrange(0, 512))
    if kind == 1:
        return mp_pack({"method": rng.choice(["nope", "", "call", "hello", "stop_all"]), "params": rng.randbytes(8)})
    if kind == 2:
        return mp_pack([rng.randrange(1 << 32) for _ in range(rng.randrange(0, 40))])
    if kind == 3:
        return mp_pack({"method": "call", "params": {"id": rng.randrange(1 << 63), "request": {"method": "call"}}})
    return b"\xdf\xff\xff\xff\xff" + rng.randbytes(16)  # a map that claims 4 billion pairs


def scenario_garbage(fz: Fuzz) -> None:
    for _ in range(40 if fz.quick else 200):
        link = fz.link(3)
        body = random_body(fz.rng)
        link.sock.sendall(frame(body))
        link.drain(0.3)
        link.close()
    for _ in range(20):
        link = fz.link(3)
        link.sock.sendall(b"\x00" + fz.rng.randbytes(fz.rng.randrange(1, 64)))
        link.drain(0.2)
        link.close()


def scenario_mutate(fz: Fuzz) -> None:
    blobs = valid_frames(fz)
    rounds = 100 if fz.quick else 600
    for n in range(rounds):
        blob = bytearray(fz.rng.choice(blobs))
        for _ in range(fz.rng.randrange(1, 4)):
            op = fz.rng.randrange(3)
            at = fz.rng.randrange(len(blob))
            if op == 0:
                blob[at] = fz.rng.randrange(256)
            elif op == 1:
                blob[at:at] = fz.rng.randbytes(fz.rng.randrange(1, 8))
            elif len(blob) > 4:
                del blob[at]
        link = fz.session() if fz.rng.random() < 0.5 else fz.link(3)
        link.sock.sendall(bytes(blob))
        link.drain(0.15)
        link.close()
        if n % 100 == 99:
            fz.canary("mutate")


def scenario_interleaved(fz: Fuzz) -> None:
    """Frames of several requests in one write, split at every awkward point, then a bad one."""
    link = fz.session()
    blob = b"".join([frame(mp_pack({"method": "ping"})), frame(mp_pack(inbox())), frame(mp_pack(threads()))])
    for start in range(0, len(blob), 7):
        link.sock.sendall(blob[start : start + 7])
    answers = [link.read_frame(5) for _ in range(3)]
    if any(answer is None for answer in answers):
        fz.finding("interleaved", "a pipelined request went unanswered", repr([a is not None for a in answers]))
    link.sock.sendall(frame(b"\xc1"))  # the one byte msgpack reserves: the link must end
    link.drain(2)
    link.close()


def scenario_slow_loris(fz: Fuzz) -> None:
    blob = frame(mp_pack({"method": "ping"}))
    link = fz.link(10)
    for byte in blob:
        link.sock.sendall(bytes([byte]))
        time.sleep(0.05 if fz.quick else 0.2)
    answer = link.read_frame(5)
    if answer is None or result_of(mp_unpack(answer))[0] != "pong":
        fz.finding("slow_loris", "a ping sent one byte at a time was not answered", repr(answer))
    link.close()
    stalled = []
    for _ in range(MAX_CONNECTIONS // 4):
        link = fz.link(5)
        link.sock.sendall(blob[:3])
        stalled.append(link)
    if not fz.canary("slow_loris (while 64 links stall mid-prefix)"):
        return
    hold = 5 if fz.quick else FIRST_BYTE_TIMEOUT + 5
    time.sleep(hold)
    dropped = sum(1 for link in stalled if link.ended(0.05))
    fz.observe("slow_loris", f"{dropped}/{len(stalled)} links stalled mid-prefix were dropped within {hold:.0f}s")
    for link in stalled:
        link.close()


def scenario_half_close(fz: Fuzz) -> None:
    link = fz.session()
    link.send({"method": "ping"})
    link.sock.shutdown(socket.SHUT_WR)
    answer = link.read_frame(5)
    if answer is None or result_of(mp_unpack(answer))[0] != "pong":
        fz.finding("half_close", "a request sent before the half-close went unanswered", repr(answer))
    if not link.ended(5):
        fz.finding("half_close", "the link stayed open after the reply to a half-closed client")
    link.close()
    partial = fz.link(5)
    partial.sock.sendall(frame(mp_pack({"method": "ping"}))[:6])
    partial.sock.shutdown(socket.SHUT_WR)
    if partial.drain(5) != 0:
        fz.finding("half_close", "a half-frame was answered")
    partial.close()


def scenario_many_connections(fz: Fuzz) -> None:
    extra = 32  # what waits in the listen backlog
    links = []
    for _ in range(MAX_CONNECTIONS + extra):
        link = fz.link(60)
        link.send({"method": "ping"})
        links.append(link)
    served, waiting = [], []
    for link in links:
        try:
            (served if link.read_frame(0.5) is not None else waiting).append(link)
        except TimeoutError:
            waiting.append(link)
    if len(served) < MAX_CONNECTIONS - 8:
        fz.finding("many_connections", "connections under the cap were not served", f"{len(served)}/{MAX_CONNECTIONS}")
    for link in served:
        link.close()
    late = 0
    for link in waiting:
        try:
            late += link.read_frame(30) is not None
        except TimeoutError:
            pass
    if late != len(waiting):
        fz.finding(
            "many_connections", "connections past the cap were not served once others closed", f"{late}/{len(waiting)}"
        )
    for link in waiting:
        link.close()


def scenario_silent_flood(fz: Fuzz) -> None:
    """The cap's worst case: every slot held by a client that never writes. Measures the stall."""
    if fz.quick:
        return
    holders = []
    for _ in range(MAX_CONNECTIONS):
        link = fz.link(5)
        holders.append(link)
    started = time.monotonic()
    try:
        canary = fz.link(FIRST_BYTE_TIMEOUT + 15)
        canary.send({"method": "ping"})
        answered = canary.read_frame(FIRST_BYTE_TIMEOUT + 10) is not None
        canary.close()
    except OSError:
        answered = False
    waited = time.monotonic() - started
    if not answered:
        fz.finding("silent_flood", "a client was not served after the first-byte deadline", f"{waited:.0f}s")
    else:
        fz.observe("silent_flood", f"a fresh client waited {waited:.1f}s behind {MAX_CONNECTIONS} silent ones")
    for link in holders:
        link.close()


def scenario_never_reads(fz: Fuzz) -> None:
    link = fz.session("fuzz-reader")
    sent = 0
    link.sock.settimeout(0.5)
    request = frame(mp_pack(threads()))
    try:
        for _ in range(200_000):
            link.sock.sendall(request)
            sent += 1
            if sent % 50 == 0 and not fz.canary("never_reads (while a client holds unread replies)"):
                break
    except (TimeoutError, OSError):
        pass
    log(f"  never_reads: queued {sent} requests unread")
    if fz.quick:
        link.close()
        return
    time.sleep(LINK_WRITE_TIMEOUT + 10)
    link.sock.settimeout(5)
    closed = False
    try:
        while True:
            if not link.sock.recv(1 << 20):
                closed = True
                break
    except TimeoutError:
        pass
    except OSError:
        closed = True
    if not closed:
        fz.finding("never_reads", "a client that never read is still attached", f"{LINK_WRITE_TIMEOUT + 10:.0f}s later")
    link.close()


def scenario_big_bodies(fz: Fuzz) -> None:
    link = fz.session("fuzz-big")
    for size, expect in [(POST_LIMIT, "agent_posted"), (POST_LIMIT + 1, "agent_refused"), (MIB, "agent_refused")]:
        result, data = link.call(new_thread_post(f"big {size}", "x" * size), timeout=30)
        if result != expect:
            fz.finding("big_bodies", f"a {size}-byte body", f"{result}: {str(data)[:120]}, wanted {expect}")
    body = new_thread_post("huge", "x" * (MAX_FRAME - 4096))
    result, _ = link.call(body, timeout=60)
    if result not in ("agent_refused", None):
        fz.finding("big_bodies", "a frame near the cap was accepted", repr(result))
    link.close()


def scenario_rss_growth(fz: Fuzz) -> None:
    cycles = 300 if fz.quick else 3000
    samples = []
    for n in range(cycles):
        link = fz.session(f"fuzz-{n % 8}")
        link.call({"method": "ping"})
        link.close()
        if n in (cycles // 3, cycles - 1):
            time.sleep(0.5)
            samples.append(fz.rss())
    growth = samples[-1] - samples[0]
    log(f"  rss_growth: {samples[0] / MIB:.0f} -> {samples[-1] / MIB:.0f} MiB over {cycles - cycles // 3} cycles")
    if growth > 64 * MIB:
        fz.finding(
            "rss_growth", "connect/hello/ping/close leaks", f"{growth / MIB:.0f} MiB over {cycles - cycles // 3} cycles"
        )


# ---------------------------------------------------------------------------------------------------
# CLI races
# ---------------------------------------------------------------------------------------------------


def agent_cli(
    fz: Fuzz, args: list[str], agent_id: str, stdin: str | None = None, timeout: float = 120
) -> tuple[int, str, str]:
    env = fz.iso.env({"BASEMIND_AGENT_ID": agent_id})
    try:
        done = subprocess.run(  # noqa: S603 - the binary under test
            [str(fz.binary), "--json", *args], cwd=fz.repo, env=env, input=stdin, capture_output=True,
            text=True, timeout=timeout, check=False,
        )  # fmt: skip
    except OSError as exc:  # an argument past ARG_MAX never starts
        return -1, "", repr(exc)
    return done.returncode, done.stdout, done.stderr


def scenario_cli_races(fz: Fuzz) -> None:
    width = 16
    rounds = 2 if fz.quick else 6
    subs = ["", "w1", "review-1", "BAD", "x" * 33, "a.b", "-"]
    bodies = {"small": "hello", "limit": "y" * POST_LIMIT, "over": "z" * (POST_LIMIT + 1)}
    outcomes: list[tuple[str, int, str, str]] = []
    posted: dict[str, list[str]] = {}
    guard = threading.Lock()

    def one(round_no: int, n: int) -> None:
        rng = random.Random(f"{fz.seed}-{round_no}-{n}")
        agent = f"racer-{n % 4}"
        sub = rng.choice(subs)
        flags = ["--as", sub] if sub else []
        kind = rng.choice(["post", "post", "inbox", "threads", "reply"])
        body_name = rng.choice(list(bodies))
        subject = f"race {round_no}-{n}"
        if kind == "post":
            args = ["agent", "post", "--subject", subject, "--body", bodies[body_name], *flags]
        elif kind == "reply":
            args = ["agent", "post", "--thread", "t-aaaaaa", "--body", "late", *flags]
        elif kind == "inbox":
            args = ["agent", "inbox", rng.choice(["--peek", "--unread=false", "--limit=0", "--limit=3"]), *flags]
        else:
            args = ["agent", "threads", *rng.choice([[], ["--limit=0"], ["--limit=2"], ["--archived"]]), *flags]
        code, out, err = agent_cli(fz, args, agent)
        with guard:
            outcomes.append((kind, code, out, err))
            if kind == "post" and code == 0:
                posted.setdefault(agent, []).append(subject)
                if body_name == "over":
                    fz.finding("cli_races", "a body over the limit was accepted", subject)

    with concurrent.futures.ThreadPoolExecutor(max_workers=width) as pool:
        for round_no in range(rounds):
            list(pool.map(lambda n, r=round_no: one(r, n), range(width)))
    for kind, code, out, err in outcomes:
        if code not in DOCUMENTED_EXIT_CODES:
            fz.finding("cli_races", f"agent {kind} exit {code}", err[:200])
        if any(marker in out + err for marker in PANIC_MARKERS):
            fz.finding("cli_races", f"agent {kind} panicked", err[:200])
    for agent, subjects in posted.items():
        code, out, err = agent_cli(fz, ["agent", "threads", "--limit=100", "--archived"], agent)
        if code != 0:
            fz.finding("cli_races", "listing after the race failed", err[:200])
            continue
        listed = {t.get("subject") for t in json.loads(out or "{}").get("threads", [])}
        missing = [subject for subject in subjects if subject not in listed]
        if missing:
            fz.finding(
                "cli_races",
                f"{agent}: acknowledged threads are not listed",
                f"{len(missing)} of {len(subjects)}: {missing[:3]}",
            )


def scenario_cli_limit_zero(fz: Fuzz) -> None:
    for n in range(3):
        code, _, err = agent_cli(
            fz, ["agent", "post", "--subject", f"limit zero {n}", "--to", "limit-reader", "--body", "b"], "limit-poster"
        )
        if code != 0:
            fz.finding("cli_limit_zero", "setup post failed", err[:200])
            return
    code, out, err = agent_cli(fz, ["agent", "threads", "--limit=0"], "limit-poster")
    count = len(json.loads(out or "{}").get("threads", [])) if code == 0 else -1
    if count != 1:
        fz.finding("cli_limit_zero", "threads --limit 0 is not one thread", f"exit {code}, {count} threads {err[:100]}")
    code, out, err = agent_cli(fz, ["agent", "inbox", "--peek", "--limit=0"], "limit-reader")
    reply = json.loads(out or "{}") if code == 0 else {}
    if len(reply.get("messages", [])) != 1 or not reply.get("more"):
        fz.finding("cli_limit_zero", "inbox --peek --limit 0 is not one message with more", f"exit {code}: {out[:160]}")


def scenario_cli_stdin(fz: Fuzz) -> None:
    """`agent post` takes its body only as a flag; the one command that reads stdin is the hook."""
    event = json.dumps({"session_id": "s", "tool_name": "agent_post", "tool_input": {"body": "x" * MIB}})
    for hook in ("name", "pre-tool-use"):
        env_host = {"BASEMIND_HOST": "claude"}
        env = fz.iso.env(env_host)
        done = subprocess.run(  # noqa: S603 - the binary under test
            [str(fz.binary), "agent", "hook", hook], cwd=fz.repo, env=env, input=event,
            capture_output=True, text=True, timeout=60, check=False,
        )  # fmt: skip
        if done.returncode != 0:
            fz.finding("cli_stdin", f"hook {hook} failed on a 1 MiB event", done.stderr[:200])
    garbage = subprocess.run(  # noqa: S603 - the binary under test
        [str(fz.binary), "agent", "hook", "name"], cwd=fz.repo, env=fz.iso.env({"BASEMIND_HOST": "claude"}),
        input=b"\xff\xfe{", capture_output=True, timeout=60, check=False,
    )  # fmt: skip
    if garbage.returncode != 0:
        fz.finding(
            "cli_stdin",
            "a hook that cannot read its event failed the call it watches",
            garbage.stderr.decode(errors="replace")[:200],
        )
    code, _, err = agent_cli(fz, ["agent", "post", "--subject", "one megabyte", "--body", "x" * MIB], "big-arg")
    if code not in (-1, 1, 2):
        fz.finding("cli_stdin", "a 1 MiB --body was neither refused nor unrunnable", f"exit {code}: {err[:120]}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--seed", type=int, default=0, help="0 picks one from the clock; it is logged either way")
    ap.add_argument("--quick", action="store_true", help="fewer iterations, no 30 s waits")
    ap.add_argument("--rss-budget-mb", type=int, default=256, help="growth one scenario may leave behind")
    ap.add_argument("--only", help="comma-separated scenario names")
    args = ap.parse_args()
    if sys.platform == "win32":
        raise SystemExit("daemon_wire_fuzz.py drives a Unix socket")
    seed = args.seed or int(time.time())
    log(f"seed {seed}")
    out = args.out or default_out_root() / time.strftime("wirefuzz-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("wirefuzz")
    install_cleanup(lambda: (terminate_owned(iso.root), iso.cleanup()))
    binary = iso.stage_binary(args.binary.resolve())
    repo = build_fixture(iso.root / "repo", with_docs=False)
    fz = Fuzz(binary, iso, repo, out, random.Random(seed), seed, args.quick, args.rss_budget_mb * MIB)
    fz.start_daemon()
    log(f"daemon pid {fz.daemon_pid}, socket {fz.socket_path}")
    scenarios: list[tuple[str, Callable[[Fuzz], None]]] = [
        ("valid", scenario_valid),
        ("truncated", scenario_truncated),
        ("oversize_prefix", scenario_oversize_prefix),
        ("garbage", scenario_garbage),
        ("mutate", scenario_mutate),
        ("interleaved", scenario_interleaved),
        ("slow_loris", scenario_slow_loris),
        ("half_close", scenario_half_close),
        ("many_connections", scenario_many_connections),
        ("silent_flood", scenario_silent_flood),
        ("never_reads", scenario_never_reads),
        ("big_bodies", scenario_big_bodies),
        ("rss_growth", scenario_rss_growth),
        ("cli_limit_zero", scenario_cli_limit_zero),
        ("cli_stdin", scenario_cli_stdin),
        ("cli_races", scenario_cli_races),
    ]
    wanted = set(args.only.split(",")) if args.only else None
    for name, scenario in scenarios:
        if wanted is None or name in wanted:
            fz.run(name, lambda scenario=scenario: scenario(fz))
    summary = {
        "seed": seed,
        "daemon_pid": fz.daemon_pid,
        "findings": fz.findings,
        "observations": fz.observations,
        "rss_mib": fz.rss() / MIB,
    }
    (out / "daemon_wire_fuzz.json").write_text(json.dumps(summary, indent=1))
    log(f"{len(fz.findings)} findings; {out}")
    if os.environ.get("BASEMIND_HARDENING_KEEP") is None:
        terminate_owned(iso.root)
    return 1 if fz.findings else 0


if __name__ == "__main__":
    raise SystemExit(main())
