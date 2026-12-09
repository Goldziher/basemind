"""Fail when Cargo.lock breaks the salsa and ruff/ty lockstep.

Usage:
    python3 scripts/check_salsa_lockstep.py [path/to/Cargo.lock]

``ruff_db``, ``ty_module_resolver``, ``ty_python_semantic`` and ``ty_python_core`` build on one
``salsa::Database``, so the lock must hold exactly one version of ``salsa``, ``salsa-macros`` and
``salsa-macro-rules``, and every ``ruff_*`` and ``ty_*`` crate must be locked at the same version
(they are released together). Fails when either does not hold.
"""

from __future__ import annotations

import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SALSA_CRATES = ("salsa", "salsa-macros", "salsa-macro-rules")
LOCKSTEP_PREFIXES = ("ruff_", "ty_")


def locked_versions(lock: str) -> dict[str, set[str]]:
    """Each crate in the Cargo.lock text ``lock`` with every version it is locked at."""
    versions: dict[str, set[str]] = {}
    for package in tomllib.loads(lock)["package"]:
        versions.setdefault(package["name"], set()).add(package["version"])
    return versions


def problems(lock: str) -> list[str]:
    """Each way the Cargo.lock text ``lock`` breaks the salsa and ruff/ty lockstep."""
    versions = locked_versions(lock)
    found = []
    for crate in SALSA_CRATES:
        locked = sorted(versions.get(crate, ()))
        if not locked:
            found.append(f"{crate} is not in Cargo.lock")
        elif len(locked) > 1:
            found.append(
                f"{crate} is locked at {len(locked)} versions ({', '.join(locked)}); "
                "the ruff and ty crates need exactly one"
            )
    lockstep = sorted(
        {version for name, locked in versions.items() if name.startswith(LOCKSTEP_PREFIXES) for version in locked}
    )
    if len(lockstep) > 1:
        found.append(
            f"ruff_* and ty_* crates are locked at {len(lockstep)} versions ({', '.join(lockstep)}); "
            "they release in lockstep"
        )
    return found


def main(lock_path: Path = ROOT / "Cargo.lock") -> int:
    """Print every lockstep problem in the lock at ``lock_path`` and fail when there is one."""
    found = problems(lock_path.read_text(encoding="utf-8"))
    if not found:
        print("✓ Cargo.lock holds one salsa and one ruff/ty version")
        return 0
    print("error: Cargo.lock breaks the salsa and ruff/ty lockstep:", file=sys.stderr)
    for problem in found:
        print(f"  {problem}", file=sys.stderr)
    print("See the lockstep bump section of CONTRIBUTING.md.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])) if len(sys.argv) > 1 else main())
