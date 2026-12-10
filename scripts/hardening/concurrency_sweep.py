#!/usr/bin/env python3
"""Concurrency sweep: one MCP session answers many verbs from many threads while the working tree
changes under it and rescans run. Every call must answer inside the deadline with a result or a
structured error; the server must stay alive; the same read asked twice with no change in between
must answer the same.

Usage:
    concurrency_sweep.py --binary target/release/basemind [--out DIR] [--seconds 60]
"""

from __future__ import annotations

import argparse
import collections
import json
import random
import re
import sys
import threading
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Isolation, McpError, McpSession, default_out_root, install_cleanup, log, run_cli, terminate_owned  # noqa: E402
from fixtures import build_fixture  # noqa: E402

CALLS = [
    ("code_grep", {"pattern": "compute_total", "limit": 5}),
    ("code_outline", {"path": "src/lib.rs"}),
    ("code_read", {"path": "src/lib.rs", "symbol": "compute_total"}),
    ("code_refs", {"name": "compute_total"}),
    ("code_search", {"query": "compute the total", "limit": 5}),
    ("code_symbols", {"name": "compute"}),
    ("docs_search", {"query": "handbook", "limit": 5}),
    ("find_files", {"query": "lib"}),
    ("git_log", {"limit": 5}),
    ("git_blame", {"path": "src/lib.rs"}),
    ("git_diff", {}),
    ("index_status", {}),
    ("memory_search", {"query": "x"}),
    ("memory_save", {"key": "c/k", "value": "v"}),
    ("index_rescan", {"paths": ["src/lib.rs"]}),
    ("index_rescan", {}),
]
DEADLINE = 60.0
SETTLE_SECS = 10.0
SETTLE_POLL_SECS = 0.5


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--seconds", type=float, default=60)
    ap.add_argument("--threads", type=int, default=16)
    args = ap.parse_args()
    out = args.out or default_out_root() / time.strftime("conc-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("conc")
    holder: list[McpSession] = []
    install_cleanup(lambda: ([s.kill() for s in holder], terminate_owned(iso.root), iso.cleanup()))
    binary = iso.stage_binary(args.binary.resolve())
    env = iso.env()
    repo = build_fixture(iso.root / "repo")
    scan = run_cli(binary, ["scan"], repo, env, timeout=1800)
    if scan.returncode != 0:
        log(f"scan failed: {scan.stderr[-400:]}")
        (out / "concurrency.json").write_text(
            json.dumps(
                {
                    "findings": [
                        {"tool": "scan", "why": f"initial scan exits {scan.returncode}", "detail": scan.stderr[-300:]}
                    ]
                },
                indent=1,
            )
        )
        return 1
    sess = McpSession(binary, repo, env, out / "serve-stderr.log", "conc")
    holder.append(sess)
    sess.initialize(timeout=300)

    stop = time.monotonic() + args.seconds
    lock = threading.Lock()
    stats: dict[str, float] = {"calls": 0, "ok": 0, "error": 0, "seconds": args.seconds}
    errors: collections.Counter[str] = collections.Counter()
    findings: list[dict] = []

    def record(tool: str, why: str, detail: str) -> None:
        with lock:
            findings.append({"tool": tool, "why": why, "detail": detail[:300]})
        log(f"FINDING {tool}: {why}: {detail[:160]}")

    def worker(seed: int) -> None:
        rng = random.Random(seed)
        while time.monotonic() < stop:
            tool, call_args = rng.choice(CALLS)
            try:
                res = sess.call(tool, call_args, timeout=DEADLINE)
            except McpError as exc:
                record(tool, "transport", str(exc))
                continue
            with lock:
                stats["calls"] += 1
                stats["error" if res.is_error else "ok"] += 1
            if res.secs > DEADLINE / 2:
                record(tool, "slow", f"{res.secs:.1f}s")
            if any(m in res.text for m in ("panicked", "stack backtrace")):
                record(tool, "panic text", res.text[:200])
            if res.is_error:
                with lock:
                    errors[f"{tool}: {res.text[:110]}"] += 1
            if res.is_error and not (isinstance(res.body, dict) and res.body.get("error")):
                record(tool, "unstructured error", res.text[:200])

    def mutator() -> None:
        rng = random.Random(99)
        n = 0
        while time.monotonic() < stop:
            n += 1
            lib = repo / "src" / "lib.rs"
            lib.write_text(lib.read_text() + f"\npub fn gen_{n}() -> u32 {{ {n} }}\n")
            if rng.random() < 0.3:
                (repo / "src" / f"tmp_{n % 5}.rs").write_text(f"pub fn t{n}() {{}}\n")
            if rng.random() < 0.3:
                (repo / "src" / f"tmp_{rng.randrange(5)}.rs").unlink(missing_ok=True)
            time.sleep(0.05)

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(args.threads)] + [
        threading.Thread(target=mutator)
    ]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    alive = sess.proc.poll() is None
    if not alive:
        record("server", "died", f"exit {sess.proc.poll()}")
    try:
        final = sess.call("index_status", {}, timeout=60)
        if final.is_error:
            record("index_status", "final status failed", final.text)
    except McpError as exc:
        record("index_status", "final status transport", str(exc))
    # determinism: the same read twice with no change in between, once pending watcher publications have settled
    settle_until = time.monotonic() + SETTLE_SECS
    previous = None
    while time.monotonic() < settle_until:
        try:
            current = sess.call("index_status", {}, timeout=60).text
        except McpError:
            break
        if current == previous:
            break
        previous = current
        time.sleep(SETTLE_POLL_SECS)
    for tool, call_args in CALLS[:8]:
        try:
            a = sess.call(tool, call_args, timeout=60)
            b = sess.call(tool, call_args, timeout=60)
        except McpError as exc:
            record(tool, "determinism transport", str(exc))
            break
        a.text, b.text = (re.sub(r"elapsed_us\"?: ?\d+", "elapsed_us", x.text) for x in (a, b))
        if a.text != b.text:
            (out / f"nondeterministic-{tool}-a.txt").write_text(a.text)
            (out / f"nondeterministic-{tool}-b.txt").write_text(b.text)
        if a.text != b.text and tool not in ("code_search", "docs_search"):
            record(tool, "nondeterministic", f"{a.text[:80]!r} vs {b.text[:80]!r}")
    sess.close()
    (out / "concurrency.json").write_text(
        json.dumps({"stats": stats, "errors": errors, "findings": findings}, indent=1)
    )
    log(f"{stats}, {len(findings)} findings; {out}")
    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())
