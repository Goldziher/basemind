"""Refuse a release workflow that could expose the component signing key to a build.

The key is the `release` environment's secret and only the `sign` job may name it: that job installs
alef and nothing else, so the key is never in the environment of `cargo`, `rustc` or a container
(ADR-0063, #851). An `environment:` binding on a build job would not export the secret by itself,
which is exactly why a shell check in the build job proves nothing — this reads the workflow instead
and fails on the binding, or on a reference, wherever it appears outside the sign job.

The parse is textual on purpose: the gate runs on runners with no YAML library, and every failure
names the job and the line that broke the rule.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

DEFAULT_WORKFLOW = Path(".github/workflows/release-components.yaml")

# The job allowed to see the key, and the one that builds the archives it signs.
SIGN_JOB = "sign"
BUILD_JOB = "build"

# The key's names in every form the workflow can reach it: `secrets.COMPONENT_SIGNING_KEY`,
# `vars.COMPONENT_SIGNING_KEY_ID`, or an `env:` entry.
KEY_REFERENCES = ("COMPONENT_SIGNING_KEY", "COMPONENT_SIGNING_KEY_ID")

# What the signing job must not run: the key is in its environment.
FORBIDDEN_IN_SIGN = ("cargo ", "rustc ", "docker ", "container:", "actions-rs/", "dtolnay/rust-toolchain")

JOB_HEADER = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")


def jobs(text: str) -> dict[str, list[tuple[int, str]]]:
    """Split the workflow's `jobs:` mapping into job name -> (1-based line number, text) lines."""
    out: dict[str, list[tuple[int, str]]] = {}
    in_jobs = False
    current: str | None = None
    for number, line in enumerate(text.splitlines(), start=1):
        if line.rstrip() == "jobs:":
            in_jobs = True
            continue
        if not in_jobs:
            continue
        header = JOB_HEADER.match(line)
        if header:
            current = header.group(1)
            out[current] = []
            continue
        # A top-level key after `jobs:` ends the mapping.
        if line and not line.startswith(" "):
            in_jobs = False
            current = None
            continue
        if current is not None:
            out[current].append((number, line))
    return out


def violations(text: str) -> list[str]:
    """Every way `text` breaks the rule, one message each; empty when it holds."""
    found: list[str] = []
    parsed = jobs(text)
    if SIGN_JOB not in parsed:
        return [f"the workflow has no `{SIGN_JOB}` job"]
    if BUILD_JOB not in parsed:
        return [f"the workflow has no `{BUILD_JOB}` job"]

    for job, lines in parsed.items():
        for number, line in lines:
            if job == SIGN_JOB:
                lowered = line.lower()
                for forbidden in FORBIDDEN_IN_SIGN:
                    if forbidden in lowered:
                        found.append(f"line {number}: the `{SIGN_JOB}` job runs `{forbidden.strip()}`, and it holds the key")
                continue
            stripped = line.strip()
            if stripped.startswith("environment:"):
                found.append(f"line {number}: job `{job}` binds `environment:`, which the build jobs must not")
            for reference in KEY_REFERENCES:
                if reference in line:
                    found.append(f"line {number}: job `{job}` names `{reference}`, which only `{SIGN_JOB}` may")

    if not any("secrets.COMPONENT_SIGNING_KEY" in line for _, line in parsed[SIGN_JOB]):
        found.append(f"the `{SIGN_JOB}` job never reads `secrets.COMPONENT_SIGNING_KEY`")
    return found


def main(argv: list[str]) -> int:
    path = Path(argv[1]) if len(argv) > 1 else DEFAULT_WORKFLOW
    text = path.read_text(encoding="utf-8")
    found = violations(text)
    for message in found:
        print(f"::error::{path}: {message}", file=sys.stderr)
    if found:
        return 1
    print(f"{path}: the signing key stays in the `{SIGN_JOB}` job")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
