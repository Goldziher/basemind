#!/usr/bin/env python3
"""Regenerate crates/basemind-engine/src/grammar_pins.json from the language pack's release manifest.

Run it when the `tree-sitter-language-pack` version in Cargo.lock changes (the
`the_embedded_table_is_for_the_locked_pack_version` test fails until it is), and in the release
workflow before building. It needs network access to the pack's GitHub release.

    scripts/gen_grammar_pins.py            # rewrite the table for the locked version
    scripts/gen_grammar_pins.py --check    # exit 1 when the table differs from the release manifest
    scripts/gen_grammar_pins.py --manifest parsers.json   # read a local manifest instead
"""

import argparse
import json
import re
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PINS = ROOT / "crates/basemind-engine/src/grammar_pins.json"
LOCK = ROOT / "Cargo.lock"
MANIFEST_URL = "https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v{version}/parsers.json"
SHA256 = re.compile(r"[0-9a-f]{64}")
TIMEOUT_SECONDS = 60


def locked_pack_version() -> str:
    """The `tree-sitter-language-pack` version Cargo.lock resolves."""
    match = re.search(r'name = "tree-sitter-language-pack"\nversion = "([^"]+)"', LOCK.read_text())
    if not match:
        sys.exit("Cargo.lock does not lock tree-sitter-language-pack")
    return match.group(1)


def load_manifest(version: str, local: str | None) -> dict:
    """The pack's `parsers.json`, from `local` or the release of `version`."""
    if local:
        return json.loads(Path(local).read_text())
    with urllib.request.urlopen(MANIFEST_URL.format(version=version), timeout=TIMEOUT_SECONDS) as response:  # noqa: S310
        return json.load(response)


def build_table(version: str, manifest: dict) -> dict:
    """The pin table for `version`: platform key to the bundle's SHA-256."""
    if manifest.get("version") != version:
        sys.exit(f"manifest is for {manifest.get('version')!r}, expected {version!r}")
    bundles = {}
    for platform, bundle in sorted(manifest["platforms"].items()):
        digest = bundle["sha256"].lower()
        if not SHA256.fullmatch(digest):
            sys.exit(f"manifest hash for {platform} is not a SHA-256 hex digest: {digest!r}")
        bundles[platform] = digest
    return {"pack_version": version, "bundles": bundles}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="fail instead of writing when the table is stale")
    parser.add_argument("--manifest", help="read this local parsers.json instead of fetching the release's")
    args = parser.parse_args()

    version = locked_pack_version()
    rendered = json.dumps(build_table(version, load_manifest(version, args.manifest)), indent=2) + "\n"
    if args.check:
        if PINS.read_text() != rendered:
            print(f"{PINS.relative_to(ROOT)} is stale for tree-sitter-language-pack {version}", file=sys.stderr)
            return 1
        return 0
    PINS.write_text(rendered)
    print(f"wrote {PINS.relative_to(ROOT)} for tree-sitter-language-pack {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
