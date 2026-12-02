#!/usr/bin/env python3
"""Render one CI leg's hardening results as a markdown table (rule, value, threshold, verdict).

Reads what the other scripts leave in their `--out` directories: the selftest logs, `sweep.json`,
the soak verdict JSON written by `analyze.py --json`, and `leaks.json`. A missing input is a
`not run` row, never a silent omission. Appends to `$GITHUB_STEP_SUMMARY` when it is set.

Usage:
    ci_summary.py --title "ubuntu-latest / full" --reports DIR [--leaks-skipped REASON]
    ci_summary.py --title "llvm-project" --reports DIR --monorepo
    ci_summary.py --title "ubuntu-latest / full" --reports DIR --scan-results results.ndjson

`--scan-results` adds, per repository of a `tests/harden.rs` results file, a table of the cold scan's
phases (wall time, share of the scan, peak bytes) and a row for the warm no-change rescan.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from pathlib import Path
from typing import Any

Row = tuple[str, str, str, str]


def cell(text: object) -> str:
    return str(text).replace("|", "/").replace("\n", " ")


def verdict(ok: bool | None) -> str:
    return "not run" if ok is None else "pass" if ok else "**FAIL**"


def read_json(path: Path) -> Any:  # noqa: ANN401 - parsed JSON
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None


SELFTESTS = (
    ("selftest: analyze.py rules fire", "selftest.log"),
    ("selftest: sweep matchers read the shipped shapes", "selftest-sweep.log"),
)


def selftest_row(reports: Path, label: str, log_name: str) -> Row:
    try:
        text = (reports / log_name).read_text(encoding="utf-8")
    except OSError:
        return (label, "-", "every case as expected", verdict(None))
    m = re.search(r"(\d+)/(\d+) cases behaved as expected", text)
    if not m:
        return (label, "no tally in the log", "every case as expected", verdict(False))
    good, total = int(m.group(1)), int(m.group(2))
    return (label, f"{good}/{total} cases", f"{total}/{total}", verdict(good == total))


def selftest_rows(reports: Path) -> list[Row]:
    return [selftest_row(reports, label, log_name) for label, log_name in SELFTESTS]


def sweep_rows(reports: Path) -> list[Row]:
    data = read_json(reports / "sweep" / "sweep.json")
    if data is None:
        return [("functional sweep", "-", "0 failures", verdict(None))]
    value = f"{data['passed']}/{data['checks']} passed, {data['skipped']} skipped, {len(data['failed'])} failed"
    rows = [("functional sweep", value, "0 failures, every tool called", verdict(data["pass"]))]
    rows += [("sweep failure", f[:200], "-", "**FAIL**") for f in data["failed"][:10]]
    if data.get("uncovered"):
        rows.append(("sweep: tools not exercised", ", ".join(data["uncovered"]), "none", "**FAIL**"))
    return rows


def soak_rows(reports: Path) -> list[Row]:
    data = read_json(reports / "soak" / "verdict.json")
    if data is None:
        return [("soak (analyze.py)", "-", "every rule passes", verdict(None))]
    rows = []
    for r in data["rules"]:
        value = r.get("value") or r["detail"][:160]
        cell_verdict = "waived" if r["passed"] and r.get("waived") else verdict(r["passed"])
        rows.append((f"soak {r['name']}", value, r.get("threshold") or "-", cell_verdict))
    return rows


def monorepo_rows(reports: Path) -> list[Row]:
    """The large-monorepo soak's rows: its selftest and the rules analyze_monorepo.py judged."""
    rows = [selftest_row(reports, "selftest: monorepo soak", "selftest-monorepo.log")]
    data = read_json(reports / "monorepo" / "verdict.json")
    if data is None:
        return [*rows, ("large-monorepo soak (analyze_monorepo.py)", "-", "every rule passes", verdict(None))]
    for r in data["rules"]:
        value = r.get("value") or r["detail"][:160]
        cell_verdict = "not measured" if r["passed"] and r.get("unmeasured") else verdict(r["passed"])
        rows.append((f"monorepo {r['name']}", value, r.get("threshold") or "-", cell_verdict))
    return rows


def leak_rows(reports: Path, skipped: str | None) -> list[Row]:
    if skipped:
        return [("one-shot leak check", f"skipped: {skipped}", "0 definite leaks", "skipped")]
    data = read_json(reports / "leaks" / "leaks.json")
    if data is None:
        return [("one-shot leak check", "-", "0 definite leaks", verdict(None))]
    rows = []
    threshold = "0 definite leaks" if data["tool"] == "valgrind" else "0 leaks"
    for r in data["runs"]:
        reasons = r.get("reasons", [])
        value = f"{r['leaks']} leaks, {r['bytes']} bytes" if r["inspected"] else "checker could not inspect"
        if reasons:
            value += "; " + "; ".join(reasons)
        rows.append((f"leaks ({data['tool']}) {r['label']}", value, threshold, verdict(not reasons)))
    return rows


def human_bytes(count: int) -> str:
    """A byte count in the largest binary unit that keeps it at or above 1; `-` when unread (0)."""
    if count <= 0:
        return "-"
    value = float(count)
    for unit in ("B", "KiB", "MiB", "GiB"):
        if value < 1024 or unit == "GiB":
            return f"{value:.0f} {unit}" if unit == "B" else f"{value:.1f} {unit}"
        value /= 1024
    return f"{value:.1f} GiB"


def scan_timing_lines(results: Path) -> list[str]:
    """Markdown tables of each repository's per-phase scan time and warm rescan, from a results file.

    A missing or empty file yields no lines: the harness may not have run on this leg.
    """
    try:
        text = results.read_text(encoding="utf-8")
    except OSError:
        return []
    lines: list[str] = []
    for raw in text.splitlines():
        if not raw.strip():
            continue
        try:
            record = json.loads(raw)
        except json.JSONDecodeError:
            continue
        phases = record.get("phases") or []
        scan_ms = int(record.get("scan_elapsed_ms") or 0)
        rescan_ms = record.get("rescan_elapsed_ms")
        if not phases and rescan_ms is None:
            continue
        lines += [
            f"### Scan timing: {cell(record.get('repo_name', '?'))}",
            "",
            "| phase | wall | share of scan | peak |",
        ]
        lines.append("|---|---|---|---|")
        for ph in phases:
            share = f"{100 * ph['millis'] / scan_ms:.0f}%" if scan_ms else "-"
            lines.append(
                f"| {cell(ph['phase'])} | {ph['millis']} ms | {share} | {human_bytes(int(ph['peak_bytes']))} |"
            )
        lines.append(
            f"| **scan total** | {scan_ms} ms | 100% | {human_bytes(int(record.get('peak_rss_bytes') or 0))} |"
        )
        if rescan_ms is not None:
            lines.append(f"| **warm rescan** (nothing changed) | {rescan_ms} ms | - | - |")
        cpu = record.get("scan_cpu")
        if cpu:
            lines += ["", f"CPU of the cold scan: user {cpu['user']:.1f} s, sys {cpu['sys']:.1f} s."]
        lines.append("")
    return lines


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--title", required=True)
    ap.add_argument("--reports", type=Path, required=True)
    ap.add_argument("--leaks-skipped", help="why the leak check did not run on this leg")
    ap.add_argument("--monorepo", action="store_true", help="summarize the large-monorepo soak instead of a leg")
    ap.add_argument("--scan-results", type=Path, help="a tests/harden.rs results.ndjson to tabulate scan phases from")
    args = ap.parse_args()
    if args.monorepo:
        rows = monorepo_rows(args.reports)
    else:
        rows = selftest_rows(args.reports) + sweep_rows(args.reports) + soak_rows(args.reports)
        rows += leak_rows(args.reports, args.leaks_skipped)
    lines = [f"## Hardening: {args.title}", "", "| rule | value | threshold | verdict |", "|---|---|---|---|"]
    lines += [f"| {cell(a)} | {cell(b)} | {cell(c)} | {d} |" for a, b, c, d in rows]
    if args.scan_results:
        lines += ["", *scan_timing_lines(args.scan_results)]
    text = "\n".join(lines) + "\n\n"
    sys.stdout.write(text)
    target = os.environ.get("GITHUB_STEP_SUMMARY")
    if target:
        with Path(target).open("a", encoding="utf-8") as fh:
            fh.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
