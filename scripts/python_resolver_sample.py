#!/usr/bin/env python3
"""Reproducible judgement material and the attribute-coverage check for the Python resolver gate.

Reads the per-engine edge TSVs that `examples/python_resolver_dump.rs run` writes
(`path use_start use_end def_start def_end`, byte offsets) and the corpus they were resolved from.

  python_resolver_sample.py sample   --root DIR --runs OUT_DIR --out FILE.md [--seed 11] [--count 60]
  python_resolver_sample.py coverage --root DIR --runs OUT_DIR [--min 0.95]

`sample` draws `--count` plain-name uses and `--count` attribute uses (a use whose preceding
non-blank character is `.`) with a seeded generator from the sorted union of every use any engine
resolved, and writes a Markdown file with, per use, the source line and what stackgraph, hybrid
and ty each resolved it to. A use the engines disagree on is flagged `DISAGREE`; the grader fills
the `verdict` column by reading the source. The same corpus, runs and seed give the same file.

`coverage` checks that hybrid keeps at least `--min` of the attribute uses stackgraph resolves
(a use counts as kept when hybrid has any edge on it) and exits 1 below it.
"""

import argparse
import random
import sys
from pathlib import Path

ENGINES = ("stackgraph", "hybrid", "ty")
Use = tuple[str, int, int]
Runs = dict[str, dict[Use, set[tuple[int, int]]]]


def read_run(path: Path) -> dict[Use, set[tuple[int, int]]]:
    edges: dict[Use, set[tuple[int, int]]] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        parts = line.split("\t")
        if len(parts) != 5:
            continue
        rel, use_start, use_end, def_start, def_end = parts
        edges.setdefault((rel, int(use_start), int(use_end)), set()).add((int(def_start), int(def_end)))
    return edges


def read_runs(directory: Path) -> Runs:
    return {engine: read_run(directory / f"{engine}.tsv") for engine in ENGINES}


class Sources:
    """The corpus files as bytes, read once."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.cache: dict[str, bytes] = {}

    def get(self, rel: str) -> bytes:
        if rel not in self.cache:
            self.cache[rel] = (self.root / rel).read_bytes()
        return self.cache[rel]

    def is_attribute(self, use: Use) -> bool:
        before = self.get(use[0])[: use[1]].rstrip(b" \t")
        return before.endswith(b".")

    def line_of(self, rel: str, offset: int) -> tuple[int, str]:
        data = self.get(rel)
        number = data.count(b"\n", 0, offset) + 1
        start = data.rfind(b"\n", 0, offset) + 1
        end = data.find(b"\n", offset)
        text = data[start : end if end >= 0 else len(data)].decode("utf-8", "replace").strip()
        return number, text

    def describe(self, rel: str, span: tuple[int, int]) -> str:
        number, text = self.line_of(rel, span[0])
        return f"{rel}:{number} `{text[:80]}`".replace("|", "\\|")


def draw(uses: list[Use], count: int, rng: random.Random) -> list[Use]:
    return sorted(rng.sample(uses, min(count, len(uses))))


def cell(runs: Runs, engine: str, use: Use, sources: Sources) -> str:
    defs = sorted(runs[engine].get(use, ()))
    if not defs:
        return "none"
    return "<br>".join(sources.describe(use[0], span) for span in defs)


def write_sample(runs: Runs, sources: Sources, out: Path, seed: int, count: int) -> None:
    union = sorted({use for run in runs.values() for use in run})
    groups = {"name": [], "attribute": []}
    for use in union:
        groups["attribute" if sources.is_attribute(use) else "name"].append(use)
    lines = [
        "# Python resolver sample judgement",
        "",
        f"Seed {seed}; {count} per kind, drawn from {len(groups['name'])} name and "
        f"{len(groups['attribute'])} attribute uses resolved by at least one engine.",
        "",
        "Fill `verdict` per engine with `ok`, `wrong` or `missing` by reading the source. "
        "Pass bars are in docs/hardening.md.",
    ]
    for kind in ("name", "attribute"):
        rng = random.Random(f"{seed}:{kind}")
        picked = draw(groups[kind], count, rng)
        flagged = 0
        rows = []
        for index, use in enumerate(picked, 1):
            targets = {engine: frozenset(runs[engine].get(use, ())) for engine in ENGINES}
            disagree = len(set(targets.values())) > 1
            flagged += disagree
            number, text = sources.line_of(use[0], use[1])
            token = sources.get(use[0])[use[1] : use[2]].decode("utf-8", "replace")
            use_cell = f"{use[0]}:{number} `{token}` `{text[:80]}`".replace("|", "\\|")
            engine_cells = " | ".join(cell(runs, engine, use, sources) for engine in ENGINES)
            flag = "DISAGREE" if disagree else "agree"
            rows.append(f"| {index} | {flag} | {use_cell} | {engine_cells} |  |")
        lines += [
            "",
            f"## {kind.capitalize()} edges ({len(picked)}, {flagged} disagreements)",
            "",
            "| # | flag | use | stackgraph | hybrid | ty | verdict |",
            "|---|------|-----|------------|--------|----|---------|",
            *rows,
        ]
    out.write_text("\n".join(lines) + "\n", encoding="utf-8")


def coverage(runs: Runs, sources: Sources, minimum: float) -> int:
    # An edge from a use to itself (the `util` of `import importlib.util`) is not a resolution: leave it out.
    stack = [
        use
        for use, definitions in runs["stackgraph"].items()
        if sources.is_attribute(use) and definitions != {(use[1], use[2])}
    ]
    kept = sum(1 for use in stack if use in runs["hybrid"])
    ratio = kept / len(stack) if stack else 1.0
    print(f"hybrid keeps {kept} of {len(stack)} stackgraph attribute uses ({ratio:.1%}, need {minimum:.0%})")
    return 0 if ratio >= minimum else 1


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("sample", "coverage"):
        command = sub.add_parser(name)
        command.add_argument("--root", type=Path, required=True)
        command.add_argument("--runs", type=Path, required=True)
    sub.choices["sample"].add_argument("--out", type=Path, required=True)
    sub.choices["sample"].add_argument("--seed", type=int, default=11)
    sub.choices["sample"].add_argument("--count", type=int, default=60)
    sub.choices["coverage"].add_argument("--min", type=float, default=0.95)
    args = parser.parse_args(argv)
    runs, sources = read_runs(args.runs), Sources(args.root)
    if args.command == "coverage":
        return coverage(runs, sources, args.min)
    write_sample(runs, sources, args.out, args.seed, args.count)
    print(f"wrote {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
