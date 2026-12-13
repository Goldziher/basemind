"""The oxc crates must be locked and required at one version so a bump moves them together."""

import importlib.util
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]


def load_checker() -> ModuleType:
    """Load scripts/check_oxc_lockstep.py as a module."""
    spec = importlib.util.spec_from_file_location("check_oxc_lockstep", ROOT / "scripts/check_oxc_lockstep.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def lock_text(packages: list[tuple[str, str]]) -> str:
    """A Cargo.lock holding each ``(name, version)`` package."""
    return "version = 4\n" + "".join(
        f'\n[[package]]\nname = "{name}"\nversion = "{version}"\n' for name, version in packages
    )


def manifest_text(requirements: list[tuple[str, str]]) -> str:
    """A Cargo.toml requiring each ``(name, requirement)`` crate."""
    return "[dependencies]\n" + "".join(
        f'{name} = {{ version = "{spec}", optional = true }}\n' for name, spec in requirements
    )


LOCKED = [
    ("oxc_parser", "0.161.0"),
    ("oxc_semantic", "0.161.0"),
    ("oxc_ast_macros", "0.161.0"),
    ("oxc_index", "5.0.1"),
    ("oxc_resolver", "11.25.0"),
    ("serde", "1.0.0"),
]
REQUIRED = [("oxc_parser", "0.161.0"), ("oxc_semantic", "0.161.0"), ("oxc_resolver", "11.25.0")]


class OxcLockstepTests(unittest.TestCase):
    def setUp(self) -> None:
        self.checker = load_checker()

    def test_the_repository_is_in_lockstep(self) -> None:
        lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
        manifest = (ROOT / "crates/basemind-engine/Cargo.toml").read_text(encoding="utf-8")
        self.assertEqual(self.checker.problems(lock, manifest), [])

    def test_a_lockstep_set_has_no_problems(self) -> None:
        self.assertEqual(self.checker.problems(lock_text(LOCKED), manifest_text(REQUIRED)), [])

    def test_independently_versioned_crates_are_exempt(self) -> None:
        self.assertEqual(self.checker.locked_versions(lock_text(LOCKED)).keys() & {"oxc_index", "oxc_resolver"}, set())

    def test_two_locked_versions_of_one_crate_are_reported(self) -> None:
        lock = lock_text([*LOCKED, ("oxc_parser", "0.162.0")])
        found = self.checker.problems(lock, manifest_text(REQUIRED))
        self.assertEqual(
            found,
            [
                "oxc_parser is locked at 2 versions (0.161.0, 0.162.0)",
                "oxc crates are locked at 2 versions (0.161.0, 0.162.0); they release in lockstep",
            ],
        )

    def test_crates_locked_at_different_versions_are_reported(self) -> None:
        lock = lock_text([*LOCKED, ("oxc_span", "0.162.0")])
        self.assertEqual(
            self.checker.problems(lock, manifest_text(REQUIRED)),
            ["oxc crates are locked at 2 versions (0.161.0, 0.162.0); they release in lockstep"],
        )

    def test_different_requirements_are_reported(self) -> None:
        manifest = manifest_text([*REQUIRED, ("oxc_span", "0.162.0")])
        self.assertEqual(
            self.checker.problems(lock_text(LOCKED), manifest),
            [
                "oxc crates are required with 2 different version requirements "
                "(oxc_parser 0.161.0, oxc_semantic 0.161.0, oxc_span 0.162.0)"
            ],
        )

    def test_a_pinned_requirement_is_reported(self) -> None:
        manifest = manifest_text([("oxc_parser", "=0.161.0"), ("oxc_semantic", "=0.161.0")])
        self.assertEqual(
            self.checker.problems(lock_text(LOCKED), manifest),
            [
                "oxc_parser requirement '=0.161.0' is not a bare caret requirement",
                "oxc_semantic requirement '=0.161.0' is not a bare caret requirement",
            ],
        )

    def test_main_exits_non_zero_on_a_broken_lock(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock = Path(tmp) / "Cargo.lock"
            manifest = Path(tmp) / "Cargo.toml"
            manifest.write_text(manifest_text(REQUIRED), encoding="utf-8")
            lock.write_text(lock_text([*LOCKED, ("oxc_span", "0.162.0")]), encoding="utf-8")
            self.assertEqual(self.checker.main(lock, manifest), 1)
            lock.write_text(lock_text(LOCKED), encoding="utf-8")
            self.assertEqual(self.checker.main(lock, manifest), 0)


if __name__ == "__main__":
    unittest.main()
