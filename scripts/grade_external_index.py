#!/usr/bin/env python3
"""Sample edges of an external SCIP index for manual precision grading (#798, #812-#818).

Usage: grade_external_index.py <corpus-dir> --family {go,clang,java,dotnet,ruby,dart,python}
           [--samples 60] [--seed 1] [--basemind PATH] [--scip PATH] [--skip-indexer] [--out FILE]

The script, in the corpus directory:

1. runs the family's indexer (the commands of `intel/external_index/toolchain.rs`; skipped with
   `--skip-indexer` when `index.scip` already exists) and writes `index.scip`;
2. runs `basemind scan` with `[code_intel.external_indexes] enabled = true`, so the index is ingested
   (a `basemind.toml` is written when the corpus has none and removed afterwards), and prints the
   `scip ingest` counts the scan logged;
3. decodes the index with `scip print --json` and samples `--samples` uses that bind to a definition
   in the index, at random with a fixed seed, as a markdown table with the use and definition lines
   side by side and an empty `grade` column to fill with `ok` or `wrong`.

Precision is the share of `ok` rows. Requires the indexer, `basemind` (built with `code-intel-scip`)
and the Sourcegraph `scip` CLI on `PATH` (or named by the flags). Reads the whole decoded index into
memory: run it on a corpus whose index fits.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import shutil
import subprocess
import tempfile
import sys
from pathlib import Path

INDEX = "index.scip"
ROLE_DEFINITION = 1
CONFIG = '"$schema" = "v1"\n[code_intel.external_indexes]\nenabled = true\nauto_detect = true\n'
INDEXER_TIMEOUT_SECS = 3600
SCAN_TIMEOUT_SECS = 3600
SHOWN_LINE_CHARS = 160

# Keep in step with FAMILIES in crates/basemind-engine/src/intel/external_index/toolchain.rs.
COMMANDS: dict[str, list[str]] = {
    "go": ["scip-go", "--output", INDEX],
    "clang": ["scip-clang", "--compdb-path=compile_commands.json"],
    "java": ["scip-java", "index"],
    "dotnet": ["scip-dotnet", "index"],
    "ruby": ["scip-ruby", "--index-file", INDEX],
    "dart": ["dart", "pub", "global", "run", "scip_dart", "./"],
    "python": ["scip-python", "index", ".", "--project-name", "{project}"],
}


def fail(message: str) -> None:
    print(f"grade_external_index: {message}", file=sys.stderr)
    sys.exit(2)


def run(command: list[str], cwd: Path, timeout: int, capture: bool = False) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            command,
            cwd=cwd,
            timeout=timeout,
            check=True,
            text=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE if capture else None,
            stderr=subprocess.STDOUT if capture else None,
        )
    except FileNotFoundError:
        fail(f"`{command[0]}` is not on PATH")
    except subprocess.CalledProcessError as error:
        fail(f"`{' '.join(command)}` exited with {error.returncode}\n{error.stdout or ''}")
    except subprocess.TimeoutExpired:
        fail(f"`{' '.join(command)}` did not finish within {timeout} s")


def index_corpus(corpus: Path, family: str) -> None:
    command = [part.replace("{project}", corpus.name) for part in COMMANDS[family]]
    print(f"indexing: {' '.join(command)}", file=sys.stderr)
    run(command, corpus, INDEXER_TIMEOUT_SECS)
    if not (corpus / INDEX).is_file():
        fail(f"the indexer finished but wrote no {INDEX} in {corpus}")


def ingest(corpus: Path, basemind: str) -> list[str]:
    config = corpus / "basemind.toml"
    wrote_config = not config.exists()
    if wrote_config:
        config.write_text(CONFIG)
    try:
        with tempfile.TemporaryDirectory(prefix="grade-external-index-") as data_home:
            # A fresh data home, so the index is ingested rather than skipped as unchanged; the
            # `scip ingest` line is an info event.
            os.environ["BASEMIND_DATA_HOME"] = data_home
            os.environ["RUST_LOG"] = "info"
            result = run([basemind, "scan"], corpus, SCAN_TIMEOUT_SECS, capture=True)
    finally:
        os.environ.pop("BASEMIND_DATA_HOME", None)
        os.environ.pop("RUST_LOG", None)
        if wrote_config:
            config.unlink()
    lines = [line for line in (result.stdout or "").splitlines() if "scip ingest" in line]
    if not lines:
        fail(
            "the scan logged no `scip ingest` line: is `[code_intel.external_indexes]` enabled and the "
            "binary built with `code-intel-scip`?"
        )
    return lines


def decode(scip: str, corpus: Path) -> dict:
    result = run([scip, "print", "--json", INDEX], corpus, SCAN_TIMEOUT_SECS, capture=True)
    return json.loads(result.stdout)


def roles(occurrence: dict) -> int:
    """The occurrence's role bit set: `scip print --json` writes `symbol_roles` (v0.10) or `symbolRoles`."""
    return occurrence.get("symbol_roles", occurrence.get("symbolRoles", 0))


def document_path(document: dict) -> str:
    """The document's repository-relative path under either spelling of the field."""
    return document.get("relative_path", document.get("relativePath", ""))


def span(occurrence: dict) -> tuple[int, int, int]:
    """Line, start and end column of an occurrence's range.

    The range is three numbers (or four for a multi-line one) in `range`, or, from an indexer that
    writes the typed form (scip-go), a `SingleLineRange` or `MultiLineRange` under `TypedRange`.
    """
    numbers = occurrence.get("range")
    if numbers:
        return numbers[0], numbers[1], numbers[2] if len(numbers) == 3 else numbers[3]
    typed = occurrence.get("TypedRange") or {}
    if "SingleLineRange" in typed:
        single = typed["SingleLineRange"]
        return single.get("line", 0), single.get("start_character", 0), single.get("end_character", 0)
    multi = typed["MultiLineRange"]
    return multi.get("start_line", 0), multi.get("start_character", 0), multi.get("end_character", 0)


def bindings(documents: list[dict]) -> list[tuple[str, tuple, str, tuple, str]]:
    """Every use of a symbol the index defines elsewhere: (use path, use span, def path, def span, symbol)."""
    definitions: dict[str, tuple[str, tuple]] = {}
    for document in documents:
        for occurrence in document.get("occurrences", []):
            symbol = occurrence["symbol"]
            if roles(occurrence) & ROLE_DEFINITION and not symbol.startswith("local "):
                definitions.setdefault(symbol, (document_path(document), span(occurrence)))
    found = []
    for document in documents:
        for occurrence in document.get("occurrences", []):
            symbol = occurrence["symbol"]
            if roles(occurrence) & ROLE_DEFINITION or symbol not in definitions:
                continue
            def_path, def_span = definitions[symbol]
            use_path, use_span = document_path(document), span(occurrence)
            if (use_path, use_span) != (def_path, def_span):
                found.append((use_path, use_span, def_path, def_span, symbol))
    return found


def line_text(corpus: Path, relative: str, line: int, start: int, end: int) -> str:
    try:
        text = (corpus / relative).read_text(errors="replace").split("\n")[line]
    except (OSError, IndexError):
        return "(source not readable)"
    marked = f"{text[:start]}[[{text[start:end]}]]{text[end:]}".strip()
    return marked[:SHOWN_LINE_CHARS].replace("|", "\\|")


def site(corpus: Path, path: str, where: tuple[int, int, int]) -> str:
    return f"`{path}:{where[0] + 1}` {line_text(corpus, path, *where)}"


def report(corpus: Path, family: str, sample: list, total: int, ingest_lines: list[str]) -> str:
    out = [f"# External index precision sample: {family} on {corpus}", ""]
    out += ["Ingest:", ""] + [f"    {line}" for line in ingest_lines]
    out += ["", f"{total} uses bind to a definition in the index; {len(sample)} sampled.", ""]
    out += ["| # | use | def | symbol | grade |", "| --- | --- | --- | --- | --- |"]
    for number, (use_path, use_span, def_path, def_span, symbol) in enumerate(sample, 1):
        use, definition = site(corpus, use_path, use_span), site(corpus, def_path, def_span)
        out.append(f"| {number} | {use} | {definition} | `{symbol.replace('|', '/')}` | |")
    return "\n".join(out) + "\n"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("corpus", type=Path)
    parser.add_argument("--family", required=True, choices=sorted(COMMANDS))
    parser.add_argument("--samples", type=int, default=60)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--basemind", default="basemind")
    parser.add_argument("--scip", default="scip")
    parser.add_argument("--skip-indexer", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    corpus = args.corpus.resolve()
    if not corpus.is_dir():
        fail(f"{corpus} is not a directory")
    if args.samples < 1:
        fail("--samples must be positive")
    for tool in (args.basemind, args.scip):
        if shutil.which(tool) is None:
            fail(f"`{tool}` is not on PATH")
    if args.skip_indexer and not (corpus / INDEX).is_file():
        fail(f"--skip-indexer needs an existing {INDEX} in {corpus}")
    if not args.skip_indexer:
        index_corpus(corpus, args.family)
    ingest_lines = ingest(corpus, args.basemind)
    found = bindings(decode(args.scip, corpus).get("documents", []))
    if not found:
        fail("the index holds no use that binds to a definition in it")
    sample = random.Random(args.seed).sample(found, min(args.samples, len(found)))
    text = report(corpus, args.family, sample, len(found), ingest_lines)
    if args.out:
        args.out.write_text(text)
        print(f"wrote {args.out}", file=sys.stderr)
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
