"""Refuse a release workflow that could expose the component signing key to a build.

The key is the `release` environment's secret and only the `sign` job may name it: that job installs
alef and nothing else, so the key is never in the environment of `cargo`, `rustc` or a container
(ADR-0063, #851). An `environment:` binding on a build job would not export the secret by itself,
which is exactly why a shell check in the build job proves nothing — this reads the workflow instead
and fails on the binding, or on a reference, wherever it appears outside the sign job.

The sign job's commands are an allowlist, not a denylist: the job holds the key, so a step that
compiles anything must be a reviewed change here and not merely free of the words `cargo`/`rustc`.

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

# What the sign job's steps may run: the installer, alef's sign and verify, and the shell plumbing
# that reads the secret and writes files. Anything else — a build, a script that builds — is a
# reviewed edit here. Shell control flow is listed because it runs nothing by itself.
SIGN_COMMANDS = (
    "set ",
    "test ",
    "ALEF=",
    '"$ALEF"',
    "$ALEF",
    "scripts/install-alef.sh",
    "echo ",
    "if ",
    "then",
    "else",
    "fi",
    "exit ",
    "compgen ",
    "command ",
    "mkdir ",
    "cp ",
    "chmod ",
    "printf ",
    "cat ",
    "ls ",
    "[ ",
)

# The remote actions the sign job may use: it downloads the unsigned archives and uploads the signed
# ones, and installs no toolchain.
SIGN_ACTIONS = (
    "actions/checkout@",
    "actions/download-artifact@",
    "actions/upload-artifact@",
)

JOB_HEADER = re.compile(r'^  "?([A-Za-z0-9_-]+)"?:\s*(?:#.*)?$')
USES = re.compile(r"^\s*(?:- )?uses:\s*(\S+)")
RUN_INLINE = re.compile(r"^\s*(?:- )?run:\s*(\S.*)$")
RUN_BLOCK = re.compile(r"^\s*(?:- )?run:\s*[|>][+-]?\s*$")
CONTINUATION = "\\"


def jobs(text: str) -> tuple[dict[str, list[tuple[int, str]]], list[tuple[int, str]]]:
    """Split the workflow into (job name -> (line number, text)) and the lines outside every job.

    A comment line neither ends the `jobs:` mapping nor starts a job; a job header may carry a
    trailing comment. Anything unindented after `jobs:` and outside a job ends the mapping and is
    returned as a workflow-level line, so a `env:` there is checked too.
    """
    out: dict[str, list[tuple[int, str]]] = {}
    outside: list[tuple[int, str]] = []
    in_jobs = False
    current: str | None = None
    for number, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if stripped == "jobs:" and not line.startswith(" "):
            in_jobs = True
            current = None
            continue
        if not in_jobs:
            outside.append((number, line))
            continue
        if not stripped:
            continue
        if stripped.startswith("#"):
            if current is not None:
                out[current].append((number, line))
            else:
                outside.append((number, line))
            continue
        header = JOB_HEADER.match(line)
        if header:
            current = header.group(1)
            out[current] = []
            continue
        if not line.startswith(" "):
            in_jobs = False
            current = None
            outside.append((number, line))
            continue
        if current is not None:
            out[current].append((number, line))
    return out, outside


def commands(lines: list[tuple[int, str]]) -> list[str]:
    """Every command a job's `run:` steps execute, one string per logical line."""
    out: list[str] = []
    block_indent: int | None = None
    pending = ""
    for _, line in lines:
        stripped = line.strip()
        if block_indent is not None:
            indent = len(line) - len(line.lstrip())
            if stripped and indent < block_indent:
                block_indent = None
            elif stripped and not stripped.startswith("#"):
                pending = join(pending, stripped)
                if not pending.endswith(CONTINUATION):
                    out.append(pending)
                    pending = ""
                continue
        if RUN_BLOCK.match(line):
            block_indent = len(line) - len(line.lstrip()) + 1
            continue
        inline = RUN_INLINE.match(line)
        if inline:
            out.append(inline.group(1).strip())
    return out


def join(pending: str, line: str) -> str:
    """One logical command from a line and its continuation."""
    if not pending:
        return line
    return pending[: -len(CONTINUATION)].strip() + " " + line


def violations(text: str) -> list[str]:
    """Every way `text` breaks the rule, one message each; empty when it holds."""
    parsed, outside = jobs(text)
    found: list[str] = []
    for number, line in outside:
        for reference in KEY_REFERENCES:
            if reference in line:
                found.append(f"line {number}: the workflow level names `{reference}`, which only `{SIGN_JOB}` may")
    if SIGN_JOB not in parsed:
        return found + [f"the workflow has no `{SIGN_JOB}` job"]
    if BUILD_JOB not in parsed:
        return found + [f"the workflow has no `{BUILD_JOB}` job"]

    for job, lines in parsed.items():
        if job == SIGN_JOB:
            continue
        for number, line in lines:
            stripped = line.strip()
            if stripped.startswith("environment:"):
                found.append(f"line {number}: job `{job}` binds `environment:`, which the build jobs must not")
            for reference in KEY_REFERENCES:
                if reference in line:
                    found.append(f"line {number}: job `{job}` names `{reference}`, which only `{SIGN_JOB}` may")

    sign = parsed[SIGN_JOB]
    if not any("secrets.COMPONENT_SIGNING_KEY" in line for _, line in sign):
        found.append(f"the `{SIGN_JOB}` job never reads `secrets.COMPONENT_SIGNING_KEY`")

    for number, line in sign:
        # A flow-mapping step (`- {uses: …}`) hides its fields from this parser; refuse the form
        # rather than pass a job whose steps were never read.
        if re.match(r"^\s*- \{", line):
            found.append(
                f"line {number}: the `{SIGN_JOB}` job uses a flow-mapping step, which this gate does not read"
            )
        action = USES.match(line)
        if action and not action.group(1).startswith(SIGN_ACTIONS):
            found.append(f"line {number}: the `{SIGN_JOB}` job uses `{action.group(1)}`, which is not a reviewed signing action")
    for command in commands(sign):
        if not command.startswith(SIGN_COMMANDS):
            found.append(f"the `{SIGN_JOB}` job runs `{command}`, which is not a reviewed signing command")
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
