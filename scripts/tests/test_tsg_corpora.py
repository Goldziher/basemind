"""The stack-graph sweep's corpus table pins every swept language to a full commit."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SWEPT = {"java", "csharp", "go", "bash", "starlark", "hcl", "terraform", "proto", "python"}
COMMIT = re.compile(r"^[0-9a-f]{40}$")


def rows() -> list[list[str]]:
    """The data rows of scripts/hardening/tsg_corpora.tsv, split on tabs."""
    lines = (ROOT / "scripts/hardening/tsg_corpora.tsv").read_text().splitlines()
    return [line.split("\t") for line in lines if line and not line.startswith("#")]


class TsgCorporaTests(unittest.TestCase):
    def test_every_swept_language_has_exactly_one_row(self) -> None:
        languages = [row[0] for row in rows()]
        self.assertEqual(sorted(languages), sorted(SWEPT))

    def test_rows_pin_a_full_commit_and_a_numeric_depth(self) -> None:
        for row in rows():
            self.assertEqual(len(row), 4, row)
            self.assertRegex(row[1], r"^https://github\.com/[^/]+/[^/]+\.git$")
            self.assertRegex(row[2], COMMIT)
            self.assertRegex(row[3], r"^[0-9]+$")

    def test_sweep_languages_match_the_sweep_tests(self) -> None:
        source = (ROOT / "tests/tsg_sweep.rs").read_text()
        tested = set(re.findall(r"fn tsg_sweep_(\w+)\(", source))
        self.assertEqual(tested, SWEPT)


if __name__ == "__main__":
    unittest.main()
