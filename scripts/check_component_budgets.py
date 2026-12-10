#!/usr/bin/env python3
"""Fail a release whose component archive or payload is over its budget.

Reads `components/budgets.toml` and every `*.record.json` in a dist directory (what
`alef component package` writes), and checks each component `archive_mb` (the compressed archive)
and `payload_mb` (the executable the record's manifest names) against the budget for that component.
A record for a component with no budget is refused, so a new component cannot ship unbudgeted.

Usage: check_component_budgets.py <dist-dir> [--budgets components/budgets.toml]
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
import tomllib

MIB = 1024 * 1024


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=pathlib.Path, help="directory holding *.record.json files")
    parser.add_argument("--budgets", type=pathlib.Path, default=pathlib.Path("components/budgets.toml"))
    args = parser.parse_args()

    budgets = tomllib.loads(args.budgets.read_text())["budgets"]
    records = sorted(args.dist.glob("*.record.json"))
    if not records:
        print(f"no component records under {args.dist}", file=sys.stderr)
        return 1

    failures: list[str] = []
    checked = 0
    for record_path in records:
        record = json.loads(record_path.read_text())
        identity = record["manifest"]["identity"]
        name = identity["component"]
        target = identity["target"]
        budget = budgets.get(name)
        if budget is None:
            failures.append(f"{name} ({target}): no [budgets.{name}] entry")
            continue
        archive = pathlib.Path(str(record_path).removesuffix(".record.json"))
        archive_bytes = record.get("archive_size", archive.stat().st_size)
        payload_bytes = record["manifest"]["library"]["size"]
        checked += 1
        for label, actual, limit in (
            ("archive", archive_bytes, budget["archive_mb"]),
            ("payload", payload_bytes, budget["payload_mb"]),
        ):
            if actual > limit * MIB:
                failures.append(f"{name} ({target}): {label} is {actual / MIB:.1f} MiB, over the {limit} MiB budget")
        print(f"{name}\t{target}\t{archive_bytes / MIB:.1f} MiB archive\t{payload_bytes / MIB:.1f} MiB payload")

    if failures:
        print(f"\n{len(failures)} component size budget failure(s):", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1
    print(f"\n{checked} component artifact(s) within budget")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
