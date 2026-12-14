#!/usr/bin/env python3
"""Sample cross-file edges of a scanned corpus for manual precision grading (#861, #863, #866).

Usage:
    grade_cross_file_edges.py --binary target/release/basemind --corpus DIR
        --language {terraform,go,starlark,bash} [--samples 40] [--seed 1] [--out FILE]

For one language the script scans the corpus into a throwaway data home (the corpus is only read),
walks the language's files in a seeded random order, asks `basemind code refs` for the callers of
each symbol the file declares, and keeps the rows that sit in another file than the definition and
are not graded `name_only`. It samples `--samples` of those at random (fixed seed) and prints a
markdown table with the use and definition lines side by side and an empty `grade` column to fill
with `ok` or `wrong`. Precision is the share of `ok` rows.

Run it once per language against the pinned corpora of `tsg_corpora.tsv` (`fetch_tsg_corpus.sh`
fetches one). Standard library only.
"""

from __future__ import annotations

import argparse
import json
import random
import subprocess
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Isolation, install_cleanup, log, run_cli, terminate_owned  # noqa: E402
from wire_decode import WireError, decode  # noqa: E402

EXTENSIONS: dict[str, tuple[str, ...]] = {
    "terraform": (".tf",),
    "go": (".go",),
    "starlark": (".bzl", ".bazel", "BUILD", "WORKSPACE"),
    "bash": (".sh", ".bash"),
}
SCAN_TIMEOUT_SECS = 3600
QUERY_TIMEOUT_SECS = 120
GIT_TIMEOUT_SECS = 120
POOL_FACTOR = 12
MAX_FILES_WALKED = 400
SHOWN_LINE_CHARS = 160
UNCHECKED_RESOLUTION = "name_only"
# Rows that do not bind the use to the definition: unchecked by name, bound to another definition, or outside the index.
NOT_AN_EDGE = frozenset({UNCHECKED_RESOLUTION, "elsewhere", "external"})


def corpus_files(corpus: Path, language: str) -> list[str]:
    """Tracked files of `language` in the corpus, repository-relative."""
    listed = subprocess.run(  # noqa: S603, S607 - fixed argv, the corpus is data
        ["git", "-C", str(corpus), "ls-files", "-z"],
        capture_output=True,
        text=True,
        check=True,
        timeout=GIT_TIMEOUT_SECS,
    ).stdout
    suffixes = EXTENSIONS[language]
    return sorted(p for p in listed.split("\0") if p and p.endswith(suffixes))


def query(binary: Path, corpus: Path, env: dict[str, str], *args: str) -> Any:
    """The decoded `--json` answer of one `basemind` command, None when it failed or is empty."""
    out = run_cli(binary, ["--json", *args], corpus, env, timeout=QUERY_TIMEOUT_SECS)
    if out.returncode != 0 or not out.stdout.strip():
        return None
    try:
        return decode(out.stdout)
    except (WireError, json.JSONDecodeError):
        return None


def declared(outline: Any) -> list[tuple[str, int]]:
    """`(name, line)` of every symbol an outline lists."""
    rows = (outline or {}).get("symbols") or []
    return [(r["name"], int(r["line"])) for r in rows if isinstance(r, dict) and r.get("name") and r.get("line")]


def row_line(row: Any) -> tuple[int, str]:
    """The use line and resolution of a `code refs` row, a dict or a `line:col name` string."""
    if isinstance(row, dict):
        return int(row.get("line", 0)), str(row.get("resolution", ""))
    head = str(row).split(":", 1)[0].split()[0]
    return (int(head) if head.isdigit() else 0), ""


def cross_file_edges(refs: Any, def_path: str, def_line: int, name: str) -> list[dict[str, Any]]:
    """The rows of a `code refs` answer in other files than the definition, not graded `name_only`."""
    default = (refs or {}).get("resolution_default") or UNCHECKED_RESOLUTION
    edges = []
    for use_path, rows in ((refs or {}).get("hits") or {}).items():
        if use_path == def_path:
            continue
        for row in rows:
            line, resolution = row_line(row)
            resolution = resolution or default
            if line and resolution not in NOT_AN_EDGE:
                edges.append(
                    {
                        "name": name,
                        "use_path": use_path,
                        "use_line": line,
                        "def_path": def_path,
                        "def_line": def_line,
                        "resolution": resolution,
                    }
                )
    return edges


def source_line(corpus: Path, rel: str, line: int) -> str:
    """The trimmed text of 1-based `line` of `rel`, cut to the display width."""
    try:
        text = (corpus / rel).read_text(errors="replace").splitlines()[line - 1].strip()
    except (OSError, IndexError):
        return ""
    return text[:SHOWN_LINE_CHARS].replace("|", "\\|")


def collect(
    binary: Path, corpus: Path, env: dict[str, str], language: str, want: int, rng: random.Random
) -> list[dict[str, Any]]:
    """Cross-file edges gathered from files walked in random order, until `want` or the walk ends."""
    files = corpus_files(corpus, language)
    rng.shuffle(files)
    pool: list[dict[str, Any]] = []
    for rel in files[:MAX_FILES_WALKED]:
        symbols = declared(query(binary, corpus, env, "code", "outline", rel))
        rng.shuffle(symbols)
        for name, line in symbols:
            refs = query(binary, corpus, env, "code", "refs", name, "--path", rel, "--line", str(line))
            pool.extend(cross_file_edges(refs, rel, line, name))
        if len(pool) >= want:
            break
    return pool


def render(corpus: Path, language: str, edges: list[dict[str, Any]]) -> str:
    """The grading table."""
    lines = [
        f"# Cross-file edge precision: {language} ({len(edges)} sampled)",
        "",
        "| # | name | resolution | use | use line | definition | definition line | grade |",
        "|---|------|------------|-----|----------|------------|-----------------|-------|",
    ]
    for i, e in enumerate(edges, 1):
        lines.append(
            f"| {i} | `{e['name']}` | {e['resolution']} | {e['use_path']}:{e['use_line']} "
            f"| `{source_line(corpus, e['use_path'], e['use_line'])}` | {e['def_path']}:{e['def_line']} "
            f"| `{source_line(corpus, e['def_path'], e['def_line'])}` | |"
        )
    return "\n".join(lines) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", type=Path, required=True)
    ap.add_argument("--corpus", type=Path, required=True)
    ap.add_argument("--language", choices=sorted(EXTENSIONS), required=True)
    ap.add_argument("--samples", type=int, default=40)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--out", type=Path)
    args = ap.parse_args()
    corpus = args.corpus.resolve()
    iso = Isolation("grade-edges")

    def cleanup() -> None:
        terminate_owned(iso.root)
        iso.cleanup()

    install_cleanup(cleanup)
    binary = iso.stage_binary(args.binary.resolve())
    env = iso.env()
    scan = run_cli(binary, ["scan"], corpus, env, timeout=SCAN_TIMEOUT_SECS)
    if scan.returncode != 0:
        log(f"scan failed: {scan.stderr[-400:]}")
        return 1
    rng = random.Random(args.seed)  # noqa: S311 - a reproducible sample, not a secret
    pool = collect(binary, corpus, env, args.language, args.samples * POOL_FACTOR, rng)
    if len(pool) < args.samples:
        log(f"only {len(pool)} cross-file edges found for {args.language}, fewer than {args.samples}")
    table = render(corpus, args.language, rng.sample(pool, min(args.samples, len(pool))))
    if args.out:
        args.out.write_text(table)
        log(f"wrote {args.out}")
    else:
        sys.stdout.write(table)
    return 0 if pool else 1


if __name__ == "__main__":
    raise SystemExit(main())
