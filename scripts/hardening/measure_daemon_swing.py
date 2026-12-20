#!/usr/bin/env python3
"""Daemon memory swing while idle on a large indexed repository (#491).

Scans `--repo` into a throwaway data home, starts the daemon (`daemon ensure`), lets it settle for
`--settle` seconds, then samples its resident set and, where the platform has it, its physical
footprint every `--interval` seconds for `--duration` seconds with no client attached. The swing of a
60-second window is the largest value minus the smallest within it; the report gives the largest
swing over all windows and passes when that stays under `--limit-mib` (500). Exit 0 on pass, 1 on
fail, 2 when the daemon cannot be found. The footprint is judged when present, else the RSS.

Usage:
    measure_daemon_swing.py --binary target/release/basemind --repo PATH [--duration 600] [--interval 2] \\
        [--window 60] [--limit-mib 500] [--settle 60] [--out FILE]
    measure_daemon_swing.py --selftest
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402 - path set up above
    MIB,
    Isolation,
    owned_processes,
    role_of,
    run_cli,
    sample_pid,
    terminate_owned,
)


def max_swing(points: list[tuple[float, float]], window_s: float) -> tuple[float, float]:
    """Largest max-min of the values in any window of `window_s` seconds, and where it starts.

    `points` are (seconds, MiB) sorted by time. A window is every run of points whose times lie
    within `window_s` of its first point; a series shorter than one window is one window.
    """
    best, at = 0.0, 0.0
    low = 0
    for high, (t, _) in enumerate(points):
        while t - points[low][0] > window_s:
            low += 1
        values = [v for _, v in points[low : high + 1]]
        swing = max(values) - min(values)
        if swing > best:
            best, at = swing, points[low][0]
    return best, at


def find_daemon(root: Path) -> int | None:
    return next((pid for pid, argv in owned_processes(root).items() if role_of(argv) == "daemon"), None)


def sample_value(pid: int) -> tuple[float, float | None] | None:
    info = sample_pid(pid)
    if info is None:
        return None
    return info.rss / MIB, (info.footprint / MIB if info.footprint is not None else None)


def run(args: argparse.Namespace) -> int:
    iso = Isolation("daemon-swing")
    try:
        env = iso.env()
        scan = run_cli(args.binary, ["scan", "--root", str(args.repo)], args.repo, env, timeout=7200)
        if scan.returncode != 0:
            print(f"scan failed: {scan.stderr[-400:]}", file=sys.stderr)
            return 2
        ensure = run_cli(args.binary, ["daemon", "ensure", "--root", str(args.repo)], args.repo, env, timeout=300)
        pid = find_daemon(iso.root)
        if ensure.returncode != 0 or pid is None:
            print(f"no daemon: {ensure.stderr[-400:]}", file=sys.stderr)
            return 2
        time.sleep(args.settle)
        rss_points: list[tuple[float, float]] = []
        foot_points: list[tuple[float, float]] = []
        begin = time.monotonic()
        while (elapsed := time.monotonic() - begin) < args.duration:
            sample = sample_value(pid)
            if sample is None:
                print("the daemon exited during the run", file=sys.stderr)
                return 1
            rss_points.append((elapsed, sample[0]))
            if sample[1] is not None:
                foot_points.append((elapsed, sample[1]))
            time.sleep(args.interval)
        judged_name, judged = ("footprint", foot_points) if foot_points else ("rss", rss_points)
        swing, at = max_swing(judged, args.window)
        report = {
            "bench": "daemon_idle_swing",
            "duration_s": args.duration,
            "interval_s": args.interval,
            "window_s": args.window,
            "samples": len(judged),
            "judged": judged_name,
            "max_swing_mib": round(swing, 1),
            "window_start_s": round(at, 1),
            "min_mib": round(min(v for _, v in judged), 1),
            "max_mib": round(max(v for _, v in judged), 1),
            "rss_max_swing_mib": round(max_swing(rss_points, args.window)[0], 1),
            "limit_mib": args.limit_mib,
            "pass": swing <= args.limit_mib,
        }
        text = json.dumps(report, indent=2)
        print(text)
        if args.out:
            args.out.write_text(text + "\n")
        return 0 if report["pass"] else 1
    finally:
        terminate_owned(iso.root)
        iso.cleanup()


def selftest() -> int:
    assert max_swing([(0, 100), (2, 100)], 60) == (0.0, 0.0)
    assert max_swing([(0, 100), (30, 700), (59, 150)], 60) == (600.0, 0.0)
    # The 600 MiB spike at t=30 and the 100 MiB floor at t=0 are more than a window apart at t=100.
    series = [(0, 100), (30, 700), (100, 120), (130, 130)]
    assert max_swing(series, 60) == (600.0, 0.0)
    assert max_swing([(0, 100), (70, 900), (100, 800)], 60) == (100.0, 70.0)
    assert max_swing([], 60) == (0.0, 0.0)
    me = sample_value(os.getpid())
    assert me is not None and me[0] > 0
    assert find_daemon(Path("/nonexistent-root-for-selftest")) is None
    print("measure_daemon_swing selftest ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path)
    ap.add_argument("--repo", type=Path)
    ap.add_argument("--duration", type=float, default=600.0)
    ap.add_argument("--interval", type=float, default=2.0)
    ap.add_argument("--window", type=float, default=60.0)
    ap.add_argument("--limit-mib", type=float, default=500.0)
    ap.add_argument("--settle", type=float, default=60.0, help="seconds between daemon start and the first sample")
    ap.add_argument("--out", type=Path)
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if not args.binary or not args.repo:
        ap.error("--binary and --repo are required")
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
