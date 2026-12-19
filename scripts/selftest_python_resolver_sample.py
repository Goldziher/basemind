#!/usr/bin/env python3
"""Selftest of python_resolver_sample.py on a synthetic corpus: determinism, flags and coverage."""

import subprocess
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).with_name("python_resolver_sample.py")
SOURCE = "import os\nx = 1\nprint(x)\nos.getcwd()\nos.sep\n"


def run(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-I", str(SCRIPT), *args], capture_output=True, text=True, check=False)


def offset(needle: str, nth: int = 0) -> int:
    at = -1
    for _ in range(nth + 1):
        at = SOURCE.index(needle, at + 1)
    return at


def row(use: str, definition: str, use_nth: int = 0) -> str:
    start, d = offset(use, use_nth), offset(definition)
    return f"m.py\t{start}\t{start + len(use)}\t{d}\t{d + len(definition)}\n"


def main() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root, runs = Path(tmp, "root"), Path(tmp, "runs")
        root.mkdir()
        runs.mkdir()
        (root / "m.py").write_text(SOURCE)
        name_edge = (
            f"m.py\t{offset('print(x)') + 6}\t{offset('print(x)') + 7}\t{offset('x = 1')}\t{offset('x = 1') + 1}\n"
        )
        attr = row("getcwd", "import os")
        both = name_edge + attr
        (runs / "stackgraph.tsv").write_text(both + row("sep", "import os"))
        (runs / "hybrid.tsv").write_text(both)
        (runs / "ty.tsv").write_text(name_edge)
        out = Path(tmp, "s.md")
        for _ in range(2):
            assert (
                run("sample", "--root", str(root), "--runs", str(runs), "--out", str(out), "--count", "5").returncode
                == 0
            )
        first = out.read_text()
        assert (
            run("sample", "--root", str(root), "--runs", str(runs), "--out", str(out), "--count", "5").returncode == 0
        )
        assert out.read_text() == first, "the same seed must give the same file"
        assert "DISAGREE" in first and "agree" in first
        assert "## Attribute edges (2, 2 disagreements)" in first, first
        assert "## Name edges (1, 0 disagreements)" in first, first
        low = run("coverage", "--root", str(root), "--runs", str(runs))
        assert low.returncode == 1 and "1 of 2" in low.stdout, low.stdout
        ok = run("coverage", "--root", str(root), "--runs", str(runs), "--min", "0.5")
        assert ok.returncode == 0, ok.stdout
        # A stackgraph edge from an attribute use to itself is not counted against hybrid.
        self_edge = Path(tmp, "self_edge")
        self_edge.mkdir()
        sep_start = offset("sep")
        (self_edge / "stackgraph.tsv").write_text(
            both + f"m.py\t{sep_start}\t{sep_start + 3}\t{sep_start}\t{sep_start + 3}\n"
        )
        (self_edge / "hybrid.tsv").write_text(both)
        (self_edge / "ty.tsv").write_text(name_edge)
        kept = run("coverage", "--root", str(root), "--runs", str(self_edge))
        assert kept.returncode == 0 and "1 of 1" in kept.stdout, kept.stdout
    print("selftest_python_resolver_sample: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
