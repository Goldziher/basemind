"""Compare a harden run's scan, rescan, per-phase and git-history build times with the committed baselines.

Usage:
    python3 scripts/harden_baseline.py <results.ndjson> [--baselines FILE] [--machine LABEL]
        [--features SET] [--verbs verbs.ndjson] [--sweep concurrency.json] [--strict] [--gate-verbs]

`benchmarks/harden-baselines.json` keys its numbers by a machine label and the cargo features the
numbers were measured with. A run is compared only when a baseline exists for its machine label and
features: a different machine class (a CI runner against an Apple M4) or feature set times a different
thing, so it prints its measurements as a candidate baseline entry and passes. Each repository holds
`scan_ms`, `git_build_ms`, `rescan_ms` (the warm no-change rescan), one `phase.<name>.millis` per scan
phase, `peak_rss_mb` (peak resident set after both scans) and the user and system CPU of the cold scan and
the warm rescan (`scan_user_ms`, `scan_sys_ms`, `rescan_user_ms`, `rescan_sys_ms`); a baseline compares only the keys it lists, so an entry without the newer keys still works. A
repository is flagged when a value exceeds its baseline by more than `threshold_pct` and by more than the floor of its
unit (`min_abs_ms` for times, `min_abs_mb` for memory, 256 when omitted), the
second bound keeping a sub-second scan's timer granularity from reading as a regression. A
regression is printed (and annotated for GitHub Actions); the exit status is non-zero only with
`--strict`, because shared runners vary by more than the threshold run to run.

`--verbs` names the NDJSON the verb pass (`tests/harden/verbs.rs`) wrote: one record per run holding, per
golden query, its p50 and p95 in microseconds. A machine entry's `verbs` object keys them by repository
and case (`{"basemind": {"code_symbols:exact": {"p50_us": 900, "p95_us": 3000}}}`); a case is flagged when
a percentile exceeds its baseline by more than `verbs.threshold_pct` and `verbs.min_abs_us` of the file's
top-level `verbs` object (50 % and 2000 us when omitted), looser than the scan thresholds because a
millisecond call varies more run to run. Skipped and failed cases carry no timing and are not compared.

`--gate-verbs` (or `BASEMIND_HARDEN_VERBS_GATE=1`) makes the verb timings a gate: the exit status is
non-zero when a percentile exceeds its baseline by more than `verbs.gate_pct` (100 % when omitted) and
the same absolute floor, or when a golden or robustness case answered wrongly, whatever `--strict` says
about the scan times. The advisory threshold stays the warning; the gate tolerance is the looser bound a
nightly run fails on.

The machine label is `--machine`, else `BASEMIND_HARDEN_MACHINE`, else derived: `github-ubuntu-latest`
on a GitHub-hosted Linux x64 runner, `apple-m4` on an Apple M4.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import subprocess
import sys
from pathlib import Path

DEFAULT_BASELINES = Path(__file__).resolve().parents[1] / "benchmarks" / "harden-baselines.json"
LABELS = {
    "scan_ms": "scan",
    "git_build_ms": "git-history build",
    "rescan_ms": "warm rescan",
    "peak_rss_mb": "peak RSS",
    "scan_user_ms": "scan user CPU",
    "scan_sys_ms": "scan system CPU",
    "rescan_user_ms": "warm rescan user CPU",
    "rescan_sys_ms": "warm rescan system CPU",
}
CPU_KEYS = {
    ("scan_cpu", "user"): "scan_user_ms",
    ("scan_cpu", "sys"): "scan_sys_ms",
    ("rescan_cpu", "user"): "rescan_user_ms",
    ("rescan_cpu", "sys"): "rescan_sys_ms",
}
DEFAULT_MIN_ABS_MB = 256
BYTES_PER_MB = 1024 * 1024
PHASE_KEY = "phase.{name}.millis"


def detect_machine(env: dict[str, str]) -> str | None:
    """The machine label of this host, or None when it is not a known class."""
    if env.get("BASEMIND_HARDEN_MACHINE"):
        return env["BASEMIND_HARDEN_MACHINE"]
    if env.get("GITHUB_ACTIONS") == "true" and env.get("RUNNER_OS") == "Linux" and env.get("RUNNER_ARCH") == "X64":
        return "github-ubuntu-latest"
    if platform.system() == "Darwin":
        brand = subprocess.run(
            ["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True, check=False
        ).stdout
        if "Apple M4" in brand:
            return "apple-m4"
    return None


def measurements(results: Path) -> dict[str, dict[str, int]]:
    """Per repository, the last recorded times (ms), CPU (ms) and peak RSS (MB)."""
    found: dict[str, dict[str, int]] = {}
    for line in results.read_text().splitlines():
        if not line.strip():
            continue
        record = json.loads(line)
        entry = {"scan_ms": int(record["scan_elapsed_ms"])}
        history = record.get("git_history")
        if history:
            entry["git_build_ms"] = int(history["build_ms"])
        if record.get("rescan_elapsed_ms") is not None:
            entry["rescan_ms"] = int(record["rescan_elapsed_ms"])
        for phase in record.get("phases") or []:
            entry[PHASE_KEY.format(name=phase["phase"])] = int(phase["millis"])
        for (field, kind), key in CPU_KEYS.items():
            if record.get(field):
                entry[key] = round(float(record[field][kind]) * 1000)
        if record.get("peak_rss_bytes") is not None:
            entry["peak_rss_mb"] = round(int(record["peak_rss_bytes"]) / BYTES_PER_MB)
        found[record["repo_name"]] = entry
    return found


DEFAULT_VERB_THRESHOLD_PCT = 50
DEFAULT_VERB_MIN_ABS_US = 2000
DEFAULT_VERB_GATE_PCT = 100
VERB_PERCENTILES = ("p50_us", "p95_us")


def verb_measurements(results: Path) -> dict[str, dict[str, dict[str, int]]]:
    """Per repository and golden case, the last recorded p50 and p95 (us) of a case that ran."""
    found: dict[str, dict[str, dict[str, int]]] = {}
    for line in results.read_text().splitlines():
        if not line.strip():
            continue
        record = json.loads(line)
        cases = found.setdefault(record["repo_name"], {})
        for verb in record.get("verbs") or []:
            if verb.get("status") == "skipped" or not verb.get("calls"):
                continue
            cases[verb["label"]] = {key: int(verb[key]) for key in VERB_PERCENTILES}
    return found


def verb_regressions(
    measured: dict[str, dict[str, dict[str, int]]],
    baseline: dict[str, dict[str, dict[str, int]]],
    threshold_pct: float,
    min_abs_us: int,
) -> list[str]:
    """One line per case percentile that exceeds its baseline by the threshold and the absolute floor."""
    lines = []
    for repo, cases in sorted(measured.items()):
        for label, now in sorted(cases.items()):
            for key, base in sorted(baseline.get(repo, {}).get(label, {}).items()):
                if key not in now or base <= 0:
                    continue
                excess = now[key] - base
                if excess > min_abs_us and excess * 100 > base * threshold_pct:
                    lines.append(
                        f"{repo}: {label} {key[:-3]} {now[key]} us vs baseline {base} us "
                        f"(+{excess * 100 / base:.0f}%, limit {threshold_pct:g}%)"
                    )
    return lines


def verb_failures(results: Path) -> list[str]:
    """One line per golden case that answered wrongly, with the notes that say how."""
    lines = []
    for line in results.read_text().splitlines():
        if not line.strip():
            continue
        record = json.loads(line)
        for verb in record.get("verbs") or []:
            if verb.get("status") == "fail":
                lines.append(f"{record['repo_name']}: {verb['label']}: {'; '.join(verb.get('notes') or [])}")
    return lines


DEFAULT_SWEEP_THRESHOLD_PCT = 30


def sweep_measurements(result: Path) -> dict[str, float]:
    """The throughput of a concurrency sweep's `concurrency.json`: calls answered per second, when it recorded both."""
    record = json.loads(result.read_text())
    stats = record.get("stats") or {}
    seconds = stats.get("seconds")
    if not seconds or not stats.get("calls"):
        return {}
    return {"calls_per_s": round(stats["calls"] / seconds, 2)}


def sweep_regressions(measured: dict[str, float], baseline: dict[str, float], threshold_pct: float) -> list[str]:
    """One line per sweep metric that fell below its baseline by more than the threshold; absent entries are skipped."""
    lines = []
    for key, base in sorted(baseline.items()):
        if key not in measured or base <= 0:
            continue
        drop = (base - measured[key]) * 100 / base
        if drop > threshold_pct:
            lines.append(
                f"concurrency sweep: {key} {measured[key]:g} vs baseline {base:g} (-{drop:.0f}%, limit {threshold_pct:g}%)"
            )
    return lines


def label_of(key: str) -> str:
    """The words a regression line uses for a measurement key."""
    if key in LABELS:
        return LABELS[key]
    return f"phase {key.removeprefix('phase.').removesuffix('.millis')}"


def unit_of(key: str) -> str:
    """The unit a measurement key is in."""
    return "MB" if key.endswith("_mb") else "ms"


def regressions(
    measured: dict[str, dict[str, int]],
    baseline: dict[str, dict[str, int]],
    threshold_pct: float,
    min_abs_ms: int,
    min_abs_mb: int = DEFAULT_MIN_ABS_MB,
) -> list[str]:
    """One line per value that exceeds its baseline by more than the threshold and the absolute floor."""
    lines = []
    for repo, now in sorted(measured.items()):
        for key, base in sorted(baseline.get(repo, {}).items()):
            if key not in now or base <= 0:
                continue
            excess = now[key] - base
            floor = min_abs_mb if unit_of(key) == "MB" else min_abs_ms
            if excess > floor and excess * 100 > base * threshold_pct:
                lines.append(
                    f"{repo}: {label_of(key)} {now[key]} {unit_of(key)} vs baseline {base} {unit_of(key)} "
                    f"(+{excess * 100 / base:.0f}%, limit {threshold_pct:g}%)"
                )
    return lines


def candidate(machine: str, features: str, measured: dict[str, dict[str, int]]) -> str:
    """A baseline entry for `machine` holding this run's numbers, ready to paste into the file."""
    repos = dict(sorted(measured.items()))
    return json.dumps({machine: {"features": features, "repos": repos}}, indent=2)


def main(argv: list[str]) -> int:
    """Compare the results named in `argv`; return the exit status."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("results", type=Path)
    parser.add_argument("--baselines", type=Path, default=DEFAULT_BASELINES)
    parser.add_argument("--machine")
    parser.add_argument("--verbs", type=Path, help="NDJSON written by the verb pass (tests/harden/verbs.rs)")
    parser.add_argument("--sweep", type=Path, help="concurrency.json written by scripts/hardening/concurrency_sweep.py")
    parser.add_argument("--features", default=os.environ.get("BASEMIND_HARDEN_FEATURES", "full"))
    parser.add_argument(
        "--strict", action="store_true", default=bool(os.environ.get("BASEMIND_HARDEN_BASELINE_STRICT"))
    )
    parser.add_argument("--gate-verbs", action="store_true", default=bool(os.environ.get("BASEMIND_HARDEN_VERBS_GATE")))
    args = parser.parse_args(argv)

    measured = measurements(args.results)
    if not measured:
        print(f"error: {args.results} holds no result", file=sys.stderr)
        return 2
    baselines = json.loads(args.baselines.read_text())
    machine = args.machine or detect_machine(dict(os.environ))
    entry = baselines["machines"].get(machine) if machine else None
    if entry is None or entry["features"] != args.features:
        label = machine or "unknown-machine"
        print(
            f"baseline: none for machine {label!r} with features {args.features!r}; not compared. "
            "Candidate entry for benchmarks/harden-baselines.json:"
        )
        print(candidate(label, args.features, measured))
        if args.verbs:
            print(json.dumps({"verbs": verb_measurements(args.verbs)}, indent=2))
        if args.sweep:
            print(json.dumps({"sweeps": {"concurrency": sweep_measurements(args.sweep)}}, indent=2))
        return 0

    found = regressions(
        measured,
        entry["repos"],
        baselines["threshold_pct"],
        baselines["min_abs_ms"],
        baselines.get("min_abs_mb", DEFAULT_MIN_ABS_MB),
    )
    compared = sum(1 for repo in measured if repo in entry["repos"])
    print(f"baseline: {machine}, features {args.features!r}, {compared} of {len(measured)} repositories compared")
    gated: list[str] = []
    if args.verbs:
        verbs = baselines.get("verbs", {})
        measured_verbs = verb_measurements(args.verbs)
        min_abs_us = verbs.get("min_abs_us", DEFAULT_VERB_MIN_ABS_US)
        found += verb_regressions(
            measured_verbs,
            entry.get("verbs", {}),
            verbs.get("threshold_pct", DEFAULT_VERB_THRESHOLD_PCT),
            min_abs_us,
        )
        if args.gate_verbs:
            gated += verb_regressions(
                measured_verbs, entry.get("verbs", {}), verbs.get("gate_pct", DEFAULT_VERB_GATE_PCT), min_abs_us
            )
        failures = verb_failures(args.verbs)
        for line in failures:
            print(f"VERB FAILURE {line}")
        if args.gate_verbs:
            gated += failures
    if args.sweep:
        sweeps = baselines.get("sweeps", {})
        found += sweep_regressions(
            sweep_measurements(args.sweep),
            entry.get("sweeps", {}).get("concurrency", {}),
            sweeps.get("threshold_pct", DEFAULT_SWEEP_THRESHOLD_PCT),
        )
    for line in found:
        print(f"REGRESSION {line}")
        print(f"::warning title=harden baseline::{line}")
    for line in gated:
        print(f"::error title=harden verb gate::{line}")
    return 1 if (found and args.strict) or gated else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
