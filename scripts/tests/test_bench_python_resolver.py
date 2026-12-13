"""The Python resolver benchmark refuses a bad invocation before it copies or scans anything, and
prints one row per mode and run."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "bench_python_resolver.sh"
MODES = ("locals", "stackgraph", "ruff")


def run_bench(*args: str, binary: str | None = None) -> subprocess.CompletedProcess[str]:
    env = {**os.environ}
    if binary is not None:
        env["BASEMIND_BIN"] = binary
    return subprocess.run(["bash", str(SCRIPT), *args], capture_output=True, text=True, check=False, env=env)


class BenchPythonResolverArguments(unittest.TestCase):
    def test_no_arguments_prints_the_usage(self) -> None:
        result = run_bench()
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stderr, "usage: bench_python_resolver.sh <corpus-dir> [runs]\n")

    def test_a_corpus_that_is_not_a_directory_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "absent"
            result = run_bench(str(missing))
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stderr, f"bench_python_resolver: {missing} is not a directory\n")

    def test_a_run_count_that_is_not_a_positive_integer_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            for runs in ("0", "-1", "two", "1.5"):
                result = run_bench(tmp, runs)
                self.assertEqual(result.returncode, 2, runs)
                self.assertEqual(
                    result.stderr,
                    f"bench_python_resolver: runs must be a positive integer, got {runs}\n",
                    runs,
                )

    def test_a_missing_binary_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            binary = str(Path(tmp) / "no-basemind")
            result = run_bench(tmp, binary=binary)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(
            result.stderr,
            f"bench_python_resolver: {binary} is not an executable; build it or set BASEMIND_BIN\n",
        )

    def test_a_stand_in_binary_yields_one_row_per_mode_and_run(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            corpus = Path(tmp) / "corpus"
            corpus.mkdir()
            (corpus / "a.py").write_text("x = 1\n", encoding="utf-8")
            binary = Path(tmp) / "basemind"
            binary.write_text("#!/usr/bin/env bash\nexit 0\n", encoding="utf-8")
            binary.chmod(0o755)
            result = run_bench(str(corpus), "2", binary=str(binary))
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [line.split("\t") for line in result.stdout.splitlines()]
        self.assertEqual(rows[0], ["mode", "run", "wall_s", "peak_rss_mib"])
        self.assertEqual(
            [(row[0], row[1]) for row in rows[1:]],
            [(mode, run) for mode in MODES for run in ("1", "2")],
        )

    def test_a_failing_scan_prints_its_diagnostics_and_fails_the_run(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            corpus = Path(tmp) / "corpus"
            corpus.mkdir()
            binary = Path(tmp) / "basemind"
            binary.write_text("#!/usr/bin/env bash\necho scan-diagnostic >&2\nexit 7\n", encoding="utf-8")
            binary.chmod(0o755)
            result = run_bench(str(corpus), binary=str(binary))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("scan-diagnostic", result.stderr)
        self.assertIn("scan failed with status 7", result.stderr)

    def test_a_symlinked_corpus_config_is_replaced_not_written_through(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            corpus = Path(tmp) / "corpus"
            corpus.mkdir()
            target = Path(tmp) / "external.toml"
            target.write_text("keep\n", encoding="utf-8")
            (corpus / "basemind.toml").symlink_to(target)
            binary = Path(tmp) / "basemind"
            binary.write_text("#!/usr/bin/env bash\nexit 0\n", encoding="utf-8")
            binary.chmod(0o755)
            result = run_bench(str(corpus), binary=str(binary))
            untouched = target.read_text(encoding="utf-8")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(untouched, "keep\n")


if __name__ == "__main__":
    unittest.main()
