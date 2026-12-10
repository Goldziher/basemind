"""The release component gates: per-component size budgets and the CycloneDX SBOM."""

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parents[1]


def load(name: str):
    path = SCRIPTS / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def record(dist: Path, component: str, payload_bytes: int, archive_bytes: int) -> None:
    record_path = dist / f"basemind-component-{component}-0.1.0-aarch64-apple-darwin.tar.gz.record.json"
    record_path.write_text(
        json.dumps(
            {
                "manifest": {
                    "identity": {
                        "component": component,
                        "version": "0.1.0",
                        "target": "aarch64-apple-darwin",
                        "contract_hash": "abc",
                    },
                    "library": {"file": component, "size": payload_bytes},
                },
                "archive_size": archive_bytes,
            }
        )
    )
    (dist / record_path.name.removesuffix(".record.json")).write_bytes(b"x" * 1)


class BudgetTests(unittest.TestCase):
    def run_gate(self, budgets: Path, dist: Path) -> int:
        argv = ["check_component_budgets.py", str(dist), "--budgets", str(budgets)]
        with mock.patch.object(sys, "argv", argv):
            return load("check_component_budgets").main()

    def setUp(self) -> None:
        self.dir = Path(tempfile.mkdtemp())
        self.dist = self.dir / "dist"
        self.dist.mkdir()
        self.budgets = self.dir / "budgets.toml"

    def test_artifact_within_budget_passes(self) -> None:
        self.budgets.write_text("[budgets.resolver-python]\narchive_mb = 10\npayload_mb = 32\n")
        record(self.dist, "resolver-python", payload_bytes=5 * 1024 * 1024, archive_bytes=2 * 1024 * 1024)
        self.assertEqual(self.run_gate(self.budgets, self.dist), 0)

    def test_an_oversized_archive_is_refused(self) -> None:
        self.budgets.write_text("[budgets.resolver-python]\narchive_mb = 1\npayload_mb = 1\n")
        record(self.dist, "resolver-python", payload_bytes=5 * 1024 * 1024, archive_bytes=2 * 1024 * 1024)
        self.assertEqual(self.run_gate(self.budgets, self.dist), 1)

    def test_a_component_without_a_budget_is_refused(self) -> None:
        self.budgets.write_text("[budgets.resolver-python]\narchive_mb = 10\npayload_mb = 32\n")
        record(self.dist, "semantic", payload_bytes=1, archive_bytes=1)
        self.assertEqual(self.run_gate(self.budgets, self.dist), 1)

    def test_no_records_is_refused(self) -> None:
        self.budgets.write_text("[budgets.resolver-python]\narchive_mb = 10\npayload_mb = 32\n")
        self.assertEqual(self.run_gate(self.budgets, self.dist), 1)


class SbomTests(unittest.TestCase):
    def test_one_bom_per_record_with_locked_libraries(self) -> None:
        root = Path(tempfile.mkdtemp())
        dist = root / "dist"
        dist.mkdir()
        record(dist, "resolver-python", payload_bytes=1, archive_bytes=1)
        lock = root / "Cargo.lock"
        lock.write_text(
            """
            [[package]]
            name = "basemind-component-resolver-python"
            version = "0.1.0"

            [[package]]
            name = "ruff_db"
            version = "0.0.23"
            source = "registry+https://github.com/rust-lang/crates.io-index"
            """
        )
        argv = ["component_sbom.py", str(dist), str(root / "sbom"), "--lock", str(lock)]
        with mock.patch.object(sys, "argv", argv):
            self.assertEqual(load("component_sbom").main(), 0)
        boms = list((root / "sbom").glob("*.cdx.json"))
        self.assertEqual(len(boms), 1)
        bom = json.loads(boms[0].read_text())
        self.assertEqual(bom["bomFormat"], "CycloneDX")
        self.assertEqual(bom["metadata"]["component"]["name"], "resolver-python")
        self.assertEqual(
            [library["name"] for library in bom["components"]],
            ["ruff_db"],
            "the workspace member is the subject, not a library",
        )
        self.assertEqual(bom["components"][0]["purl"], "pkg:cargo/ruff_db@0.0.23")


if __name__ == "__main__":
    unittest.main()
