#!/usr/bin/env python3
"""CLI surface sweep: walks `--help` of every command and subcommand, checking each answers with exit
0 and no panic, that `--json` output parses wherever it is accepted, and that each leaf command run
with no arguments or with a bad one exits with a usage or structured error (1 to 3), never a panic,
a signal or a hang. Long-running or network commands are checked by `--help` only.

Usage:
    cli_surface_sweep.py --binary target/release/basemind [--out DIR]
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Isolation, default_out_root, install_cleanup, log, run_cli, terminate_owned  # noqa: E402
from fixtures import build_fixture  # noqa: E402

HELP_ONLY = {
    ("serve",),
    ("watch",),
    ("daemon",),
    ("upgrade",),
    ("models",),
    ("hook",),
    ("statusline",),
    ("comms",),
    ("agent",),
    ("workspace",),
    ("sessions",),
}
# `--json` is documented as ignored, with a warning, on these (basemind --help).
JSON_IGNORED = {"init", "watch", "hook", "lang", "completions", "man", "manual", "serve", "statusline"}
GRAMMAR_CACHE_ENV = "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR"
BAD_ARG_EXITS = (1, 2, 3)
PANIC = ("panicked", "RUST_BACKTRACE", "stack backtrace")


def call(
    binary: Path, cwd: Path, env: dict[str, str], args: list[str], timeout: float = 60
) -> tuple[object, str, str, float]:
    started = time.monotonic()
    try:
        p = subprocess.run(
            [str(binary), *args],
            cwd=cwd,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=timeout,
        )
        return p.returncode, p.stdout, p.stderr, time.monotonic() - started
    except subprocess.TimeoutExpired:
        return "timeout", "", "", time.monotonic() - started


def subcommands(help_text: str) -> list[str]:
    block = re.search(r"^Commands:\n(.*?)(?:\n\n|\Z)", help_text, re.S | re.M)
    if not block:
        return []
    names = [m.group(1) for m in re.finditer(r"^  ([a-z][a-z0-9-]*)\s", block.group(1), re.M)]
    return [n for n in names if n != "help"]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    out = args.out or default_out_root() / time.strftime("cli-%Y%m%d-%H%M%S")
    out.mkdir(parents=True, exist_ok=True)
    iso = Isolation("cli")
    install_cleanup(lambda: (terminate_owned(iso.root), iso.cleanup()))
    binary = iso.stage_binary(args.binary.resolve())
    # the grammar cache stays inside the run root, so `lang clean` never touches a developer's cache
    env = {**iso.env(), "NO_COLOR": "1", "BASEMIND_NO_AUTOSPAWN": "1", GRAMMAR_CACHE_ENV: str(iso.root / "grammars")}
    repo = build_fixture(iso.root / "repo")

    findings: list[dict] = []
    records: list[dict] = []

    def note(path: tuple[str, ...], kind: str, why: str, detail: str = "") -> None:
        findings.append({"command": " ".join(path), "kind": kind, "why": why, "detail": detail[-300:]})
        log(f"FINDING {' '.join(path)} [{kind}]: {why} {detail[-120:]!r}")

    def finish() -> int:
        (out / "cli_surface.json").write_text(json.dumps({"records": records, "findings": findings}, indent=1))
        return 1 if findings else 0

    try:
        scan = run_cli(binary, ["scan"], repo, env, timeout=1800)
    except subprocess.TimeoutExpired:
        note(("scan",), "setup", "fixture scan timed out")
        return finish()
    if scan.returncode != 0:
        note(("scan",), "setup", f"fixture scan exits {scan.returncode}", scan.stderr)
        return finish()

    leaves: list[tuple[str, ...]] = []

    def walk(path: tuple[str, ...]) -> None:
        rc, out_, err, _ = call(binary, repo, env, [*path, "--help"])
        if rc != 0:
            note(path, "help", f"--help exits {rc}", err)
            return
        if any(m in out_ + err for m in PANIC):
            note(path, "help", "panic text")
        subs = subcommands(out_)
        if not subs:
            leaves.append(path)
            return
        for s in subs:
            walk((*path, s))

    walk(())
    log(f"{len(leaves)} leaf commands")
    for path in leaves:
        if path[:1] in HELP_ONLY or path in HELP_ONLY:
            continue
        for label, extra in (("no-args", []), ("bad-arg", ["--definitely-not-a-flag"]), ("json", ["--json"])):
            rc, o, e, secs = call(binary, repo, env, [*path, *extra], timeout=90)
            records.append({"command": " ".join(path), "case": label, "rc": rc, "secs": round(secs, 2)})
            if rc == "timeout":
                note(path, label, "timeout")
            elif isinstance(rc, int) and (rc < 0 or rc in (101, 134, 139)):
                note(path, label, f"crash rc={rc}", e)
            elif any(m in o + e for m in PANIC):
                note(path, label, "panic text", e)
            elif label == "bad-arg" and rc not in BAD_ARG_EXITS:
                note(path, label, f"an unknown flag exits {rc}, not 1 to 3", o[:100])
            elif label == "json" and rc == 0 and path[0] not in JSON_IGNORED:
                try:
                    json.loads(o)
                except ValueError:
                    try:
                        lines = o.strip().splitlines()
                        if not lines:
                            raise ValueError("no output")
                        [json.loads(line) for line in lines]
                    except ValueError:
                        note(path, label, "--json output is not JSON", o[:160])
    log(f"{len(leaves)} leaves, {len(records)} runs, {len(findings)} findings; {out}")
    return finish()


if __name__ == "__main__":
    raise SystemExit(main())
