#!/usr/bin/env python3
"""Prove soak.py's catch-up exemption covers busy answers only.

A whole-tree `index_rescan` answered `busy` during catch-up is recorded as not expected to succeed;
any other tool error there stays an unexpected failure for analyze.py's R9b.

Usage:
    selftest_soak_call.py
"""

from __future__ import annotations

import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import ToolResult  # noqa: E402
from soak import Workload  # noqa: E402


class _Sink:
    def __init__(self) -> None:
        self.records: list[dict[str, Any]] = []

    def write(self, record: dict[str, Any]) -> None:
        self.records.append(record)


class _Args:
    call_timeout = 1.0


class _Session:
    name = "main-1"

    def __init__(self, result: ToolResult) -> None:
        self.result = result

    def call(self, tool: str, args: dict[str, Any], timeout: float) -> ToolResult:  # noqa: ARG002
        return self.result


def recorded_expect_ok(text: str) -> bool:
    workload = object.__new__(Workload)
    workload.sink = _Sink()
    workload.args = _Args()
    workload.skipped = set()
    workload.catching_up = True
    workload.call(_Session(ToolResult(True, text, None, 0.0)), "index_rescan", {})  # type: ignore[arg-type]
    return workload.sink.records[-1]["expect_ok"]


def main() -> int:
    failures = []
    if recorded_expect_ok("rescan_busy: a scan is running"):
        failures.append("a busy whole-tree rescan during catch-up must not be expected to succeed")
    if not recorded_expect_ok("scan failed: disk full"):
        failures.append("a non-busy whole-tree rescan error during catch-up must stay unexpected")
    for failure in failures:
        print(f"FAIL: {failure}")
    print("selftest_soak_call: " + ("FAIL" if failures else "PASS"))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
