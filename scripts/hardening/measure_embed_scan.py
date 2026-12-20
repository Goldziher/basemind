#!/usr/bin/env python3
"""Embedding scan of a Rust tree: wall time and peak RSS per binary (#442).

Compares binaries, typically one built before the padded-token window budget and one after, on the
same tree. Each run copies the tree into a throwaway root with a fresh data home, runs a cold
`basemind scan` (which embeds inline) and records wall time and the peak resident set of the whole
process tree. The best wall time of `--runs` runs is reported per binary, with every run's numbers.
`--embed-memory-mb` writes `[resources] embed_memory_mb` into the copy's basemind.toml; `--env`
passes further `BASEMIND_*` variables.

Usage:
    measure_embed_scan.py --repo PATH --binary before=/path/old --binary after=/path/new \\
        [--runs 3] [--embed-memory-mb 2048] [--env BASEMIND_X=1] [--expect-files 162] [--out result.json]
    measure_embed_scan.py --selftest
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Isolation, host_info  # noqa: E402 - path set up above
from measure_proc import Measured, best_of, copy_tree, parse_env, run_measured  # noqa: E402


def one_run(binary: Path, repo: Path, embed_mb: int | None, extra_env: dict[str, str]) -> Measured:
    """One cold embedding scan of a copy of `repo` in a fresh isolated root."""
    iso = Isolation("embed-scan")
    try:
        config = f"[resources]\nembed_memory_mb = {embed_mb}\n" if embed_mb is not None else ""
        work = copy_tree(repo, iso.root / "repo", config)
        result = run_measured([str(binary), "scan", "--root", str(work)], work, iso.env(extra_env))
    finally:
        iso.cleanup()
    if result.returncode != 0:
        raise SystemExit(f"{binary} scan exited {result.returncode}: {result.stderr[-400:]}")
    return result


def record(label: str, best: Measured, every: list[Measured]) -> dict[str, object]:
    return {
        "label": label,
        "best_wall_s": round(best.wall_s, 2),
        "peak_rss_mib_of_best": round(best.peak_rss_mib, 1),
        "max_peak_rss_mib": round(max(r.peak_rss_mib for r in every), 1),
        "runs": [{"wall_s": round(r.wall_s, 2), "peak_rss_mib": round(r.peak_rss_mib, 1)} for r in every],
    }


def parse_binaries(specs: list[str]) -> list[tuple[str, Path]]:
    pairs = []
    for spec in specs:
        label, sep, path = spec.partition("=")
        if not sep or not Path(path).is_file():
            raise SystemExit(f"--binary expects LABEL=PATH to an existing file, got {spec!r}")
        pairs.append((label, Path(path)))
    return pairs


def selftest() -> int:
    assert parse_binaries([f"x={sys.executable}"]) == [("x", Path(sys.executable))]
    for bad in ("nolabel", "x=/does/not/exist"):
        try:
            parse_binaries([bad])
        except SystemExit:
            continue
        raise AssertionError(bad)
    a = Measured(2.0, 100.0)
    b = Measured(1.5, 90.0)
    row = record("t", b, [a, b])
    assert row["best_wall_s"] == 1.5 and row["max_peak_rss_mib"] == 100.0
    print("measure_embed_scan selftest ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", type=Path, help="the Rust tree to scan (read only; copied per run)")
    ap.add_argument("--binary", action="append", default=[], help="LABEL=PATH of a basemind binary; repeatable")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--embed-memory-mb", type=int, default=None)
    ap.add_argument("--env", action="append", default=[], help="BASEMIND_<NAME>=<value>; repeatable")
    ap.add_argument("--expect-files", type=int, default=162, help="warn when the tree holds another count of .rs files")
    ap.add_argument("--out", type=Path, help="also write the JSON here")
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if not args.repo or not args.binary:
        ap.error("--repo and at least one --binary are required")
    files = sum(1 for _ in args.repo.rglob("*.rs") if "target" not in _.parts)
    if files != args.expect_files:
        print(f"warning: {files} .rs files, expected {args.expect_files}", file=sys.stderr)
    extra = parse_env(args.env)
    rows = []
    for label, binary in parse_binaries(args.binary):
        best, every = best_of(args.runs, lambda b=binary: one_run(b, args.repo, args.embed_memory_mb, extra))
        rows.append(record(label, best, every))
    report = {
        "bench": "embed_scan",
        "rust_files": files,
        "embed_memory_mb": args.embed_memory_mb,
        "host": host_info(),
        "results": rows,
    }
    text = json.dumps(report, indent=2)
    print(text)
    if args.out:
        args.out.write_text(text + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
