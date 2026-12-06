#!/usr/bin/env python3
"""Assert that the engine's default documentation lists only the facade.

`cargo doc -p basemind-engine` must expose `api`, `events` and `retrieval_wiring` (the supported
surface), and nothing else. Rebuild with `--features unstable-internals` and every module declared
through `internal_module!` in `lib.rs` must return: the set is parsed from the source rather than
sampled, so a module left crate-private fails here. Both directions are checked so a filtered
listing cannot pass by examining nothing.

Run from the repository root. Used by the `docs.rs build` CI job.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

DOC = Path("target/doc/basemind_engine")
SOURCE = Path("crates/basemind-engine/src/lib.rs")
ENV = dict(os.environ)
ENV.setdefault("TSLP_OFFLINE", "1")
FACADE = {"api", "events", "retrieval_wiring"}

INVOCATION = re.compile(r"internal_module!\((.*?)\);", re.DOTALL)
MODULE = re.compile(r"pub mod (\w+);")
INNER_CFG = re.compile(r"^#!\[cfg\(", re.MULTILINE)
SRC = Path("crates/basemind-engine/src")


def gated_on_disk(name: str) -> bool:
    """True when the module's own file is compiled out by an inner `#![cfg(...)]`."""
    for candidate in (SRC / f"{name}.rs", SRC / name / "mod.rs"):
        if candidate.is_file():
            return bool(INNER_CFG.search(candidate.read_text()))
    return False


def declared_internals() -> set[str]:
    """Every module wrapped in `internal_module!` that this build compiles.

    A block carrying a `#[cfg(...)]`, or a module file carrying an inner `#![cfg(...)]`, names a
    module behind another feature; this script builds the default features plus
    `unstable-internals`, so those are not expected in `full`.
    """
    source = SOURCE.read_text()
    names: set[str] = set()
    for block in INVOCATION.findall(source):
        if "#[cfg(" in block:
            continue
        names.update(MODULE.findall(block))
    return {name for name in names if not gated_on_disk(name)}


def render(features: list[str]) -> set[str]:
    shutil.rmtree(DOC, ignore_errors=True)
    command = ["cargo", "doc", "--no-deps", "--package", "basemind-engine", *features]
    subprocess.run(command, check=True, env=ENV)
    sidebar = (DOC / "sidebar-items.js").read_text()
    items = json.loads(sidebar.split("=", 1)[1].strip().rstrip(";"))
    return set(items.get("mod", []))


def main() -> int:
    default = render([])
    extra = default - FACADE
    missing = FACADE - default
    if extra:
        print(f"internal modules leaked into the default docs: {sorted(extra)}", file=sys.stderr)  # noqa: T201
        return 1
    if missing:
        print(f"facade modules missing from the default docs: {sorted(missing)}", file=sys.stderr)  # noqa: T201
        return 1

    declared = declared_internals()
    if not declared:
        print(f"no internal_module! declarations found in {SOURCE}", file=sys.stderr)  # noqa: T201
        return 1

    full = render(["--features", "unstable-internals"])
    absent = declared - full
    if absent:
        print(f"unstable-internals did not restore declared internals: {sorted(absent)}", file=sys.stderr)  # noqa: T201
        return 1
    dropped = default - full
    if dropped:
        print(f"the default docs name modules the feature build omits: {sorted(dropped)}", file=sys.stderr)  # noqa: T201
        return 1

    print(f"facade only: {sorted(default)}; unstable-internals restores {len(full)} modules")  # noqa: T201
    return 0


if __name__ == "__main__":
    sys.exit(main())
