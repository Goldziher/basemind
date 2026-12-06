#!/usr/bin/env python3
"""Assert that the engine's default documentation lists only the facade.

`cargo doc -p basemind-engine` must expose `api`, `events` and `retrieval_wiring` (the supported
surface), and nothing else. Rebuild with `--features unstable-internals` and the internals must
return. Both directions are checked so a filtered listing cannot pass by examining nothing.

Run from the repository root. Used by the `docs.rs build` CI job.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

DOC = Path("target/doc/basemind_engine")
ENV = dict(os.environ)
ENV.setdefault("TSLP_OFFLINE", "1")
FACADE = {"api", "events", "retrieval_wiring"}
INTERNALS = {"store", "engine", "scanner", "git", "index"}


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

    full = render(["--features", "unstable-internals"])
    absent = INTERNALS - full
    if absent:
        print(f"unstable-internals did not restore the internals: {sorted(absent)}", file=sys.stderr)  # noqa: T201
        return 1

    print(f"facade only: {sorted(default)}; unstable-internals restores {len(full)} modules")  # noqa: T201
    return 0


if __name__ == "__main__":
    sys.exit(main())
