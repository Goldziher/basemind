#!/usr/bin/env python3
"""rust-analyzer deep mode on a Rust repository: peak RSS during initial indexing and the resident
helper's RSS after the first query, reported apart (#842).

The two answer different questions, so they are never merged:

- initial indexing: a cold `basemind scan` with `[code_intel] rust_resolver = "rust-analyzer"`. The
  peak resident set of the whole process tree (basemind plus the `resolver-rust` helper and every
  child) is sampled while it runs, with the peak per executable beside it, and the wall time.
- resident: the daemon is started on the indexed copy, one Rust file is re-indexed so the helper
  answers a lookup, and after `--rest` seconds the resident set of the helper (and of the daemon and
  of the whole tree) is read. Reported as `null` when no helper process is found, which says the
  deep mode was not active (feature not built, or the toolchain is missing).

The repository is copied per run (without `.git` and `target`), so it is never written. The helper
needs `cargo` and the sysroot sources on PATH. Exit 0 when both bars hold (`--max-seconds` 30 for the
scan, `--max-resident-mb` 1024 for the helper), 1 when one fails, 2 when the helper never appeared.
`measure_ra_deep.sh` measures the helper alone through the conformance driver.

Usage:
    measure_ra_deep_rss.py --binary target/release/basemind --repo PATH [--rest 20] [--out FILE]
    measure_ra_deep_rss.py --selftest
"""

from __future__ import annotations

import argparse
import json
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
from measure_proc import copy_tree, run_measured  # noqa: E402

CONFIG = '[code_intel]\nrust_resolver = "rust-analyzer"\n'
HELPER_MARK = "resolver-rust"


def is_helper(argv: list[str]) -> bool:
    return bool(argv) and HELPER_MARK in Path(argv[0]).name


def resident_report(root: Path) -> dict[str, float | None]:
    """RSS in MiB of the helper, the daemon and the whole tree of the run rooted at `root`."""
    helper = daemon = 0.0
    total = 0.0
    found_helper = False
    for pid, argv in owned_processes(root).items():
        info = sample_pid(pid)
        if info is None:
            continue
        mib = info.rss / MIB
        total += mib
        if is_helper(argv):
            found_helper = True
            helper += mib
        elif role_of(argv) == "daemon":
            daemon += mib
    return {
        "helper_rss_mib": round(helper, 1) if found_helper else None,
        "daemon_rss_mib": round(daemon, 1),
        "tree_rss_mib": round(total, 1),
    }


def verdict(scan_s: float, helper_mib: float | None, max_seconds: float, max_resident_mb: float) -> int:
    if helper_mib is None:
        return 2
    return 0 if scan_s <= max_seconds and helper_mib <= max_resident_mb else 1


def run(args: argparse.Namespace) -> int:
    iso = Isolation("ra-deep")
    try:
        env = iso.env()
        work = copy_tree(args.repo, iso.root / "repo", CONFIG)
        scan = run_measured([str(args.binary), "scan", "--root", str(work)], work, env, timeout=args.timeout)
        if scan.returncode != 0:
            print(f"scan exited {scan.returncode}: {scan.stderr[-400:]}", file=sys.stderr)
            return 2
        ensure = run_cli(args.binary, ["daemon", "ensure", "--root", str(work)], work, env, timeout=300)
        if ensure.returncode != 0:
            print(f"daemon ensure failed: {ensure.stderr[-400:]}", file=sys.stderr)
            return 2
        target = next(iter(sorted(work.rglob("*.rs"))), None)
        if target is not None:
            with target.open("a") as handle:
                handle.write("\n")
            run_cli(args.binary, ["rescan", "--root", str(work), str(target.relative_to(work))], work, env, 600)
        time.sleep(args.rest)
        resident = resident_report(iso.root)
        report = {
            "bench": "ra_deep_rss",
            "initial_indexing": {
                "wall_s": round(scan.wall_s, 1),
                "peak_tree_rss_mib": round(scan.peak_rss_mib, 1),
                "peak_rss_by_executable_mib": {k: round(v, 1) for k, v in scan.peak_rss_by_argv0_mib.items()},
            },
            "resident_after_first_query": {**resident, "rest_s": args.rest},
            "bars": {"max_seconds": args.max_seconds, "max_resident_mb": args.max_resident_mb},
        }
        code = verdict(scan.wall_s, resident["helper_rss_mib"], args.max_seconds, args.max_resident_mb)
        report["pass"] = code == 0
        text = json.dumps(report, indent=2)
        print(text)
        if args.out:
            args.out.write_text(text + "\n")
        return code
    finally:
        terminate_owned(iso.root)
        iso.cleanup()


def selftest() -> int:
    assert is_helper(["/x/basemind-component-resolver-rust"]) and not is_helper(["/x/basemind", "scan"])
    assert not is_helper([])
    assert verdict(10, 500, 30, 1024) == 0
    assert verdict(31, 500, 30, 1024) == 1
    assert verdict(10, 2000, 30, 1024) == 1
    assert verdict(10, None, 30, 1024) == 2
    empty = resident_report(Path("/nonexistent-root-for-selftest"))
    assert empty == {"helper_rss_mib": None, "daemon_rss_mib": 0.0, "tree_rss_mib": 0.0}, empty
    print("measure_ra_deep_rss selftest ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path)
    ap.add_argument("--repo", type=Path, help="a Cargo workspace, e.g. ripgrep (read only; copied)")
    ap.add_argument("--rest", type=float, default=20.0, help="seconds between the first query and the resident reading")
    ap.add_argument("--timeout", type=float, default=3600.0, help="seconds the scan may take")
    ap.add_argument("--max-seconds", type=float, default=30.0)
    ap.add_argument("--max-resident-mb", type=float, default=1024.0)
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
