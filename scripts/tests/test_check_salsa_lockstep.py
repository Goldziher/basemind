"""Cargo.lock must hold one salsa and a single ruff_*/ty_* version, so ruff_db and ty share one database."""

import importlib.util
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]


def load_checker() -> ModuleType:
    """Load scripts/check_salsa_lockstep.py as a module."""
    spec = importlib.util.spec_from_file_location("check_salsa_lockstep", ROOT / "scripts/check_salsa_lockstep.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def lock_text(packages: list[tuple[str, str]]) -> str:
    """A Cargo.lock holding each ``(name, version)`` package."""
    return "version = 4\n" + "".join(
        f'\n[[package]]\nname = "{name}"\nversion = "{version}"\n' for name, version in packages
    )


PINNED = [
    ("salsa", "0.28.5"),
    ("salsa-macros", "0.28.5"),
    ("salsa-macro-rules", "0.28.5"),
    ("ruff_db", "0.0.23"),
    ("ruff_python_ast", "0.0.23"),
    ("ty_module_resolver", "0.0.23"),
    ("serde", "1.0.0"),
]


class LockstepTests(unittest.TestCase):
    def setUp(self) -> None:
        self.checker = load_checker()

    def test_the_repository_lock_is_in_lockstep(self) -> None:
        self.assertEqual(self.checker.problems((ROOT / "Cargo.lock").read_text(encoding="utf-8")), [])

    def test_a_pinned_set_has_no_problems(self) -> None:
        self.assertEqual(self.checker.problems(lock_text(PINNED)), [])

    def test_two_salsa_versions_are_reported(self) -> None:
        lock = lock_text([*PINNED, ("salsa", "0.28.7")])
        self.assertEqual(
            self.checker.problems(lock),
            ["salsa is locked at 2 versions (0.28.5, 0.28.7); the ruff and ty crates need exactly one"],
        )

    def test_mismatched_ruff_and_ty_versions_are_reported(self) -> None:
        lock = lock_text([*PINNED, ("ty_static", "0.0.24")])
        self.assertEqual(
            self.checker.problems(lock),
            ["ruff_* and ty_* crates are locked at 2 versions (0.0.23, 0.0.24); they release in lockstep"],
        )

    def test_a_missing_salsa_crate_is_reported(self) -> None:
        lock = lock_text([package for package in PINNED if package[0] != "salsa-macros"])
        self.assertEqual(self.checker.problems(lock), ["salsa-macros is not in Cargo.lock"])

    def test_main_exits_non_zero_on_a_broken_lock(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "Cargo.lock"
            lock.write_text(lock_text([*PINNED, ("salsa", "0.28.7")]), encoding="utf-8")
            self.assertEqual(self.checker.main(lock), 1)
            lock.write_text(lock_text(PINNED), encoding="utf-8")
            self.assertEqual(self.checker.main(lock), 0)


if __name__ == "__main__":
    unittest.main()
