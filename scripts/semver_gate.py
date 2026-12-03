"""Sort the breaks a cargo-semver-checks report lists into allowed and unallowed.

Usage:
    python3 scripts/semver_gate.py REPORT [--allowlist FILE] [--enforce]

REPORT is the text ``cargo semver-checks`` printed. A break is the lint that found it and the item
it names, written ``<lint> <item>`` (``function_missing function basemind_engine::scan``). The
allowlist holds one such line per intentional break, with ``#`` comments saying where the changelog
lists it. The script prints every break it finds and exits 1 only with ``--enforce`` and a break
the allowlist does not hold, so the check can run report-only until the public surface is the
facade, then block. It exits 2 when the report or allowlist cannot be read or the report names a
failure with no item the parser recognises, so a format change cannot pass as zero breaks.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

FAILURE = re.compile(r"^--- failure (?P<lint>\w+):")
FAILURE_LINE = re.compile(r"^--- failure ", re.MULTILINE)
FAILED_IN = re.compile(r"^Failed in:\s*$")
ITEM = re.compile(r"^\s+(?P<head>\S.*?)(?:,? (?:previously )?in (?:file )?\S+:\d+.*|, previously.*)?$")


def parse_breaks(report: str) -> list[str]:
    """Return the ``<lint> <item>`` keys a report lists, in order, one per failing item.

    The key is the lint and the item only: the location cargo-semver-checks appends (a temp path and
    a line number) is dropped so an allowlist entry keeps matching across runs.
    """
    breaks: list[str] = []
    lint: str | None = None
    listing = False
    for line in report.splitlines():
        if failure := FAILURE.match(line):
            lint, listing = failure["lint"], False
            continue
        if FAILED_IN.match(line):
            listing = True
            continue
        if not listing or lint is None:
            continue
        if item := ITEM.match(line):
            breaks.append(f"{lint} {item['head']}")
        else:
            listing = False
    return breaks


def parse_allowlist(text: str) -> set[str]:
    """Return the keys an allowlist holds: its non-blank lines that are not comments."""
    stripped = (line.strip() for line in text.splitlines())
    return {line for line in stripped if line and not line.startswith("#")}


def unallowed(breaks: list[str], allowed: set[str]) -> list[str]:
    """Return the breaks, in order, that the allowlist does not hold."""
    return [key for key in breaks if key not in allowed]


def main(argv: list[str]) -> int:
    """Print the breaks a report lists and exit 1 when ``--enforce`` meets an unallowed one."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("report", type=Path)
    parser.add_argument("--allowlist", type=Path)
    parser.add_argument("--enforce", action="store_true")
    args = parser.parse_args(argv)

    try:
        report = args.report.read_text(encoding="utf-8")
        allowed = parse_allowlist(args.allowlist.read_text(encoding="utf-8")) if args.allowlist else set()
    except OSError as error:
        print(f"semver gate: cannot read {error.filename}: {error.strerror}", file=sys.stderr)
        return 2
    breaks = parse_breaks(report)
    if not breaks and FAILURE_LINE.search(report):
        print("semver gate: the report names a failure but no failing item: its format changed", file=sys.stderr)
        return 2
    blocking = unallowed(breaks, allowed)
    for key in breaks:
        print(f"{'allowed' if key in allowed else 'BREAK  '} {key}")
    print(f"{len(breaks)} break(s), {len(breaks) - len(blocking)} allowed, {len(blocking)} not allowed")
    return 1 if args.enforce and blocking else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
