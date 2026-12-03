"""The semver gate lists every break a report names and fails only on one the allowlist lacks."""

import importlib.util
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

REPORT = """Checking basemind-engine v0.34.0 -> v0.34.1 (patch change)
--- failure function_missing: pub fn removed or renamed ---

Description:
A publicly-visible function cannot be imported by its prior path.
        ref: https://doc.rust-lang.org/cargo/reference/semver.html

Failed in:
  function basemind_engine::scan, previously in file /tmp/x/src/lib.rs:12
  function basemind_engine::rescan, previously in file /tmp/x/src/lib.rs:40

--- failure struct_pub_field_missing: pub struct's pub field removed ---

Failed in:
  field Store.root in /tmp/x/src/store.rs:9

Summary semver requires new major version: 2 major and 0 minor checks failed
"""

KEYS = [
    "function_missing function basemind_engine::scan",
    "function_missing function basemind_engine::rescan",
    "struct_pub_field_missing field Store.root",
]


def load() -> ModuleType:
    """Import the script under test by path."""
    path = Path(__file__).resolve().parent.parent / "semver_gate.py"
    spec = importlib.util.spec_from_file_location("semver_gate", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class SemverGateTests(unittest.TestCase):
    """Parsing, allowlisting and the exit status."""

    def setUp(self) -> None:
        self.gate = load()

    def test_every_failing_item_is_listed_with_its_lint(self) -> None:
        self.assertEqual(self.gate.parse_breaks(REPORT), KEYS)

    def test_a_report_without_failures_lists_nothing(self) -> None:
        self.assertEqual(self.gate.parse_breaks("Checked basemind-engine: no semver update required\n"), [])

    def test_allowlist_ignores_comments_and_blank_lines(self) -> None:
        text = "# listed in the changelog\n\n  function_missing function basemind_engine::scan  \n"
        self.assertEqual(self.gate.parse_allowlist(text), {"function_missing function basemind_engine::scan"})

    def test_unallowed_keeps_only_breaks_the_allowlist_lacks(self) -> None:
        self.assertEqual(self.gate.unallowed(KEYS, {KEYS[0], KEYS[2]}), [KEYS[1]])

    def run_gate(self, allowlist: str, *flags: str) -> int:
        """Run main over REPORT and an allowlist, returning the exit status."""
        with tempfile.TemporaryDirectory() as tmp:
            report, allow = Path(tmp, "report.txt"), Path(tmp, "allow.txt")
            report.write_text(REPORT, encoding="utf-8")
            allow.write_text(allowlist, encoding="utf-8")
            return self.gate.main([str(report), "--allowlist", str(allow), *flags])

    def run_report(self, report_text: str, *flags: str) -> int:
        """Run main over report text alone, returning the exit status."""
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp, "report.txt")
            report.write_text(report_text, encoding="utf-8")
            return self.gate.main([str(report), *flags])

    def test_a_failure_with_an_unparsable_listing_is_a_configuration_error(self) -> None:
        drifted = "--- failure function_missing: gone ---\n\nBroken:\n  function a::b\n"
        self.assertEqual(self.run_report(drifted, "--enforce"), 2)

    def test_a_missing_allowlist_is_a_configuration_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp, "report.txt")
            report.write_text(REPORT, encoding="utf-8")
            self.assertEqual(self.gate.main([str(report), "--allowlist", str(Path(tmp, "absent.txt"))]), 2)

    def test_a_report_without_failures_passes_enforcement(self) -> None:
        self.assertEqual(self.run_report("no semver update required\n", "--enforce"), 0)

    def test_report_only_passes_with_unallowed_breaks(self) -> None:
        self.assertEqual(self.run_gate(""), 0)

    def test_enforce_fails_on_an_unallowed_break(self) -> None:
        self.assertEqual(self.run_gate(KEYS[0] + "\n", "--enforce"), 1)

    def test_enforce_passes_when_every_break_is_allowed(self) -> None:
        self.assertEqual(self.run_gate("\n".join(KEYS) + "\n", "--enforce"), 0)


if __name__ == "__main__":
    unittest.main()
