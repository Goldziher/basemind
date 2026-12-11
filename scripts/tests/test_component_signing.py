"""The signing-isolation gate: the key lives in the `sign` job and nowhere else."""

import importlib.util
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]


def load(name: str):
    path = SCRIPTS / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


check = load("check_component_signing")

COMPLIANT = """\
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: cargo build --release
  sign:
    runs-on: ubuntu-latest
    environment: release
    steps:
      - env:
          COMPONENT_SIGNING_KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}
        run: alef component sign
"""


class SigningIsolationTests(unittest.TestCase):
    def test_the_compliant_shape_passes(self):
        self.assertEqual(check.violations(COMPLIANT), [])

    def test_the_repository_workflow_passes(self):
        text = (SCRIPTS.parent / check.DEFAULT_WORKFLOW).read_text(encoding="utf-8")
        self.assertEqual(check.violations(text), [])

    def test_a_build_job_with_the_environment_is_refused(self):
        broken = COMPLIANT.replace("  build:\n    runs-on: ubuntu-latest", "  build:\n    runs-on: ubuntu-latest\n    environment: release")
        found = check.violations(broken)
        self.assertTrue(any("environment:" in message and "`build`" in message for message in found), found)

    def test_a_build_job_naming_the_secret_is_refused(self):
        broken = COMPLIANT.replace(
            "      - run: cargo build --release",
            "      - env:\n          KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}\n        run: cargo build --release",
        )
        found = check.violations(broken)
        self.assertTrue(any("COMPONENT_SIGNING_KEY" in message and "`build`" in message for message in found), found)

    def test_a_build_job_naming_the_key_id_is_refused(self):
        broken = COMPLIANT.replace("      - run: cargo build --release", "      - run: echo ${{ vars.COMPONENT_SIGNING_KEY_ID }}")
        found = check.violations(broken)
        self.assertTrue(any("COMPONENT_SIGNING_KEY_ID" in message for message in found), found)

    def test_the_sign_job_may_not_run_a_compiler(self):
        broken = COMPLIANT.replace("        run: alef component sign", "        run: cargo build && alef component sign")
        found = check.violations(broken)
        self.assertTrue(any("`sign` job runs `cargo`" in message for message in found), found)

    def test_a_workflow_without_the_sign_job_is_refused(self):
        broken = COMPLIANT.split("  sign:")[0]
        found = check.violations(broken)
        self.assertTrue(any("no `sign` job" in message for message in found), found)

    def test_a_sign_job_that_never_reads_the_secret_is_refused(self):
        broken = COMPLIANT.replace("          COMPONENT_SIGNING_KEY: ${{ secrets.COMPONENT_SIGNING_KEY }}\n", "")
        found = check.violations(broken)
        self.assertTrue(any("never reads" in message for message in found), found)


if __name__ == "__main__":
    unittest.main()
