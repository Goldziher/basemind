"""Fail when the oxc crates do not move as one set.

Usage:
    python3 scripts/check_oxc_lockstep.py [path/to/Cargo.lock [path/to/Cargo.toml]]

The ``oxc_*`` parser, AST and semantic crates are released together and their APIs change between
0.x minors, so ``Cargo.lock`` must hold every one of them at one version, and the engine's
``Cargo.toml`` must require each of them with the same version requirement. ``oxc_index`` and
``oxc_resolver`` version on their own and are exempt. Fails when either does not hold.
"""

from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENGINE_MANIFEST = ROOT / "crates/basemind-engine/Cargo.toml"
INDEPENDENT = frozenset({"oxc_index", "oxc_resolver", "oxc_resolver_napi", "oxc_sourcemap"})
PREFIX = "oxc_"
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")


def is_lockstep(name: str) -> bool:
    """Whether the crate ``name`` is an oxc crate released with the rest of the set."""
    return name.startswith(PREFIX) and name not in INDEPENDENT


def locked_versions(lock: str) -> dict[str, set[str]]:
    """Each lockstep oxc crate in the Cargo.lock text ``lock`` with every version it is locked at."""
    versions: dict[str, set[str]] = {}
    for package in tomllib.loads(lock)["package"]:
        if is_lockstep(package["name"]):
            versions.setdefault(package["name"], set()).add(package["version"])
    return versions


def requirements(manifest: str) -> dict[str, str]:
    """Each lockstep oxc crate the Cargo.toml text ``manifest`` requires, with its version requirement."""
    required: dict[str, str] = {}
    document = tomllib.loads(manifest)
    for table in DEPENDENCY_TABLES:
        for name, spec in document.get(table, {}).items():
            if is_lockstep(name):
                required[name] = spec if isinstance(spec, str) else str(spec.get("version", ""))
    return required


def problems(lock: str, manifest: str) -> list[str]:
    """Each way the Cargo.lock text ``lock`` and Cargo.toml text ``manifest`` break the oxc lockstep."""
    versions = locked_versions(lock)
    found = []
    if not versions:
        found.append("no oxc crate is in Cargo.lock")
    for name, locked in sorted(versions.items()):
        if len(locked) > 1:
            found.append(f"{name} is locked at {len(locked)} versions ({', '.join(sorted(locked))})")
    distinct = sorted({version for locked in versions.values() for version in locked})
    if len(distinct) > 1:
        found.append(
            f"oxc crates are locked at {len(distinct)} versions ({', '.join(distinct)}); they release in lockstep"
        )
    required = requirements(manifest)
    if not required:
        found.append("no oxc crate is required by the engine Cargo.toml")
    spec_set = sorted(set(required.values()))
    if len(spec_set) > 1:
        detail = ", ".join(f"{name} {spec}" for name, spec in sorted(required.items()))
        found.append(f"oxc crates are required with {len(spec_set)} different version requirements ({detail})")
    for name, spec in sorted(required.items()):
        if not re.fullmatch(r"\d+\.\d+\.\d+", spec):
            found.append(f"{name} requirement {spec!r} is not a bare caret requirement")
    return found


def main(lock_path: Path = ROOT / "Cargo.lock", manifest_path: Path = ENGINE_MANIFEST) -> int:
    """Print every oxc lockstep problem in the lock and manifest and fail when there is one."""
    found = problems(lock_path.read_text(encoding="utf-8"), manifest_path.read_text(encoding="utf-8"))
    if not found:
        print("✓ the oxc crates are locked and required at one version")
        return 0
    print("error: the oxc crates break their lockstep:", file=sys.stderr)
    for problem in found:
        print(f"  {problem}", file=sys.stderr)
    print("See the oxc bump section of CONTRIBUTING.md.", file=sys.stderr)
    return 1


if __name__ == "__main__":
    args = [Path(arg) for arg in sys.argv[1:3]]
    sys.exit(main(*args))
