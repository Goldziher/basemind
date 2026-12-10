#!/usr/bin/env python3
"""Write one CycloneDX SBOM per packaged component archive.

Reads every `*.record.json` under a dist directory (what `alef component package` writes) and the
root `Cargo.lock`, and writes `<archive>.cdx.json` beside a copy of each manifest: the component as
the metadata subject, every locked package as a library with a `pkg:cargo/` purl. The graph is the
whole workspace lockfile, which over-approximates one component's dependencies; over-inclusion is
safe for an SBOM and keeps the file independent of the build host.

Usage: component_sbom.py <dist-dir> <out-dir> [--lock Cargo.lock]
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys
import tomllib


def purl(name: str, version: str) -> str:
    return f"pkg:cargo/{name}@{version}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=pathlib.Path, help="directory holding *.record.json files")
    parser.add_argument("out", type=pathlib.Path, help="directory to write *.cdx.json into")
    parser.add_argument("--lock", type=pathlib.Path, default=pathlib.Path("Cargo.lock"))
    args = parser.parse_args()

    lock = tomllib.loads(args.lock.read_text())["package"]
    libraries = sorted(
        (
            {
                "type": "library",
                "name": package["name"],
                "version": package["version"],
                "purl": purl(package["name"], package["version"]),
            }
            for package in lock
            if package.get("source")  # a workspace member is the subject, not a dependency
        ),
        key=lambda component: (component["name"], component["version"]),
    )
    args.out.mkdir(parents=True, exist_ok=True)
    records = sorted(args.dist.glob("*.record.json"))
    if not records:
        print(f"no component records under {args.dist}", file=sys.stderr)
        return 1
    for record_path in records:
        record = json.loads(record_path.read_text())
        identity = record["manifest"]["identity"]
        subject = {
            "type": "application",
            "name": identity["component"],
            "version": identity["version"],
            "purl": purl(identity["component"], identity["version"]),
            "properties": [
                {"name": "basemind:target", "value": identity["target"]},
                {"name": "basemind:contract_hash", "value": identity["contract_hash"]},
            ],
        }
        bom = {
            "bomFormat": "CycloneDX",
            "specVersion": "1.5",
            "version": 1,
            "metadata": {
                "component": subject,
                "tools": {"components": [{"type": "application", "name": "scripts/component_sbom.py"}]},
            },
            "components": libraries,
        }
        target = args.out / (record_path.name.removesuffix(".record.json") + ".cdx.json")
        target.write_text(json.dumps(bom, indent=2, sort_keys=True) + "\n")
        print(f"{target} ({len(libraries)} libraries)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
