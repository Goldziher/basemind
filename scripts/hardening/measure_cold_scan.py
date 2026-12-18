#!/usr/bin/env python3
"""Cold scan wall time and peak RSS, best of three, recorded as JSON under benchmarks/ (#539).

Each run scans `--repo` in place with a fresh data home (a cold index every time) and records wall
time and the peak resident set of the whole process tree. The record keeps every run and the best
one, the binary's version, the host and the repository's HEAD, and is written to
`benchmarks/cold_scan-<name>-<unix time>.json` unless `--out` names a file.

Usage:
    measure_cold_scan.py --binary target/release/basemind --repo PATH [--name NAME] [--runs 3] [--out FILE]
    measure_cold_scan.py --selftest
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Isolation, binary_version, host_info, repo_root  # noqa: E402 - path set up above
from measure_proc import Measured, best_of, run_measured  # noqa: E402

SCHEMA = 1


def cold_scan(binary: Path, repo: Path) -> Measured:
    """One scan of `repo` into an empty data home."""
    iso = Isolation("cold-scan")
    try:
        result = run_measured([str(binary), "scan", "--root", str(repo)], repo, iso.env())
    finally:
        iso.cleanup()
    if result.returncode != 0:
        raise SystemExit(f"scan exited {result.returncode}: {result.stderr[-400:]}")
    return result


def head_of(repo: Path) -> str | None:
    out = subprocess.run(  # noqa: S603, S607 - fixed git invocation
        ["git", "-C", str(repo), "rev-parse", "HEAD"], capture_output=True, text=True, check=False
    )
    return out.stdout.strip() or None


def build_record(name: str, version: str, head: str | None, best: Measured, every: list[Measured]) -> dict[str, object]:
    return {
        "bench": "cold_scan",
        "schema": SCHEMA,
        "name": name,
        "unix_time": int(time.time()),
        "basemind_version": version,
        "repo_head": head,
        "host": host_info(),
        "best": {"wall_s": round(best.wall_s, 3), "peak_rss_mib": round(best.peak_rss_mib, 1)},
        "runs": [{"wall_s": round(r.wall_s, 3), "peak_rss_mib": round(r.peak_rss_mib, 1)} for r in every],
    }


def selftest() -> int:
    runs = [Measured(3.0, 500.0), Measured(2.5, 520.0), Measured(2.9, 480.0)]
    best = min(runs, key=lambda r: r.wall_s)
    rec = build_record("t", "0.0.0", None, best, runs)
    assert rec["best"] == {"wall_s": 2.5, "peak_rss_mib": 520.0}
    assert len(rec["runs"]) == 3  # type: ignore[arg-type]
    json.dumps(rec)
    print("measure_cold_scan selftest ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path)
    ap.add_argument("--repo", type=Path)
    ap.add_argument("--name", help="label for the record (default: the repository directory name)")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--out", type=Path)
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if not args.binary or not args.repo:
        ap.error("--binary and --repo are required")
    name = args.name or args.repo.resolve().name
    iso = Isolation("version")
    try:
        version = binary_version(args.binary, iso)
    finally:
        iso.cleanup()
    best, every = best_of(args.runs, lambda: cold_scan(args.binary, args.repo))
    record = build_record(name, version, head_of(args.repo), best, every)
    out = args.out or repo_root() / "benchmarks" / f"cold_scan-{name}-{record['unix_time']}.json"
    out.write_text(json.dumps(record, indent=2) + "\n")
    print(json.dumps(record["best"]), f"-> {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
