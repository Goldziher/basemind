#!/usr/bin/env python3
"""Run a command and measure its wall time and the peak resident set of its whole process tree.

Shared by the measure_*.py scripts. The tree (the command plus every descendant, found with
`common.all_pids`) is sampled every `interval` seconds with `common.sample_pid`; on top of that the
direct child's exact peak comes from `wait4`'s rusage, so a spike between two samples is not lost.

Usage:
    measure_proc.py --selftest
"""

from __future__ import annotations

import argparse
import os
import resource
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import MIB, all_pids, expand_owned, sample_pid  # noqa: E402 - path set up above

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence

SAMPLE_INTERVAL_S = 0.05


@dataclass
class Measured:
    """What one run of a command cost."""

    wall_s: float
    peak_rss_mib: float
    peak_rss_by_argv0_mib: dict[str, float] = field(default_factory=dict)
    returncode: int = 0
    stdout: str = ""
    stderr: str = ""


def descendants(pid: int) -> set[int]:
    """`pid` and every process below it."""
    return expand_owned(all_pids(), {pid}, lambda _child, _parent: True, os.getpid())


def rusage_peak_mib(usage: object) -> float:
    """Peak resident set in MiB from a rusage record (bytes on macOS, KiB elsewhere)."""
    peak = float(usage.ru_maxrss)  # type: ignore[attr-defined]
    return peak / MIB if sys.platform == "darwin" else peak / 1024


def run_measured(
    cmd: Sequence[str],
    cwd: Path,
    env: Mapping[str, str],
    timeout: float = 3600.0,
    interval: float = SAMPLE_INTERVAL_S,
) -> Measured:
    """Run `cmd` to completion; return its wall time and the peak resident set of its tree."""
    started = time.monotonic()
    with open(os.devnull, "rb") as stdin, tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        proc = subprocess.Popen(  # noqa: S603 - the command under test
            list(cmd), cwd=cwd, env=dict(env), stdin=stdin, stdout=out, stderr=err
        )
        stop = threading.Event()
        peaks: dict[str, float] = {}
        tree_peak = 0.0

        def sample() -> None:
            nonlocal tree_peak
            while not stop.is_set():
                total = 0.0
                for pid in descendants(proc.pid):
                    info = sample_pid(pid)
                    if info is None:
                        continue
                    mib = info.rss / MIB
                    total += mib
                    name = Path(_argv0(pid)).name
                    peaks[name] = max(peaks.get(name, 0.0), mib)
                tree_peak = max(tree_peak, total)
                stop.wait(interval)

        sampler = threading.Thread(target=sample, daemon=True)
        sampler.start()
        deadline = started + timeout
        try:
            while True:
                done, status, usage = os.wait4(proc.pid, os.WNOHANG)
                if done:
                    break
                if time.monotonic() > deadline:
                    proc.kill()
                    os.wait4(proc.pid, 0)
                    raise subprocess.TimeoutExpired(list(cmd), timeout)
                time.sleep(0.02)
        finally:
            stop.set()
            sampler.join()
        wall = time.monotonic() - started
        out.seek(0)
        err.seek(0)
        result = Measured(
            wall_s=wall,
            peak_rss_mib=max(tree_peak, rusage_peak_mib(usage)),
            peak_rss_by_argv0_mib=dict(sorted(peaks.items())),
            returncode=os.waitstatus_to_exitcode(status),
            stdout=out.read().decode(errors="replace"),
            stderr=err.read().decode(errors="replace"),
        )
    return result


def _argv0(pid: int) -> str:
    from common import proc_argv  # noqa: PLC0415 - only the sampler needs it

    argv = proc_argv(pid)
    return argv[0] if argv else "?"


def copy_tree(source: Path, dest: Path, config_toml: str = "") -> Path:
    """Copy `source` to `dest` without VCS data and build output; write `config_toml` as basemind.toml."""
    shutil.copytree(source, dest, ignore=shutil.ignore_patterns(".git", "target", "node_modules"))
    if config_toml:
        (dest / "basemind.toml").write_text(config_toml)
    return dest


def parse_env(pairs: Sequence[str]) -> dict[str, str]:
    """`KEY=VALUE` strings as a dict; only `BASEMIND_*` keys are accepted."""
    env: dict[str, str] = {}
    for pair in pairs:
        key, sep, value = pair.partition("=")
        if not sep or not key.startswith("BASEMIND_"):
            raise SystemExit(f"--env expects BASEMIND_<NAME>=<value>, got {pair!r}")
        env[key] = value
    return env


def best_of(runs: int, measure: Callable[[], Measured]) -> tuple[Measured, list[Measured]]:
    """The run with the least wall time of `runs` runs, and all of them."""
    results = [measure() for _ in range(runs)]
    return min(results, key=lambda r: r.wall_s), results


def selftest() -> int:
    """Measure a command that holds memory in a child and a grandchild, and one that fails."""
    held_mib = 120
    grandchild = f"b=bytearray({held_mib}*1024*1024); import time; time.sleep(1)"
    child = (
        "import subprocess,sys,time;"
        f"p=subprocess.Popen([sys.executable,'-c',{grandchild!r}]);time.sleep(0.5);p.wait()"
    )
    with tempfile.TemporaryDirectory() as tmp:
        ok = run_measured([sys.executable, "-c", child], Path(tmp), os.environ)
        assert ok.returncode == 0, ok
        assert ok.wall_s >= 1.0, ok.wall_s
        assert ok.peak_rss_mib >= held_mib * 0.9, f"tree peak {ok.peak_rss_mib} misses the grandchild's {held_mib}"
        bad = run_measured([sys.executable, "-c", "import sys; print('out'); sys.exit(3)"], Path(tmp), os.environ)
        assert bad.returncode == 3 and bad.stdout.strip() == "out", bad
        src = Path(tmp) / "src"
        src.mkdir()
        (src / "a.txt").write_text("x")
        (src / "target").mkdir()
        copied = copy_tree(src, Path(tmp) / "dst", "[resources]\nembed_memory_mb = 64\n")
        assert (copied / "a.txt").exists() and not (copied / "target").exists()
        assert "embed_memory_mb = 64" in (copied / "basemind.toml").read_text()
        assert parse_env(["BASEMIND_X=1"]) == {"BASEMIND_X": "1"}
        try:
            parse_env(["PATH=/"])
        except SystemExit:
            pass
        else:
            raise AssertionError("a non-BASEMIND key must be refused")
        best, every = best_of(2, lambda: run_measured([sys.executable, "-c", "pass"], Path(tmp), os.environ))
        assert len(every) == 2 and best.wall_s == min(r.wall_s for r in every)
    peak = rusage_peak_mib(resource.getrusage(resource.RUSAGE_SELF))
    assert peak > 0
    print("measure_proc selftest ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--selftest", action="store_true", help="measure synthetic commands and check the numbers")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
